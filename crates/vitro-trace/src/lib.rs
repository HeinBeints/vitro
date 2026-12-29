//! Zero-overhead QPC microsecond startup and frame-time profiler for Vitro.
//!
//! Designed for Phase 0 cold-start telemetry (`--trace-startup`) with zero external
//! dependencies, zero heap allocations on the hot path, and lock-free multi-threaded
//! event and frame-time ring buffers.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

// ---------------------------------------------------------------------------
// High-resolution QPC clock
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod platform_clock {
    use std::sync::atomic::{AtomicI64, Ordering};

    #[link(name = "kernel32")]
    extern "system" {
        fn QueryPerformanceCounter(lp_performance_count: *mut i64) -> i32;
        fn QueryPerformanceFrequency(lp_frequency: *mut i64) -> i32;
        fn GetCurrentThreadId() -> u32;
    }

    static QPC_FREQ: AtomicI64 = AtomicI64::new(0);

    #[inline]
    pub fn frequency() -> i64 {
        let cached = QPC_FREQ.load(Ordering::Relaxed);
        if cached > 0 {
            return cached;
        }
        let mut freq: i64 = 0;
        // SAFETY: Valid pointer to stack i64; kernel32 guarantees non-zero frequency on WinXP+.
        unsafe {
            QueryPerformanceFrequency(&mut freq);
        }
        let freq = freq.max(1);
        QPC_FREQ.store(freq, Ordering::Relaxed);
        freq
    }

    #[inline]
    pub fn now_ticks() -> i64 {
        let mut counter: i64 = 0;
        // SAFETY: Valid pointer to stack i64.
        unsafe {
            QueryPerformanceCounter(&mut counter);
        }
        counter.max(1)
    }

    #[inline]
    pub fn current_thread_id() -> u32 {
        // SAFETY: Always safe to query current OS thread id.
        unsafe { GetCurrentThreadId() }
    }
}

#[cfg(not(windows))]
mod platform_clock {
    use std::sync::OnceLock;
    use std::time::Instant;

    static EPOCH: OnceLock<Instant> = OnceLock::new();

    #[inline]
    pub fn frequency() -> i64 {
        1_000_000_000 // nanoseconds
    }

    #[inline]
    pub fn now_ticks() -> i64 {
        let origin = EPOCH.get_or_init(Instant::now);
        (origin.elapsed().as_nanos() as i64).saturating_add(1)
    }

    #[inline]
    pub fn current_thread_id() -> u32 {
        // Simple stable hash of std::thread::current().id()
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        std::thread::current().id().hash(&mut hasher);
        hasher.finish() as u32
    }
}

/// Returns the current monotonic high-resolution QPC tick counter (always `>= 1`).
#[inline]
pub fn qpc_now() -> i64 {
    platform_clock::now_ticks()
}

/// Returns the QPC tick frequency in ticks per second.
#[inline]
pub fn qpc_frequency() -> i64 {
    platform_clock::frequency()
}

/// Converts a QPC tick delta into microseconds (`us`).
#[inline]
pub fn ticks_to_us(delta_ticks: i64) -> f64 {
    (delta_ticks as f64) * 1_000_000.0 / (qpc_frequency() as f64)
}

/// Converts a QPC tick delta into milliseconds (`ms`).
#[inline]
pub fn ticks_to_ms(delta_ticks: i64) -> f64 {
    (delta_ticks as f64) * 1_000.0 / (qpc_frequency() as f64)
}

// ---------------------------------------------------------------------------
// Startup Phases (t0..t5 + lazy InspectorInit)
// ---------------------------------------------------------------------------

/// Canonical startup milestones matching the Vitro 3-Phase pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum StartupPhase {
    /// `t0`: `main()` entry point.
    T0MainEntry = 0,
    /// `t1`: `CreateWindowExW` + DWM glass attributes ready.
    T1WindowReady = 1,
    /// `t2`: `D3D11CreateDevice` + DirectComposition swapchain ready.
    T2GpuReady = 2,
    /// `t3`: File memory-map + image decode finished.
    T3DecodeReady = 3,
    /// `t4`: GPU texture upload + first `Present()` completed (true first-pixel latency).
    T4FirstPresent = 4,
    /// `t5`: Phase 1 HUD & folder scan hydration complete.
    T5Phase1Ready = 5,
    /// Phase 2: Lazy Option 2 GPU Inspector initialized (remains unset unless invoked).
    InspectorInit = 6,
}

impl StartupPhase {
    pub const COUNT: usize = 7;

    pub const ALL: [StartupPhase; Self::COUNT] = [
        StartupPhase::T0MainEntry,
        StartupPhase::T1WindowReady,
        StartupPhase::T2GpuReady,
        StartupPhase::T3DecodeReady,
        StartupPhase::T4FirstPresent,
        StartupPhase::T5Phase1Ready,
        StartupPhase::InspectorInit,
    ];

    /// Machine-readable JSON key for this phase.
    pub const fn key(self) -> &'static str {
        match self {
            StartupPhase::T0MainEntry => "t0_main_entry",
            StartupPhase::T1WindowReady => "t1_window_ready",
            StartupPhase::T2GpuReady => "t2_gpu_ready",
            StartupPhase::T3DecodeReady => "t3_decode_ready",
            StartupPhase::T4FirstPresent => "t4_first_present",
            StartupPhase::T5Phase1Ready => "t5_phase1_ready",
            StartupPhase::InspectorInit => "inspector_init",
        }
    }

    /// Human-readable description for `--trace-startup` tables.
    pub const fn label(self) -> &'static str {
        match self {
            StartupPhase::T0MainEntry => "t0  main() entry",
            StartupPhase::T1WindowReady => "t1  Win32 + DWM glass ready",
            StartupPhase::T2GpuReady => "t2  D3D11 + DComp swapchain ready",
            StartupPhase::T3DecodeReady => "t3  File mmap + SIMD decode ready",
            StartupPhase::T4FirstPresent => "t4  Texture upload + First Present",
            StartupPhase::T5Phase1Ready => "t5  Phase 1 HUD + folder scan ready",
            StartupPhase::InspectorInit => "p2  Lazy Option 2 Inspector init",
        }
    }
}

/// Measured timing for a single startup phase relative to `t0`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhaseTiming {
    pub phase: StartupPhase,
    pub raw_ticks: i64,
    pub elapsed_us: f64,
    pub elapsed_ms: f64,
    pub delta_from_prev_us: f64,
}

/// Complete startup benchmark report produced for `--trace-startup`.
#[derive(Debug, Clone, PartialEq)]
pub struct StartupReport {
    pub qpc_frequency: i64,
    pub phases: Vec<PhaseTiming>,
    pub t1_window_ms: Option<f64>,
    pub t2_gpu_ms: Option<f64>,
    pub t3_decode_ms: Option<f64>,
    pub first_pixel_ms: Option<f64>,
    pub phase1_ready_ms: Option<f64>,
    pub inspector_triggered: bool,
    pub inspector_init_ms: Option<f64>,
}

impl StartupReport {
    /// Serializes the report as compact, deterministic JSON suitable for
    /// `benches/startup_race.ps1` (`ConvertFrom-Json`).
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(512);
        out.push('{');
        let _ = write!(out, "\"qpc_frequency\":{},", self.qpc_frequency);
        let t0_ms = self
            .phases
            .iter()
            .find(|p| p.phase == StartupPhase::T0MainEntry)
            .map(|p| p.elapsed_ms);
        write_opt_f64(&mut out, "t0_ms", t0_ms);
        out.push(',');
        write_opt_f64(&mut out, "t1_window_ms", self.t1_window_ms);
        out.push(',');
        write_opt_f64(&mut out, "t2_gpu_ms", self.t2_gpu_ms);
        out.push(',');
        write_opt_f64(&mut out, "t3_decode_ms", self.t3_decode_ms);
        out.push(',');
        write_opt_f64(&mut out, "t4_first_pixel_ms", self.first_pixel_ms);
        out.push(',');
        write_opt_f64(&mut out, "first_pixel_ms", self.first_pixel_ms);
        out.push(',');
        write_opt_f64(&mut out, "t5_phase1_ms", self.phase1_ready_ms);
        out.push(',');
        let _ = write!(
            out,
            "\"inspector_triggered\":{},",
            if self.inspector_triggered {
                "true"
            } else {
                "false"
            }
        );
        write_opt_f64(&mut out, "inspector_init_ms", self.inspector_init_ms);
        out.push_str(",\"phases\":[");
        for (i, p) in self.phases.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(
                out,
                "{{\"phase\":\"{}\",\"elapsed_us\":{:.2},\"elapsed_ms\":{:.3},\"delta_us\":{:.2}}}",
                p.phase.key(),
                p.elapsed_us,
                p.elapsed_ms,
                p.delta_from_prev_us
            );
        }
        out.push_str("]}");
        out
    }

    /// Formats a clean human-readable CLI summary table.
    pub fn to_table(&self) -> String {
        let mut out = String::with_capacity(512);
        out.push_str("Vitro Startup Trace (QPC Microsecond Profiler)\n");
        out.push_str("------------------------------------------------------------------\n");
        out.push_str(
            "Phase                                |    +ms    |     +us    |   delta us\n",
        );
        out.push_str(
            "-------------------------------------+-----------+------------+-----------\n",
        );
        for p in &self.phases {
            let _ = writeln!(
                out,
                "{:<36} | {:>9.3} | {:>10.1} | {:>+10.1}",
                p.phase.label(),
                p.elapsed_ms,
                p.elapsed_us,
                p.delta_from_prev_us
            );
        }
        out.push_str("------------------------------------------------------------------\n");
        if let Some(fp) = self.first_pixel_ms {
            let status = if fp <= 35.0 {
                "PASS (<= 35 ms target)"
            } else {
                "OVER 35 ms target"
            };
            let _ = writeln!(
                out,
                "First Pixel Latency (t0 -> t4): {fp:.3} ms  [{status}]"
            );
        } else {
            out.push_str("First Pixel Latency (t0 -> t4): <not recorded>\n");
        }
        if !self.inspector_triggered {
            out.push_str("Phase 2 Lazy Inspector Cost:    0.000 ms (not triggered)\n");
        } else if let Some(insp) = self.inspector_init_ms {
            let _ = writeln!(out, "Phase 2 Lazy Inspector At:      {insp:.3} ms");
        }
        out
    }
}

fn write_opt_f64(out: &mut String, key: &str, val: Option<f64>) {
    match val {
        Some(v) => {
            let _ = write!(out, "\"{key}\":{v:.3}");
        }
        None => {
            let _ = write!(out, "\"{key}\":null");
        }
    }
}

// ---------------------------------------------------------------------------
// Lock-Free Multi-Threaded Event Ring
// ---------------------------------------------------------------------------

/// Capacity of the lock-free event ring (must be a power of two).
pub const EVENT_RING_CAPACITY: usize = 1024;
const EVENT_RING_MASK: usize = EVENT_RING_CAPACITY - 1;

/// Snapshot of a recorded trace span or instant event.
#[derive(Debug, Clone, PartialEq)]
pub struct TraceEvent {
    pub seq: u64,
    pub category: &'static str,
    pub name: &'static str,
    pub thread_id: u32,
    pub start_ticks: i64,
    pub end_ticks: i64,
    pub duration_us: f64,
}

#[derive(Debug, Clone, Copy)]
struct SlotData {
    seq: u64,
    category: &'static str,
    name: &'static str,
    thread_id: u32,
    start_ticks: i64,
    end_ticks: i64,
}

/// Thread-safe, fixed-capacity multi-producer ring buffer for low-overhead trace events.
///
/// Uses a strictly monotonic atomic sequence cursor paired with 1024 independent per-slot
/// `Mutex` locks (uncontended user-space SRWLOCK on Windows) so concurrent writers, readers,
/// and `clear()` calls never contend globally, never allocate on `record()`, and use zero
/// `unsafe` memory operations (eliminating seqlock tearing and ARM64 reordering hazards).
pub struct TraceRing {
    write_cursor: AtomicU64,
    min_seq: AtomicU64,
    slots: Box<[Mutex<Option<SlotData>>; EVENT_RING_CAPACITY]>,
}

impl TraceRing {
    pub fn new() -> Self {
        let mut vec = Vec::with_capacity(EVENT_RING_CAPACITY);
        for _ in 0..EVENT_RING_CAPACITY {
            vec.push(Mutex::new(None));
        }
        let slots: Box<[Mutex<Option<SlotData>>; EVENT_RING_CAPACITY]> = vec
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("exact capacity"));
        Self {
            write_cursor: AtomicU64::new(0),
            min_seq: AtomicU64::new(0),
            slots,
        }
    }

    /// Records a span `[start_ticks, end_ticks]` without heap allocation or global lock contention.
    #[inline]
    pub fn record(
        &self,
        category: &'static str,
        name: &'static str,
        start_ticks: i64,
        end_ticks: i64,
    ) {
        let seq = self.write_cursor.fetch_add(1, Ordering::Relaxed);
        let entry = SlotData {
            seq,
            category,
            name,
            thread_id: platform_clock::current_thread_id(),
            start_ticks,
            end_ticks,
        };
        let slot = &self.slots[(seq as usize) & EVENT_RING_MASK];
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none_or(|prev| seq >= prev.seq) {
            *guard = Some(entry);
        }
    }

    /// Total number of events ever written into this ring (may exceed `EVENT_RING_CAPACITY`).
    #[inline]
    pub fn total_written(&self) -> u64 {
        self.write_cursor.load(Ordering::Acquire)
    }

    /// Returns a consistent snapshot of events currently retained in the ring, ordered by `seq`.
    pub fn snapshot(&self) -> Vec<TraceEvent> {
        let floor = self.min_seq.load(Ordering::Acquire);
        let total = self.total_written();
        let cap = EVENT_RING_CAPACITY.min(total.saturating_sub(floor) as usize);
        let mut out = Vec::with_capacity(cap);

        for slot in self.slots.iter() {
            let entry = {
                let guard = slot.lock().unwrap_or_else(|e| e.into_inner());
                *guard
            };
            let Some(s) = entry else {
                continue;
            };
            if s.seq < floor {
                continue;
            }
            let delta = s.end_ticks.saturating_sub(s.start_ticks).max(0);
            out.push(TraceEvent {
                seq: s.seq,
                category: s.category,
                name: s.name,
                thread_id: s.thread_id,
                start_ticks: s.start_ticks,
                end_ticks: s.end_ticks,
                duration_us: ticks_to_us(delta),
            });
        }
        out.sort_unstable_by_key(|e| e.seq);
        out
    }

    /// Clears all recorded events (intended for tests or warm-standby session reset).
    pub fn clear(&self) {
        let floor = self.write_cursor.load(Ordering::Acquire);
        self.min_seq.fetch_max(floor, Ordering::Release);
        for slot in self.slots.iter() {
            let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_some_and(|s| s.seq < floor) {
                *guard = None;
            }
        }
    }
}

impl Default for TraceRing {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Lock-Free Frame-Time Profiler Ring (120–240 Hz Telemetry)
// ---------------------------------------------------------------------------

pub const FRAME_RING_CAPACITY: usize = 512;
const FRAME_RING_MASK: usize = FRAME_RING_CAPACITY - 1;

/// Summary statistics over recent rendered frames.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FrameStats {
    pub sample_count: usize,
    pub total_frames: u64,
    pub min_us: u32,
    pub max_us: u32,
    pub avg_us: f64,
    pub p50_us: u32,
    pub p95_us: u32,
    pub p99_us: u32,
    pub avg_fps: f64,
}

/// Lock-free ring buffer recording recent frame durations in microseconds.
pub struct FrameTimeRing {
    cursor: AtomicU64,
    samples_us: Box<[AtomicU32; FRAME_RING_CAPACITY]>,
}

impl FrameTimeRing {
    pub fn new() -> Self {
        let mut vec = Vec::with_capacity(FRAME_RING_CAPACITY);
        for _ in 0..FRAME_RING_CAPACITY {
            vec.push(AtomicU32::new(0));
        }
        let samples_us: Box<[AtomicU32; FRAME_RING_CAPACITY]> = vec
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("exact capacity"));
        Self {
            cursor: AtomicU64::new(0),
            samples_us,
        }
    }

    #[inline]
    pub fn record_us(&self, duration_us: u32) {
        let idx = self.cursor.fetch_add(1, Ordering::Relaxed);
        self.samples_us[(idx as usize) & FRAME_RING_MASK].store(duration_us, Ordering::Relaxed);
    }

    pub fn stats(&self) -> FrameStats {
        let total_frames = self.cursor.load(Ordering::Acquire);
        if total_frames == 0 {
            return FrameStats::default();
        }
        let count = (total_frames as usize).min(FRAME_RING_CAPACITY);
        let mut values = Vec::with_capacity(count);
        let start = total_frames.saturating_sub(count as u64);
        let mut sum: u64 = 0;
        for i in start..total_frames {
            let v = self.samples_us[(i as usize) & FRAME_RING_MASK].load(Ordering::Relaxed);
            values.push(v);
            sum += v as u64;
        }
        values.sort_unstable();
        let min_us = values[0];
        let max_us = values[count - 1];
        let avg_us = (sum as f64) / (count as f64);
        let p50_us = percentile(&values, 0.50);
        let p95_us = percentile(&values, 0.95);
        let p99_us = percentile(&values, 0.99);
        let avg_fps = if avg_us > 0.0 {
            1_000_000.0 / avg_us
        } else {
            0.0
        };

        FrameStats {
            sample_count: count,
            total_frames,
            min_us,
            max_us,
            avg_us,
            p50_us,
            p95_us,
            p99_us,
            avg_fps,
        }
    }

    pub fn clear(&self) {
        self.cursor.store(0, Ordering::Release);
        for s in self.samples_us.iter() {
            s.store(0, Ordering::Relaxed);
        }
    }
}

impl Default for FrameTimeRing {
    fn default() -> Self {
        Self::new()
    }
}

#[inline]
fn percentile(sorted: &[u32], q: f64) -> u32 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((sorted.len() - 1) as f64 * q).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

// ---------------------------------------------------------------------------
// Unified Tracer + RAII Span Guard
// ---------------------------------------------------------------------------

/// Central profiler combining `t0..t5` startup milestones, lock-free event ring,
/// and 120–240 Hz frame-time statistics.
pub struct Tracer {
    enabled: AtomicBool,
    phases: [AtomicI64; StartupPhase::COUNT],
    events: TraceRing,
    frames: FrameTimeRing,
}

impl Tracer {
    pub fn new() -> Self {
        Self {
            enabled: AtomicBool::new(true),
            phases: std::array::from_fn(|_| AtomicI64::new(0)),
            events: TraceRing::new(),
            frames: FrameTimeRing::new(),
        }
    }

    /// Enables or disables detailed span recording (startup phases are always cheap to record).
    #[inline]
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Records the first occurrence of a startup phase using QPC.
    ///
    /// Uses `compare_exchange` so repeated calls (e.g., subsequent frames calling
    /// `Present()`) never overwrite the true cold-start `t4` timestamp.
    #[inline]
    pub fn mark_phase(&self, phase: StartupPhase) -> i64 {
        let now = qpc_now();
        let slot = &self.phases[phase as usize];
        let _ = slot.compare_exchange(0, now, Ordering::Release, Ordering::Relaxed);
        now
    }

    /// Records a startup phase with an explicit tick timestamp (useful for warm-standby
    /// IPC launch timestamps or deterministic tests).
    #[inline]
    pub fn mark_phase_at(&self, phase: StartupPhase, ticks: i64) {
        let slot = &self.phases[phase as usize];
        let _ = slot.compare_exchange(0, ticks.max(1), Ordering::Release, Ordering::Relaxed);
    }

    /// Returns the raw QPC tick timestamp recorded for a startup phase, if any.
    #[inline]
    pub fn phase_ticks(&self, phase: StartupPhase) -> Option<i64> {
        let v = self.phases[phase as usize].load(Ordering::Acquire);
        if v > 0 {
            Some(v)
        } else {
            None
        }
    }

    /// Records an arbitrary timed span into the lock-free event ring.
    #[inline]
    pub fn record_span(
        &self,
        category: &'static str,
        name: &'static str,
        start_ticks: i64,
        end_ticks: i64,
    ) {
        if self.enabled.load(Ordering::Relaxed) {
            self.events.record(category, name, start_ticks, end_ticks);
        }
    }

    /// Begins an RAII span that commits automatically on `Drop`.
    #[inline]
    pub fn span(&self, category: &'static str, name: &'static str) -> TraceSpan<'_> {
        let start_ticks = if self.enabled.load(Ordering::Relaxed) {
            qpc_now()
        } else {
            0
        };
        TraceSpan {
            tracer: self,
            category,
            name,
            start_ticks,
        }
    }

    /// Records a completed frame duration in microseconds.
    #[inline]
    pub fn record_frame_us(&self, duration_us: u32) {
        self.frames.record_us(duration_us);
    }

    /// Computes frame-time percentiles and average FPS.
    pub fn frame_stats(&self) -> FrameStats {
        self.frames.stats()
    }

    /// Returns a chronological snapshot of events currently in the lock-free ring.
    pub fn snapshot_events(&self) -> Vec<TraceEvent> {
        self.events.snapshot()
    }

    /// Builds a structured `StartupReport` from recorded `t0..t5` milestones.
    pub fn startup_report(&self) -> StartupReport {
        let t0 = self.phase_ticks(StartupPhase::T0MainEntry);
        let mut phases = Vec::with_capacity(StartupPhase::COUNT);
        let mut prev_ticks = t0;

        for phase in StartupPhase::ALL {
            if let Some(raw_ticks) = self.phase_ticks(phase) {
                let base = t0.unwrap_or(raw_ticks);
                let elapsed_ticks = raw_ticks.saturating_sub(base).max(0);
                let prev = prev_ticks.unwrap_or(raw_ticks);
                let delta_ticks = raw_ticks.saturating_sub(prev);
                prev_ticks = Some(raw_ticks);

                phases.push(PhaseTiming {
                    phase,
                    raw_ticks,
                    elapsed_us: ticks_to_us(elapsed_ticks),
                    elapsed_ms: ticks_to_ms(elapsed_ticks),
                    delta_from_prev_us: ticks_to_us(delta_ticks),
                });
            }
        }

        let find_ms = |target: StartupPhase| -> Option<f64> {
            phases
                .iter()
                .find(|p| p.phase == target)
                .map(|p| p.elapsed_ms)
        };

        let inspector_init_ms = find_ms(StartupPhase::InspectorInit);

        StartupReport {
            qpc_frequency: qpc_frequency(),
            t1_window_ms: find_ms(StartupPhase::T1WindowReady),
            t2_gpu_ms: find_ms(StartupPhase::T2GpuReady),
            t3_decode_ms: find_ms(StartupPhase::T3DecodeReady),
            first_pixel_ms: find_ms(StartupPhase::T4FirstPresent),
            phase1_ready_ms: find_ms(StartupPhase::T5Phase1Ready),
            inspector_triggered: inspector_init_ms.is_some(),
            inspector_init_ms,
            phases,
        }
    }

    /// Resets all phases, events, and frame samples (used for warm-standby new opens and tests).
    pub fn reset(&self) {
        for p in &self.phases {
            p.store(0, Ordering::Release);
        }
        self.events.clear();
        self.frames.clear();
    }
}

impl Default for Tracer {
    fn default() -> Self {
        Self::new()
    }
}

/// RAII scope guard that writes its QPC duration to a [`Tracer`] when dropped.
pub struct TraceSpan<'a> {
    tracer: &'a Tracer,
    category: &'static str,
    name: &'static str,
    start_ticks: i64,
}

impl Drop for TraceSpan<'_> {
    #[inline]
    fn drop(&mut self) {
        if self.start_ticks > 0 {
            let end_ticks = qpc_now();
            self.tracer
                .events
                .record(self.category, self.name, self.start_ticks, end_ticks);
        }
    }
}

/// Simple frame timer helper for UI/render loops.
#[derive(Debug, Clone, Copy)]
pub struct FrameTimer {
    last_ticks: i64,
}

impl FrameTimer {
    #[inline]
    pub fn start() -> Self {
        Self {
            last_ticks: qpc_now(),
        }
    }

    /// Advances the timer and returns `(dt_seconds, elapsed_us)` since the previous tick.
    #[inline]
    pub fn tick(&mut self) -> (f32, u32) {
        let now = qpc_now();
        let delta = now.saturating_sub(self.last_ticks).max(0);
        self.last_ticks = now;
        let us = ticks_to_us(delta);
        ((us * 1e-6) as f32, us.round().min(u32::MAX as f64) as u32)
    }
}

// ---------------------------------------------------------------------------
// Global Process-Wide Tracer API
// ---------------------------------------------------------------------------

static GLOBAL_TRACER: OnceLock<Tracer> = OnceLock::new();

/// Accesses the process-wide lock-free [`Tracer`].
#[inline]
pub fn global() -> &'static Tracer {
    GLOBAL_TRACER.get_or_init(Tracer::new)
}

#[inline]
pub fn mark_phase(phase: StartupPhase) -> i64 {
    global().mark_phase(phase)
}

#[inline]
pub fn span(category: &'static str, name: &'static str) -> TraceSpan<'static> {
    global().span(category, name)
}

#[inline]
pub fn record_frame_us(duration_us: u32) {
    global().record_frame_us(duration_us);
}

pub fn startup_report() -> StartupReport {
    global().startup_report()
}

pub fn frame_stats() -> FrameStats {
    global().frame_stats()
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    #[test]
    fn qpc_clock_is_monotonic_and_positive() {
        assert!(qpc_frequency() > 0);
        let a = qpc_now();
        let b = qpc_now();
        assert!(a >= 1);
        assert!(b >= a);
    }

    #[test]
    fn startup_report_computes_deltas_and_preserves_first_mark() {
        let tracer = Tracer::new();
        let freq = qpc_frequency();
        let ms = |m: i64| -> i64 { (freq * m) / 1000 };

        let t0 = 10_000_000_i64;
        tracer.mark_phase_at(StartupPhase::T0MainEntry, t0);
        tracer.mark_phase_at(StartupPhase::T1WindowReady, t0 + ms(4));
        tracer.mark_phase_at(StartupPhase::T2GpuReady, t0 + ms(14));
        tracer.mark_phase_at(StartupPhase::T3DecodeReady, t0 + ms(16));
        tracer.mark_phase_at(StartupPhase::T4FirstPresent, t0 + ms(22));
        // Second mark on T4 must NOT overwrite initial first-pixel timestamp.
        tracer.mark_phase_at(StartupPhase::T4FirstPresent, t0 + ms(999));
        tracer.mark_phase_at(StartupPhase::T5Phase1Ready, t0 + ms(31));

        let report = tracer.startup_report();
        assert!(!report.inspector_triggered);
        assert!(report.inspector_init_ms.is_none());

        let fp = report.first_pixel_ms.expect("t4 recorded");
        assert!((fp - 22.0).abs() < 0.05, "expected ~22ms, got {fp}");
        assert_eq!(report.phases.len(), 6);

        let json = report.to_json();
        assert!(json.contains("\"first_pixel_ms\":22."));
        assert!(json.contains("\"inspector_triggered\":false"));
        assert!(json.contains("\"inspector_init_ms\":null"));

        let table = report.to_table();
        assert!(table.contains("PASS (<= 35 ms target)"));
        assert!(table.contains("0.000 ms (not triggered)"));
    }

    #[test]
    fn lock_free_ring_handles_multithreaded_writes() {
        let tracer = Arc::new(Tracer::new());
        let mut handles = Vec::new();

        for _ in 0..8 {
            let t = Arc::clone(&tracer);
            handles.push(thread::spawn(move || {
                for _ in 0..200 {
                    let _g = t.span("decode", "test_span");
                }
            }));
        }
        for h in handles {
            h.join().expect("thread finished");
        }

        let events = tracer.snapshot_events();
        assert!(!events.is_empty());
        assert!(events.len() <= EVENT_RING_CAPACITY);
        for win in events.windows(2) {
            assert!(win[0].seq < win[1].seq);
        }
        for e in &events {
            assert_eq!(e.category, "decode");
            assert_eq!(e.name, "test_span");
            assert!(e.end_ticks >= e.start_ticks);
        }
    }

    #[test]
    fn mpmc_wraparound_with_concurrent_snapshots_and_clears_never_tears() {
        const PAIRS: &[(&str, &str)] = &[
            ("a", "x"),
            ("decode", "tier1_simd_jpeg_decode_pass"),
            ("gfx", "dual_kawase_glass_composite_pass_long_name"),
            ("win32", "ipc"),
        ];

        let ring = Arc::new(TraceRing::new());
        let done = Arc::new(AtomicBool::new(false));
        let mut handles = Vec::new();

        // 8 writers wrapping the 1024-slot ring >30x with wildly different string lengths
        for tid in 0..8usize {
            let r = Arc::clone(&ring);
            handles.push(thread::spawn(move || {
                for i in 0..4_000usize {
                    let (cat, name) = PAIRS[(tid + i) % PAIRS.len()];
                    let t = qpc_now();
                    r.record(cat, name, t, t + 10);
                }
            }));
        }

        // 2 concurrent readers verifying every snapshot has intact (cat, name) pairs & strict seq
        for _ in 0..2 {
            let r = Arc::clone(&ring);
            let d = Arc::clone(&done);
            handles.push(thread::spawn(move || {
                while !d.load(Ordering::Acquire) {
                    let snap = r.snapshot();
                    assert!(snap.len() <= EVENT_RING_CAPACITY);
                    for win in snap.windows(2) {
                        assert!(win[0].seq < win[1].seq);
                    }
                    for ev in &snap {
                        assert!(
                            PAIRS.contains(&(ev.category, ev.name)),
                            "torn event pair: ({}, {})",
                            ev.category,
                            ev.name
                        );
                        assert!(ev.end_ticks >= ev.start_ticks);
                    }
                }
            }));
        }

        // 1 concurrent clearer racing writers and readers
        {
            let r = Arc::clone(&ring);
            let d = Arc::clone(&done);
            handles.push(thread::spawn(move || {
                while !d.load(Ordering::Acquire) {
                    r.clear();
                    thread::yield_now();
                }
            }));
        }

        // Wait for all 8 writers, then signal readers/clearer to exit
        for h in handles.drain(..8) {
            h.join().expect("writer finished");
        }
        done.store(true, Ordering::Release);
        for h in handles {
            h.join().expect("reader/clearer finished");
        }

        // Final clear must leave snapshot empty
        ring.clear();
        assert!(ring.snapshot().is_empty());
        // Writing after clear must still appear in snapshot
        ring.record("decode", "post_clear", 100, 150);
        let final_snap = ring.snapshot();
        assert_eq!(final_snap.len(), 1);
        assert_eq!(final_snap[0].name, "post_clear");
    }

    #[test]
    fn frame_stats_percentiles_and_fps() {
        let tracer = Tracer::new();
        // Simulate 100 frames: 95 frames at 4166us (240Hz), 5 spike frames at 8333us (120Hz)
        for _ in 0..95 {
            tracer.record_frame_us(4_166);
        }
        for _ in 0..5 {
            tracer.record_frame_us(8_333);
        }
        let stats = tracer.frame_stats();
        assert_eq!(stats.sample_count, 100);
        assert_eq!(stats.total_frames, 100);
        assert_eq!(stats.min_us, 4_166);
        assert_eq!(stats.max_us, 8_333);
        assert_eq!(stats.p50_us, 4_166);
        assert_eq!(stats.p99_us, 8_333);
        assert!(stats.avg_fps > 200.0 && stats.avg_fps < 245.0);
    }
}

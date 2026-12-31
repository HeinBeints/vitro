//! Predictive directional ring-buffer prefetcher, decoded cache budgeter,
//! and generational cancellation worker pool.
//!
//! - Worker count capped at `(num_cpus / 2).clamp(2, 4)` with strict concurrency caps
//!   (`MAX_CONCURRENT_IMMEDIATE = 2`, `MAX_CONCURRENT_PREFETCH = 1`, prefetches pause
//!   while any active `Immediate` decode is queued or in-flight) to prevent transient
//!   multi-hundred-MB RAM spikes and keep active navigation unstarved.
//! - Default decoded cache memory budget: `128 MiB` (configurable), with immediate
//!   out-of-window sliding eviction and zero-copy `Arc<DecodedImage>` sharing.
//! - Monotonic `AtomicU64` generation counter drops superseded decodes instantaneously
//!   during rapid arrow-key scrubbing without stalling the UI/GPU thread.
//! - Coalesces in-flight `Prefetch` and `Immediate` requests for the same path so a
//!   file is never decoded twice concurrently.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use crossbeam_channel::{unbounded, Receiver, Sender};
use vitro_core::{DecodePriority, DecodedImage, ExifSummary, ImageSourceFormat};

use crate::clipboard::decode_clipboard_bytes;
use crate::{extract_fast_preview, HybridDecoder, ImageDecoder};

/// Default decoded RAM cache budget (128 MiB).
pub const DEFAULT_CACHE_BUDGET_BYTES: usize = 128 * 1024 * 1024;

/// Default number of neighbor files prefetched around the active image.
pub const DEFAULT_PREFETCH_WINDOW: usize = 3;

/// Maximum number of concurrent active (`Immediate`) decodes in flight.
/// Allows one superseding decode to start immediately if an older generation is still finishing,
/// without letting rapid scrubbing saturate all worker threads and spike RAM.
const MAX_CONCURRENT_IMMEDIATE: usize = 2;

/// Maximum number of concurrent background `Prefetch` decodes in flight (strictly 1, and only
/// started when no `Immediate` decode is queued or running).
const MAX_CONCURRENT_PREFETCH: usize = 1;

/// Scrubbing direction used to dynamically bias predictive prefetch windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PrefetchDirection {
    #[default]
    Stationary,
    Forward,
    Backward,
}

/// Computes prioritized neighbor paths to prefetch given `entries`, `current_idx`, and `direction`.
///
/// - `Forward`: `[N+1, N+2, N+3, ...]`
/// - `Backward`: `[N-1, N-2, N-3, ...]`
/// - `Stationary`: `[N+1, N-1, N+2, N-2, ...]`
pub fn compute_prefetch_window(
    entries: &[PathBuf],
    current_idx: usize,
    direction: PrefetchDirection,
    count: usize,
) -> Vec<PathBuf> {
    if entries.len() <= 1 || current_idx >= entries.len() || count == 0 {
        return Vec::new();
    }

    let offsets: Vec<isize> = match direction {
        PrefetchDirection::Forward => (1..=(count as isize)).collect(),
        PrefetchDirection::Backward => (1..=(count as isize)).map(|k| -k).collect(),
        PrefetchDirection::Stationary => {
            let mut v = Vec::with_capacity(count);
            let mut step = 1isize;
            while v.len() < count {
                v.push(step);
                if v.len() < count {
                    v.push(-step);
                }
                step += 1;
            }
            v
        }
    };

    let len = entries.len() as isize;
    let mut out = Vec::with_capacity(count);
    for off in offsets {
        let idx = current_idx as isize + off;
        if idx >= 0 && idx < len {
            out.push(entries[idx as usize].clone());
        }
    }
    out
}

/// Configuration for [`DecodePool`].
#[derive(Clone)]
pub struct PrefetchConfig {
    /// Maximum decoded pixel cache memory in bytes (default: 128 MiB).
    pub max_memory_bytes: usize,
    /// Optional explicit worker count; defaults to `(num_cpus / 2).clamp(2, 4)`.
    pub worker_threads: Option<usize>,
    /// Number of neighbor files to prefetch (default: 3).
    pub prefetch_window: usize,
    /// Emit fast EXIF JPEG preview thumbnails first when decoding JPEGs larger than this threshold.
    /// Set to `0` to disable preview emission.
    pub preview_file_size_threshold: u64,
    /// Optional wakeup callback invoked whenever an event is pushed to the result channel
    /// (e.g. `PostMessageW(hwnd, WM_APP_WAKE, 0, 0)` on Windows).
    pub wakeup: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Default for PrefetchConfig {
    fn default() -> Self {
        Self {
            max_memory_bytes: DEFAULT_CACHE_BUDGET_BYTES,
            worker_threads: None,
            prefetch_window: DEFAULT_PREFETCH_WINDOW,
            preview_file_size_threshold: 8 * 1024 * 1024,
            wakeup: None,
        }
    }
}

/// Events emitted asynchronously by [`DecodePool`] on its non-blocking result channel.
#[derive(Debug, Clone)]
pub enum DecodePoolEvent {
    /// Decoded image (either full image or fast EXIF preview with `image.is_preview == true`).
    /// Shared via `Arc` so cache hits and active display perform zero pixel buffer copies.
    ImageDecoded {
        generation: u64,
        image: Arc<DecodedImage>,
    },
    /// Decode failed for an immediate active request.
    DecodeFailed {
        generation: u64,
        path: Option<PathBuf>,
        error: String,
    },
    /// Lazy Phase 2 EXIF metadata loaded without re-decoding image pixels.
    ExifLoaded { generation: u64, exif: ExifSummary },
    /// Background prefetch completed and populated the cache (informational).
    PrefetchCached { path: PathBuf, memory_bytes: usize },
}

enum WorkerJob {
    DecodeFile {
        path: PathBuf,
        generation: u64,
        priority: DecodePriority,
        load_exif: bool,
    },
    DecodeBytes {
        bytes: Vec<u8>,
        hint: ImageSourceFormat,
        generation: u64,
        is_clipboard: bool,
    },
    LoadExif {
        path: PathBuf,
        generation: u64,
    },
}

struct CacheEntry {
    image: Arc<DecodedImage>,
    bytes: usize,
    last_touch: u64,
}

struct DecodedCache {
    entries: HashMap<PathBuf, CacheEntry>,
    total_bytes: usize,
    max_bytes: usize,
    clock: u64,
    protected_paths: HashSet<PathBuf>,
}

impl DecodedCache {
    fn new(max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            total_bytes: 0,
            max_bytes: max_bytes.max(1024 * 1024),
            clock: 0,
            protected_paths: HashSet::new(),
        }
    }

    /// Updates the active sliding window and immediately prunes all out-of-window entries.
    /// Returns evicted images so the caller can drop them **outside** the cache mutex.
    #[must_use]
    fn set_protected(&mut self, paths: HashSet<PathBuf>) -> Vec<Arc<DecodedImage>> {
        self.protected_paths = paths;
        let mut evicted = Vec::new();
        if !self.protected_paths.is_empty() {
            let stale_keys: Vec<PathBuf> = self
                .entries
                .keys()
                .filter(|p| !self.protected_paths.contains(*p))
                .cloned()
                .collect();
            for key in stale_keys {
                if let Some(removed) = self.entries.remove(&key) {
                    self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
                    evicted.push(removed.image);
                }
            }
        }
        evicted.extend(self.evict_to_budget(None));
        evicted
    }

    fn get(&mut self, path: &Path) -> Option<Arc<DecodedImage>> {
        self.clock = self.clock.wrapping_add(1);
        if let Some(entry) = self.entries.get_mut(path) {
            entry.last_touch = self.clock;
            return Some(Arc::clone(&entry.image));
        }
        None
    }

    fn contains(&self, path: &Path) -> bool {
        self.entries.contains_key(path)
    }

    /// Inserts a decoded image into the cache if it fits within `max_bytes`, returning any
    /// evicted images to be dropped outside the mutex.
    #[must_use]
    fn insert(&mut self, path: PathBuf, image: Arc<DecodedImage>) -> Vec<Arc<DecodedImage>> {
        let mut evicted = Vec::new();
        let bytes = image.memory_bytes().max(1);
        self.clock = self.clock.wrapping_add(1);
        let touch = self.clock;

        if let Some(old) = self.entries.remove(&path) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
            evicted.push(old.image);
        }

        // Never retain a single image larger than the entire cache budget; the UI thread
        // already holds its own `Arc<DecodedImage>` while displaying it.
        if bytes > self.max_bytes {
            return evicted;
        }

        self.total_bytes = self.total_bytes.saturating_add(bytes);
        let keep = path.clone();
        self.entries.insert(
            path,
            CacheEntry {
                image,
                bytes,
                last_touch: touch,
            },
        );
        evicted.extend(self.evict_to_budget(Some(&keep)));
        evicted
    }

    #[must_use]
    fn evict_to_budget(&mut self, pinned: Option<&Path>) -> Vec<Arc<DecodedImage>> {
        let mut evicted = Vec::new();
        while self.total_bytes > self.max_bytes && !self.entries.is_empty() {
            // Prefer evicting non-protected (out-of-window) entries oldest-first,
            // falling back to oldest overall if all cached items are protected.
            let candidate = self
                .entries
                .iter()
                .filter(|(p, _)| pinned != Some(p.as_path()))
                .min_by_key(|(p, e)| {
                    let is_protected = u8::from(self.protected_paths.contains(*p));
                    (is_protected, e.last_touch)
                })
                .map(|(p, _)| p.clone());

            let Some(victim) = candidate else {
                break;
            };
            if let Some(removed) = self.entries.remove(&victim) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
                evicted.push(removed.image);
            } else {
                break;
            }
        }
        evicted
    }

    #[must_use]
    fn clear(&mut self) -> Vec<Arc<DecodedImage>> {
        self.total_bytes = 0;
        self.entries.drain().map(|(_, e)| e.image).collect()
    }

    fn stats(&self) -> (usize, usize) {
        (self.entries.len(), self.total_bytes)
    }
}

struct SharedQueue {
    immediate: VecDeque<WorkerJob>,
    prefetch: VecDeque<WorkerJob>,
    exif: VecDeque<WorkerJob>,
    /// Tracks every path currently being decoded by a worker thread, mapped to any
    /// immediate `(generation, load_exif)` waiters waiting on that decode to complete.
    in_flight_paths: HashMap<PathBuf, Vec<(u64, bool)>>,
    in_flight_immediate: usize,
    in_flight_prefetch: usize,
    active_window: HashSet<PathBuf>,
    shutdown: bool,
}

impl SharedQueue {
    fn new() -> Self {
        Self {
            immediate: VecDeque::new(),
            prefetch: VecDeque::new(),
            exif: VecDeque::new(),
            in_flight_paths: HashMap::new(),
            in_flight_immediate: 0,
            in_flight_prefetch: 0,
            active_window: HashSet::new(),
            shutdown: false,
        }
    }

    fn pop_next(&mut self, min_gen: u64) -> Option<WorkerJob> {
        // 1. Immediate active decodes take strict priority, capped to prevent stale-decode RAM spikes.
        if self.in_flight_immediate < MAX_CONCURRENT_IMMEDIATE {
            while let Some(job) = self.immediate.pop_front() {
                match &job {
                    WorkerJob::DecodeFile {
                        path,
                        generation,
                        load_exif,
                        ..
                    } => {
                        if *generation < min_gen {
                            continue;
                        }
                        if let Some(waiters) = self.in_flight_paths.get_mut(path) {
                            // Another worker (e.g. a prefetch) is already decoding this exact file:
                            // attach as an immediate waiter instead of decoding it twice!
                            waiters.push((*generation, *load_exif));
                            continue;
                        }
                        self.in_flight_paths
                            .insert(path.clone(), vec![(*generation, *load_exif)]);
                        self.in_flight_immediate += 1;
                        return Some(job);
                    }
                    WorkerJob::DecodeBytes { generation, .. } => {
                        if *generation < min_gen {
                            continue;
                        }
                        self.in_flight_immediate += 1;
                        return Some(job);
                    }
                    WorkerJob::LoadExif { generation, .. } => {
                        if *generation < min_gen {
                            continue;
                        }
                        return Some(job);
                    }
                }
            }
        }

        // 2. Lightweight Phase 2 EXIF metadata requests.
        while let Some(job) = self.exif.pop_front() {
            if let WorkerJob::LoadExif { generation, .. } = job {
                if generation < min_gen {
                    continue;
                }
                return Some(job);
            }
        }

        // 3. Speculative neighbor prefetch: strictly 1 at a time, and ONLY when no active
        //    Immediate decode is queued or in-flight so navigation is never starved.
        if self.immediate.is_empty()
            && self.in_flight_immediate == 0
            && self.in_flight_prefetch < MAX_CONCURRENT_PREFETCH
        {
            while let Some(job) = self.prefetch.pop_front() {
                if let WorkerJob::DecodeFile { ref path, .. } = job {
                    if !self.active_window.contains(path) || self.in_flight_paths.contains_key(path)
                    {
                        continue;
                    }
                    self.in_flight_paths.insert(path.clone(), Vec::new());
                    self.in_flight_prefetch += 1;
                    return Some(job);
                }
            }
        }

        None
    }
}

struct PoolShared {
    decoder: Arc<dyn ImageDecoder>,
    current_gen: AtomicU64,
    preview_threshold: u64,
    queue_lock: Mutex<SharedQueue>,
    queue_cv: Condvar,
    cache: Mutex<DecodedCache>,
    result_tx: Sender<DecodePoolEvent>,
    wakeup: Option<Arc<dyn Fn() + Send + Sync>>,
    shutting_down: AtomicBool,
}

impl PoolShared {
    #[inline]
    fn is_stale(&self, generation: u64) -> bool {
        generation < self.current_gen.load(Ordering::Acquire)
    }

    fn emit(&self, event: DecodePoolEvent) {
        let _ = self.result_tx.send(event);
        if let Some(ref wake) = self.wakeup {
            wake();
        }
    }
}

/// Multi-threaded decode worker pool with predictive directional ring-buffer prefetching
/// and lock-free `AtomicU64` generation cancellation.
pub struct DecodePool {
    shared: Arc<PoolShared>,
    result_rx: Receiver<DecodePoolEvent>,
    workers: Vec<JoinHandle<()>>,
    worker_count: usize,
    prefetch_window: usize,
    last_nav_index: Mutex<Option<(usize, PrefetchDirection, u32)>>,
}

impl DecodePool {
    /// Creates a new decode worker pool using Vitro's [`HybridDecoder`].
    pub fn new(config: PrefetchConfig) -> Self {
        Self::with_decoder(Arc::new(HybridDecoder::new()), config)
    }

    /// Creates a decode worker pool backed by a custom [`ImageDecoder`] (handy for testing
    /// deterministic cancellation or slow-decode simulation).
    pub fn with_decoder(decoder: Arc<dyn ImageDecoder>, config: PrefetchConfig) -> Self {
        let num_cpus = thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        let worker_count = config
            .worker_threads
            .unwrap_or_else(|| (num_cpus / 2).clamp(2, 4))
            .max(1);

        let (result_tx, result_rx) = unbounded();
        let shared = Arc::new(PoolShared {
            decoder,
            current_gen: AtomicU64::new(0),
            preview_threshold: config.preview_file_size_threshold,
            queue_lock: Mutex::new(SharedQueue::new()),
            queue_cv: Condvar::new(),
            cache: Mutex::new(DecodedCache::new(config.max_memory_bytes)),
            result_tx,
            wakeup: config.wakeup,
            shutting_down: AtomicBool::new(false),
        });

        let mut workers = Vec::with_capacity(worker_count);
        for idx in 0..worker_count {
            let shared_clone = Arc::clone(&shared);
            let handle = thread::Builder::new()
                .name(format!("vitro-decode-{idx}"))
                .spawn(move || worker_loop(shared_clone))
                .expect("failed to spawn vitro-decode worker thread");
            workers.push(handle);
        }

        Self {
            shared,
            result_rx,
            workers,
            worker_count,
            prefetch_window: config.prefetch_window,
            last_nav_index: Mutex::new(None),
        }
    }

    /// Returns the number of active decode worker threads (`(num_cpus / 2).clamp(2, 4)` by default).
    #[inline]
    pub fn worker_count(&self) -> usize {
        self.worker_count
    }

    /// Returns a reference to the non-blocking result receiver for the UI / render thread.
    #[inline]
    pub fn receiver(&self) -> &Receiver<DecodePoolEvent> {
        &self.result_rx
    }

    /// Drains one ready event without blocking.
    #[inline]
    pub fn try_recv(&self) -> Option<DecodePoolEvent> {
        self.result_rx.try_recv().ok()
    }

    /// Returns the current active generation counter.
    #[inline]
    pub fn current_generation(&self) -> u64 {
        self.shared.current_gen.load(Ordering::Acquire)
    }

    /// Advances the active generation counter, immediately canceling all queued and in-flight
    /// decodes with `generation < min_generation`.
    pub fn cancel_stale(&self, min_generation: u64) {
        self.shared
            .current_gen
            .fetch_max(min_generation, Ordering::AcqRel);

        let mut q = self.shared.queue_lock.lock().expect("queue lock poisoned");
        q.immediate.retain(|job| match job {
            WorkerJob::DecodeFile { generation, .. }
            | WorkerJob::DecodeBytes { generation, .. }
            | WorkerJob::LoadExif { generation, .. } => *generation >= min_generation,
        });
        q.exif.retain(|job| match job {
            WorkerJob::LoadExif { generation, .. } => *generation >= min_generation,
            _ => true,
        });
        for waiters in q.in_flight_paths.values_mut() {
            waiters.retain(|(g, _)| *g >= min_generation);
        }
    }

    /// Requests decoding an active image at `path` for `generation`.
    ///
    /// If `path` is already present in the ring-buffer cache, emits `ImageDecoded`
    /// instantaneously via zero-copy `Arc::clone` without touching the worker queue!
    pub fn request_decode(&self, path: PathBuf, generation: u64, load_exif: bool) {
        self.cancel_stale(generation);

        // Instantaneous zero-copy cache hit path!
        let cached = {
            let mut cache = self.shared.cache.lock().expect("cache lock poisoned");
            cache.get(&path)
        };
        if let Some(img) = cached {
            if !self.shared.is_stale(generation) {
                if load_exif && img.exif.is_none() {
                    self.request_exif(path, generation);
                }
                self.shared.emit(DecodePoolEvent::ImageDecoded {
                    generation,
                    image: img,
                });
                return;
            }
        }

        let mut q = self.shared.queue_lock.lock().expect("queue lock poisoned");
        // Coalesce with an already-in-flight decode (e.g. a prefetch halfway done) to avoid
        // decoding the exact same file twice in parallel.
        if let Some(waiters) = q.in_flight_paths.get_mut(&path) {
            waiters.push((generation, load_exif));
            return;
        }
        // Promote out of pending prefetch queue if present.
        q.prefetch.retain(|job| match job {
            WorkerJob::DecodeFile { path: p, .. } => p != &path,
            _ => true,
        });
        q.immediate.push_back(WorkerJob::DecodeFile {
            path,
            generation,
            priority: DecodePriority::Immediate,
            load_exif,
        });
        self.shared.queue_cv.notify_one();
    }

    /// Requests decoding raw in-memory image bytes (e.g. `Ctrl+V` clipboard paste).
    pub fn request_decode_bytes(
        &self,
        bytes: Vec<u8>,
        hint: ImageSourceFormat,
        generation: u64,
        is_clipboard: bool,
    ) {
        self.cancel_stale(generation);
        let mut q = self.shared.queue_lock.lock().expect("queue lock poisoned");
        q.immediate.push_back(WorkerJob::DecodeBytes {
            bytes,
            hint,
            generation,
            is_clipboard,
        });
        self.shared.queue_cv.notify_one();
    }

    /// Requests lazy Phase 2 EXIF metadata parsing without re-decoding image pixels.
    pub fn request_exif(&self, path: PathBuf, generation: u64) {
        let mut q = self.shared.queue_lock.lock().expect("queue lock poisoned");
        q.exif.push_back(WorkerJob::LoadExif { path, generation });
        self.shared.queue_cv.notify_one();
    }

    /// Schedules predictive prefetching for a directory slice and current index,
    /// automatically detecting scrubbing direction (forward / backward / stationary).
    pub fn prefetch_around(
        &self,
        entries: &[PathBuf],
        current_idx: usize,
        generation: u64,
    ) -> PrefetchDirection {
        let direction = {
            let mut nav = self
                .last_nav_index
                .lock()
                .expect("nav direction lock poisoned");
            match *nav {
                Some((prev_idx, prev_dir, streak)) if current_idx != prev_idx => {
                    let step_dir = if current_idx > prev_idx {
                        PrefetchDirection::Forward
                    } else {
                        PrefetchDirection::Backward
                    };
                    let new_streak = if step_dir == prev_dir {
                        streak.saturating_add(1)
                    } else {
                        1
                    };
                    *nav = Some((current_idx, step_dir, new_streak));
                    if new_streak >= 2 {
                        step_dir
                    } else {
                        PrefetchDirection::Stationary
                    }
                }
                _ => {
                    *nav = Some((current_idx, PrefetchDirection::Stationary, 0));
                    PrefetchDirection::Stationary
                }
            }
        };

        let targets =
            compute_prefetch_window(entries, current_idx, direction, self.prefetch_window);
        let active_path = entries.get(current_idx).cloned();
        self.schedule_prefetch_targets(active_path, targets, generation);
        direction
    }

    /// Schedules an explicit prioritized list of neighbor paths (e.g. straight from
    /// `vitro_core::FolderState::prefetch_targets`).
    pub fn schedule_prefetch_targets(
        &self,
        active_path: Option<PathBuf>,
        targets: Vec<PathBuf>,
        generation: u64,
    ) {
        let mut window_set: HashSet<PathBuf> = targets.iter().cloned().collect();
        if let Some(active) = active_path {
            window_set.insert(active);
        }

        // Update sliding window & immediately prune out-of-window entries; drop evicted
        // buffers strictly outside the cache mutex so the UI thread never blocks on VirtualFree.
        let (evicted, cached_targets): (Vec<Arc<DecodedImage>>, HashSet<PathBuf>) = {
            let mut cache = self.shared.cache.lock().expect("cache lock poisoned");
            let ev = cache.set_protected(window_set.clone());
            let present: HashSet<PathBuf> = targets
                .iter()
                .filter(|t| cache.contains(t))
                .cloned()
                .collect();
            (ev, present)
        };
        drop(evicted);

        let mut q = self.shared.queue_lock.lock().expect("queue lock poisoned");
        q.active_window = window_set;

        // Replace pending prefetch queue with the freshly prioritized window order.
        q.prefetch.clear();
        let mut added = 0usize;
        for target in targets {
            if cached_targets.contains(&target) || q.in_flight_paths.contains_key(&target) {
                continue;
            }
            let already_queued = q.prefetch.iter().any(|job| match job {
                WorkerJob::DecodeFile { path, .. } => path == &target,
                _ => false,
            });
            if !already_queued {
                q.prefetch.push_back(WorkerJob::DecodeFile {
                    path: target,
                    generation,
                    priority: DecodePriority::Prefetch,
                    load_exif: false,
                });
                added += 1;
            }
        }

        // Wake at most 1 worker for prefetching (and only when no Immediate decode is active).
        if added > 0 && q.immediate.is_empty() && q.in_flight_immediate == 0 {
            self.shared.queue_cv.notify_one();
        }
    }

    /// Returns `(cached_image_count, cached_memory_bytes)`.
    pub fn cache_stats(&self) -> (usize, usize) {
        self.shared
            .cache
            .lock()
            .expect("cache lock poisoned")
            .stats()
    }

    /// Looks up a decoded image directly from the cache if already resident.
    pub fn get_cached(&self, path: &Path) -> Option<Arc<DecodedImage>> {
        self.shared
            .cache
            .lock()
            .expect("cache lock poisoned")
            .get(path)
    }

    /// Empties the decoded cache (e.g. on memory pressure or folder switch).
    pub fn clear_cache(&self) {
        let evicted = {
            let mut cache = self.shared.cache.lock().expect("cache lock poisoned");
            cache.clear()
        };
        drop(evicted);
    }
}

impl Drop for DecodePool {
    fn drop(&mut self) {
        self.shared.shutting_down.store(true, Ordering::Release);
        {
            let mut q = self.shared.queue_lock.lock().expect("queue lock poisoned");
            q.shutdown = true;
            q.immediate.clear();
            q.prefetch.clear();
            q.exif.clear();
        }
        self.shared.queue_cv.notify_all();
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

/// RAII guard ensuring in-flight accounting is always cleaned up and waiting workers are
/// notified even on early return or decoder panic.
struct InFlightGuard<'a> {
    shared: &'a PoolShared,
    path: Option<PathBuf>,
    is_immediate: bool,
    disarmed: bool,
}

impl<'a> InFlightGuard<'a> {
    fn new(shared: &'a PoolShared, path: Option<PathBuf>, is_immediate: bool) -> Self {
        Self {
            shared,
            path,
            is_immediate,
            disarmed: false,
        }
    }

    fn finish_and_take_waiters(mut self) -> Vec<(u64, bool)> {
        self.disarmed = true;
        let mut q = self.shared.queue_lock.lock().expect("queue lock poisoned");
        if self.is_immediate {
            q.in_flight_immediate = q.in_flight_immediate.saturating_sub(1);
        } else {
            q.in_flight_prefetch = q.in_flight_prefetch.saturating_sub(1);
        }
        let waiters = self
            .path
            .as_ref()
            .and_then(|p| q.in_flight_paths.remove(p))
            .unwrap_or_default();
        self.shared.queue_cv.notify_all();
        waiters
    }
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        if !self.disarmed {
            let mut q = self.shared.queue_lock.lock().expect("queue lock poisoned");
            if self.is_immediate {
                q.in_flight_immediate = q.in_flight_immediate.saturating_sub(1);
            } else {
                q.in_flight_prefetch = q.in_flight_prefetch.saturating_sub(1);
            }
            if let Some(ref p) = self.path {
                q.in_flight_paths.remove(p);
            }
            self.shared.queue_cv.notify_all();
        }
    }
}

fn worker_loop(shared: Arc<PoolShared>) {
    loop {
        let job = {
            let mut q = shared.queue_lock.lock().expect("queue lock poisoned");
            loop {
                if q.shutdown {
                    return;
                }
                let min_gen = shared.current_gen.load(Ordering::Acquire);
                if let Some(job) = q.pop_next(min_gen) {
                    break job;
                }
                q = shared.queue_cv.wait(q).expect("queue condvar poisoned");
            }
        };

        if shared.shutting_down.load(Ordering::Acquire) {
            return;
        }

        match job {
            WorkerJob::DecodeFile {
                path,
                generation,
                priority,
                load_exif,
            } => handle_decode_file(&shared, path, generation, priority, load_exif),
            WorkerJob::DecodeBytes {
                bytes,
                hint,
                generation,
                is_clipboard,
            } => handle_decode_bytes(&shared, &bytes, hint, generation, is_clipboard),
            WorkerJob::LoadExif { path, generation } => {
                handle_load_exif(&shared, &path, generation)
            }
        }
    }
}

fn latest_active_waiter(shared: &PoolShared, waiters: &[(u64, bool)]) -> Option<(u64, bool)> {
    let min_gen = shared.current_gen.load(Ordering::Acquire);
    let mut best_gen: Option<u64> = None;
    let mut want_exif = false;
    for &(g, exif) in waiters {
        if g >= min_gen {
            match best_gen {
                Some(cur) if g > cur => {
                    best_gen = Some(g);
                    want_exif = exif;
                }
                Some(cur) if g == cur => {
                    want_exif |= exif;
                }
                None => {
                    best_gen = Some(g);
                    want_exif = exif;
                }
                _ => {}
            }
        }
    }
    best_gen.map(|g| (g, want_exif))
}

fn handle_decode_file(
    shared: &PoolShared,
    path: PathBuf,
    generation: u64,
    priority: DecodePriority,
    load_exif: bool,
) {
    let is_immediate = priority == DecodePriority::Immediate;
    let guard = InFlightGuard::new(shared, Some(path.clone()), is_immediate);

    // Quick staleness check before touching disk (preserving coalesced newer waiters!)
    let still_needed = {
        let q = shared.queue_lock.lock().expect("queue lock poisoned");
        let has_waiter = q
            .in_flight_paths
            .get(&path)
            .is_some_and(|w| latest_active_waiter(shared, w).is_some());
        has_waiter || (!is_immediate && q.active_window.contains(&path))
    };
    if !still_needed {
        return;
    }

    // Double-check cache before decoding (another worker may have finished it)
    let already_cached = {
        let mut cache = shared.cache.lock().expect("cache lock poisoned");
        cache.get(&path)
    };
    if let Some(img) = already_cached {
        let waiters = guard.finish_and_take_waiters();
        if let Some((gen, want_exif)) = latest_active_waiter(shared, &waiters) {
            let need_exif = want_exif && img.exif.is_none();
            shared.emit(DecodePoolEvent::ImageDecoded {
                generation: gen,
                image: img,
            });
            if need_exif {
                let mut q = shared.queue_lock.lock().expect("queue lock poisoned");
                q.exif.push_back(WorkerJob::LoadExif {
                    path,
                    generation: gen,
                });
                shared.queue_cv.notify_one();
            }
        }
        return;
    }

    // Optional fast EXIF thumbnail preview for huge JPEGs on Immediate requests
    if is_immediate && shared.preview_threshold > 0 {
        if let Ok(meta) = std::fs::metadata(&path) {
            if meta.len() >= shared.preview_threshold {
                if let Some(mut preview) = extract_fast_preview(&path) {
                    preview.source_path = Some(path.clone());
                    preview.file_size_bytes = meta.len();
                    if !shared.is_stale(generation) {
                        shared.emit(DecodePoolEvent::ImageDecoded {
                            generation,
                            image: Arc::new(preview),
                        });
                    }
                }
            }
        }
    }

    if is_immediate {
        let has_waiter = {
            let q = shared.queue_lock.lock().expect("queue lock poisoned");
            q.in_flight_paths
                .get(&path)
                .is_some_and(|w| latest_active_waiter(shared, w).is_some())
        };
        if !has_waiter {
            return;
        }
    }

    // Run full decode (never holding any mutex!)
    let result = shared.decoder.decode_file(&path, load_exif);

    // Finalize in-flight state & collect any immediate waiters (including coalesced promotions)
    let waiters = guard.finish_and_take_waiters();
    let active_waiter = latest_active_waiter(shared, &waiters);

    match result {
        Ok(decoded) => {
            let mem = decoded.memory_bytes();
            let arc_img = Arc::new(decoded);

            // Cache result unless it is both stale AND outside the active window
            let in_window = {
                let q = shared.queue_lock.lock().expect("queue lock poisoned");
                q.active_window.contains(&path)
            };
            let should_cache = active_waiter.is_some() || in_window;
            if should_cache {
                let evicted = {
                    let mut cache = shared.cache.lock().expect("cache lock poisoned");
                    cache.insert(path.clone(), Arc::clone(&arc_img))
                };
                drop(evicted);
            }

            if let Some((gen, want_exif)) = active_waiter {
                let need_exif = want_exif && arc_img.exif.is_none();
                // Zero-copy Arc emit to UI/GPU upload thread!
                shared.emit(DecodePoolEvent::ImageDecoded {
                    generation: gen,
                    image: arc_img,
                });
                if need_exif {
                    let mut q = shared.queue_lock.lock().expect("queue lock poisoned");
                    q.exif.push_back(WorkerJob::LoadExif {
                        path,
                        generation: gen,
                    });
                    shared.queue_cv.notify_one();
                }
            } else if !is_immediate && should_cache {
                shared.emit(DecodePoolEvent::PrefetchCached {
                    path,
                    memory_bytes: mem,
                });
            }
        }
        Err(err) => {
            if let Some((gen, _)) = active_waiter {
                shared.emit(DecodePoolEvent::DecodeFailed {
                    generation: gen,
                    path: Some(path),
                    error: err.to_string(),
                });
            }
        }
    }
}

fn handle_decode_bytes(
    shared: &PoolShared,
    bytes: &[u8],
    hint: ImageSourceFormat,
    generation: u64,
    is_clipboard: bool,
) {
    let _guard = InFlightGuard::new(shared, None, true);
    if shared.is_stale(generation) {
        return;
    }
    let res = if is_clipboard {
        decode_clipboard_bytes(bytes)
    } else {
        shared.decoder.decode_bytes(bytes, hint, false)
    };
    if shared.is_stale(generation) {
        return;
    }
    match res {
        Ok(img) => shared.emit(DecodePoolEvent::ImageDecoded {
            generation,
            image: Arc::new(img),
        }),
        Err(err) => shared.emit(DecodePoolEvent::DecodeFailed {
            generation,
            path: None,
            error: err.to_string(),
        }),
    }
}

fn handle_load_exif(shared: &PoolShared, path: &Path, generation: u64) {
    if shared.is_stale(generation) {
        return;
    }
    if let Ok(Some(exif)) = shared.decoder.load_exif(path) {
        if !shared.is_stale(generation) {
            shared.emit(DecodePoolEvent::ExifLoaded { generation, exif });
        }
    }
}

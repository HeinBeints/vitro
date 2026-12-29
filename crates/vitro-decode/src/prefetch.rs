//! Predictive directional ring-buffer prefetcher, decoded cache budgeter,
//! and generational cancellation worker pool.
//!
//! - Worker count capped at `(num_cpus - 1).clamp(2, 6)`.
//! - Default decoded cache memory budget: `512 MiB` (configurable).
//! - Monotonic `AtomicU64` generation counter drops superseded decodes instantaneously
//!   during rapid arrow-key scrubbing without stalling the UI/GPU thread.
//! - Dynamically biases prefetch window:
//!   - Forward scrub: `[N+1, N+2, N+3]`
//!   - Backward scrub: `[N-1, N-2, N-3]`
//!   - Stationary: `[N+1, N-1, N+2, N-2]`

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use crossbeam_channel::{unbounded, Receiver, Sender};
use vitro_core::{DecodePriority, DecodedImage, ExifSummary, ImageSourceFormat};

use crate::clipboard::decode_clipboard_bytes;
use crate::{extract_fast_preview, HybridDecoder, ImageDecoder};

/// Default decoded RAM cache budget (512 MiB).
pub const DEFAULT_CACHE_BUDGET_BYTES: usize = 512 * 1024 * 1024;

/// Default number of neighbor files prefetched around the active image.
pub const DEFAULT_PREFETCH_WINDOW: usize = 4;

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
    /// Maximum decoded pixel cache memory in bytes (default: 512 MiB).
    pub max_memory_bytes: usize,
    /// Optional explicit worker count; defaults to `(num_cpus - 1).clamp(2, 6)`.
    pub worker_threads: Option<usize>,
    /// Number of neighbor files to prefetch (default: 4).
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
    ImageDecoded {
        generation: u64,
        image: Box<DecodedImage>,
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

    fn set_protected(&mut self, paths: HashSet<PathBuf>) {
        self.protected_paths = paths;
        self.evict_to_budget(None);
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

    fn insert(&mut self, path: PathBuf, image: Arc<DecodedImage>) {
        let bytes = image.memory_bytes().max(1);
        self.clock = self.clock.wrapping_add(1);
        let touch = self.clock;

        if let Some(old) = self.entries.remove(&path) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
        }

        // Do not cache single images that exceed the entire budget on their own unless empty
        if bytes > self.max_bytes && !self.entries.is_empty() {
            return;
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
        self.evict_to_budget(Some(&keep));
    }

    fn evict_to_budget(&mut self, pinned: Option<&Path>) {
        while self.total_bytes > self.max_bytes && self.entries.len() > 1 {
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
            } else {
                break;
            }
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
    }

    fn stats(&self) -> (usize, usize) {
        (self.entries.len(), self.total_bytes)
    }
}

struct SharedQueue {
    immediate: VecDeque<WorkerJob>,
    prefetch: VecDeque<WorkerJob>,
    exif: VecDeque<WorkerJob>,
    in_flight_prefetch: HashSet<PathBuf>,
    active_window: HashSet<PathBuf>,
    shutdown: bool,
}

impl SharedQueue {
    fn new() -> Self {
        Self {
            immediate: VecDeque::new(),
            prefetch: VecDeque::new(),
            exif: VecDeque::new(),
            in_flight_prefetch: HashSet::new(),
            active_window: HashSet::new(),
            shutdown: false,
        }
    }

    fn pop_next(&mut self) -> Option<WorkerJob> {
        if let Some(job) = self.immediate.pop_front() {
            return Some(job);
        }
        if let Some(job) = self.exif.pop_front() {
            return Some(job);
        }
        self.prefetch.pop_front()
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
            .unwrap_or_else(|| num_cpus.saturating_sub(1).clamp(2, 6))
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

    /// Returns the number of active decode worker threads (`(num_cpus - 1).clamp(2, 6)` by default).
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
    }

    /// Requests decoding an active image at `path` for `generation`.
    ///
    /// If `path` is already present in the ring-buffer cache, emits `ImageDecoded`
    /// instantaneously on the result channel without touching the worker queue!
    pub fn request_decode(&self, path: PathBuf, generation: u64, load_exif: bool) {
        self.cancel_stale(generation);

        // Instantaneous cache hit path!
        let cached = {
            let mut cache = self.shared.cache.lock().expect("cache lock poisoned");
            cache.get(&path)
        };
        if let Some(img) = cached {
            if !self.shared.is_stale(generation) {
                let mut cloned = (*img).clone();
                if load_exif && cloned.exif.is_none() {
                    self.request_exif(path, generation);
                }
                cloned.is_preview = false;
                self.shared.emit(DecodePoolEvent::ImageDecoded {
                    generation,
                    image: Box::new(cloned),
                });
                return;
            }
        }

        let mut q = self.shared.queue_lock.lock().expect("queue lock poisoned");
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

        // Update cache protection set so out-of-window images evict before active neighbors
        {
            let mut cache = self.shared.cache.lock().expect("cache lock poisoned");
            cache.set_protected(window_set.clone());
        }

        let mut q = self.shared.queue_lock.lock().expect("queue lock poisoned");
        q.active_window = window_set.clone();

        // Prune queued prefetch jobs that fell outside the active window
        q.prefetch.retain(|job| match job {
            WorkerJob::DecodeFile { path, .. } => window_set.contains(path),
            _ => false,
        });

        let cache = self.shared.cache.lock().expect("cache lock poisoned");
        let mut added = 0usize;
        for target in targets {
            if cache.contains(&target) || q.in_flight_prefetch.contains(&target) {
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
        drop(cache);

        if added > 0 {
            self.shared.queue_cv.notify_all();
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
        self.shared
            .cache
            .lock()
            .expect("cache lock poisoned")
            .clear();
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

fn worker_loop(shared: Arc<PoolShared>) {
    loop {
        let job = {
            let mut q = shared.queue_lock.lock().expect("queue lock poisoned");
            loop {
                if q.shutdown {
                    return;
                }
                if let Some(job) = q.pop_next() {
                    if let WorkerJob::DecodeFile {
                        ref path,
                        priority: DecodePriority::Prefetch,
                        ..
                    } = job
                    {
                        q.in_flight_prefetch.insert(path.clone());
                    }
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

fn handle_decode_file(
    shared: &PoolShared,
    path: PathBuf,
    generation: u64,
    priority: DecodePriority,
    load_exif: bool,
) {
    // Immediate staleness check before touching disk
    match priority {
        DecodePriority::Immediate => {
            if shared.is_stale(generation) {
                return;
            }
        }
        DecodePriority::Prefetch => {
            let in_window = {
                let q = shared.queue_lock.lock().expect("queue lock poisoned");
                q.active_window.contains(&path)
            };
            if !in_window && shared.is_stale(generation) {
                clear_in_flight(shared, &path);
                return;
            }
        }
    }

    // Double-check cache before decoding (another worker may have finished it)
    let already_cached = {
        let mut cache = shared.cache.lock().expect("cache lock poisoned");
        cache.get(&path)
    };
    if let Some(img) = already_cached {
        if priority == DecodePriority::Prefetch {
            clear_in_flight(shared, &path);
            return;
        }
        if !shared.is_stale(generation) {
            let mut cloned = (*img).clone();
            cloned.is_preview = false;
            let need_exif = load_exif && cloned.exif.is_none();
            shared.emit(DecodePoolEvent::ImageDecoded {
                generation,
                image: Box::new(cloned),
            });
            if need_exif {
                let mut q = shared.queue_lock.lock().expect("queue lock poisoned");
                q.exif.push_back(WorkerJob::LoadExif { path, generation });
                shared.queue_cv.notify_one();
            }
        }
        return;
    }

    // Optional fast EXIF thumbnail preview for huge JPEGs on Immediate requests
    if priority == DecodePriority::Immediate && shared.preview_threshold > 0 {
        if let Ok(meta) = std::fs::metadata(&path) {
            if meta.len() >= shared.preview_threshold {
                if let Some(mut preview) = extract_fast_preview(&path) {
                    preview.source_path = Some(path.clone());
                    preview.file_size_bytes = meta.len();
                    if !shared.is_stale(generation) {
                        shared.emit(DecodePoolEvent::ImageDecoded {
                            generation,
                            image: Box::new(preview),
                        });
                    }
                }
            }
        }
    }

    if priority == DecodePriority::Immediate && shared.is_stale(generation) {
        return;
    }

    // Run full decode
    let result = shared.decoder.decode_file(&path, load_exif);

    if priority == DecodePriority::Prefetch {
        clear_in_flight(shared, &path);
    }

    match result {
        Ok(decoded) => {
            let mem = decoded.memory_bytes();
            let arc_img = Arc::new(decoded);

            // Cache result unless it was a stale prefetch no longer in window
            let should_cache = match priority {
                DecodePriority::Immediate => !shared.is_stale(generation),
                DecodePriority::Prefetch => {
                    let q = shared.queue_lock.lock().expect("queue lock poisoned");
                    q.active_window.contains(&path)
                }
            };
            if should_cache {
                let mut cache = shared.cache.lock().expect("cache lock poisoned");
                cache.insert(path.clone(), Arc::clone(&arc_img));
            }

            match priority {
                DecodePriority::Immediate => {
                    // Final staleness gate: never emit superseded image to GPU upload queue!
                    if !shared.is_stale(generation) {
                        shared.emit(DecodePoolEvent::ImageDecoded {
                            generation,
                            image: Box::new((*arc_img).clone()),
                        });
                    }
                }
                DecodePriority::Prefetch => {
                    if should_cache {
                        shared.emit(DecodePoolEvent::PrefetchCached {
                            path,
                            memory_bytes: mem,
                        });
                    }
                }
            }
        }
        Err(err) => {
            if priority == DecodePriority::Immediate && !shared.is_stale(generation) {
                shared.emit(DecodePoolEvent::DecodeFailed {
                    generation,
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
            image: Box::new(img),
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

fn clear_in_flight(shared: &PoolShared, path: &Path) {
    let mut q = shared.queue_lock.lock().expect("queue lock poisoned");
    q.in_flight_prefetch.remove(path);
}

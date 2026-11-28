//! Cancellable, priority-ordered decode pipeline.
//!
//! One `DecodeService` owns a small worker pool and a binary heap ordered by
//! [`DecodePriority`]. Every queued job carries an `Arc<AtomicBool>`; navigation
//! flips the tokens of jobs that leave the prefetch window so workers discard
//! them before spending decode time — and again after decoding, so a late result
//! never reaches the UI.
//!
//! The service owns the latest token per `(file, level)`, which means callers
//! never leak unbounded tokens while still being able to cancel whole windows.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{unbounded, Receiver, Sender};

use crate::error::{PicaError, Result};
use crate::formats::{DecodedFrame, DecoderRegistry};

/// Which quality tier a decode belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DecodeLevel {
    /// Level 0: EXIF thumbnail or tiny scaled decode.
    Preview,
    /// Level 1: DCT-scaled to the viewport's physical pixel size.
    ScreenFit,
    /// Level 2: full resolution, used for zoom and idle prefetch.
    FullRes,
}

/// Ordered so that the highest-priority tier compares greater.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum DecodePriority {
    BackgroundPrefetch = 0,
    ScreenFit = 1,
    FastPreview = 2,
}

impl DecodeLevel {
    pub fn priority(self) -> DecodePriority {
        match self {
            Self::Preview => DecodePriority::FastPreview,
            Self::ScreenFit => DecodePriority::ScreenFit,
            Self::FullRes => DecodePriority::BackgroundPrefetch,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Preview => "preview",
            Self::ScreenFit => "screen-fit",
            Self::FullRes => "full-res",
        }
    }
}

/// A unit of decode work.
#[derive(Debug, Clone)]
pub struct DecodeTask {
    /// Stable identifier assigned by the caller (index within the folder).
    pub file_id: u64,
    pub path: PathBuf,
    pub priority: DecodePriority,
    pub level: DecodeLevel,
    /// `Some(dim)` requests codec-native scaling; `None` means full resolution.
    pub target_max_dim: Option<u32>,
    pub cancel_token: Arc<AtomicBool>,
}

impl DecodeTask {
    pub fn new(
        file_id: u64,
        path: impl Into<PathBuf>,
        level: DecodeLevel,
        target_max_dim: Option<u32>,
    ) -> Self {
        Self {
            file_id,
            path: path.into(),
            priority: level.priority(),
            level,
            target_max_dim,
            cancel_token: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel_token.load(AtomicOrdering::Relaxed)
    }

    pub fn cancel(&self) {
        self.cancel_token.store(true, AtomicOrdering::Release);
    }
}

/// A finished (or failed) decode job.
pub struct DecodeEvent {
    pub task: DecodeTask,
    pub result: Result<DecodedFrame>,
    pub elapsed: Duration,
}

impl DecodeEvent {
    pub fn is_cancelled(&self) -> bool {
        self.task.is_cancelled() || matches!(&self.result, Err(e) if e.is_cancelled())
    }
}

#[derive(Debug)]
struct Queued {
    task: DecodeTask,
    /// Monotonic submission number; earlier jobs win ties (FIFO).
    seq: u64,
}

impl PartialEq for Queued {
    fn eq(&self, other: &Self) -> bool {
        self.seq == other.seq
    }
}
impl Eq for Queued {}

impl Ord for Queued {
    fn cmp(&self, other: &Self) -> Ordering {
        self.task
            .priority
            .cmp(&other.task.priority)
            // Reverse the sequence comparison so the *oldest* job is on top.
            .then_with(|| other.seq.cmp(&self.seq))
    }
}
impl PartialOrd for Queued {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Default)]
struct QueueState {
    heap: BinaryHeap<Queued>,
    next_seq: u64,
    stop: bool,
}

type TaskKey = (u64, DecodeLevel);

/// The live request for a `(file, level)` slot.
///
/// The token lets navigation cancel it; the target size lets a genuine change
/// (e.g. a resize) replace it while an identical request is coalesced.
struct ActiveRequest {
    token: Arc<AtomicBool>,
    target_max_dim: Option<u32>,
}

struct Shared {
    state: Mutex<QueueState>,
    cv: Condvar,
    active: Mutex<HashMap<TaskKey, ActiveRequest>>,
}

impl Shared {
    fn new() -> Self {
        Self {
            state: Mutex::new(QueueState::default()),
            cv: Condvar::new(),
            active: Mutex::new(HashMap::new()),
        }
    }
}

/// A priority decode pool with cooperative cancellation.
pub struct DecodeService {
    shared: Arc<Shared>,
    results: Receiver<DecodeEvent>,
    workers: Vec<JoinHandle<()>>,
    worker_count: usize,
}

impl DecodeService {
    /// Starts `worker_count` threads (clamped to 2..=8 by the caller's value,
    /// defaulting to available parallelism).
    pub fn new(
        registry: Arc<DecoderRegistry>,
        worker_count: Option<usize>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let workers = worker_count.unwrap_or_else(|| {
            thread::available_parallelism()
                .map(|n| n.get().clamp(2, 6))
                .unwrap_or(4)
        });
        let workers = workers.clamp(1, 16);

        let shared = Arc::new(Shared::new());
        let (tx, rx) = unbounded();

        let mut handles = Vec::with_capacity(workers);
        for index in 0..workers {
            let shared = Arc::clone(&shared);
            let registry = Arc::clone(&registry);
            let tx = tx.clone();
            let wake = Arc::clone(&wake);
            let handle = thread::Builder::new()
                .name(format!("pica-decode-{index}"))
                .spawn(move || worker_loop(shared, registry, tx, wake))
                .expect("failed to spawn decode worker");
            handles.push(handle);
        }

        Self {
            shared,
            results: rx,
            workers: handles,
            worker_count: workers,
        }
    }

    pub fn worker_count(&self) -> usize {
        self.worker_count
    }

    /// Enqueues a job.
    ///
    /// If an identical request (same file, level and target size) is already
    /// queued or decoding, this is a no-op: restarting it would throw away
    /// useful work — and with a non-abortable full-res decode, do so again and
    /// again during key-repeat navigation. A request with a different target
    /// size (e.g. after a window resize) replaces and cancels the old one.
    pub fn submit(&self, task: DecodeTask) {
        if task.is_cancelled() {
            return;
        }

        {
            let state = self.shared.state.lock().expect("queue poisoned");
            if state.stop {
                return;
            }
        }

        let key = (task.file_id, task.level);
        {
            let mut active = self.shared.active.lock().expect("active map poisoned");
            if let Some(existing) = active.get(&key) {
                if !existing.token.load(AtomicOrdering::Relaxed)
                    && target_at_least(existing.target_max_dim, task.target_max_dim)
                {
                    // Already queued or in flight with a request at least as
                    // demanding as this one. Re-planning after a resize may ask
                    // for a smaller copy; keep the larger one.
                    return;
                }
            }
            let previous = active.insert(
                key,
                ActiveRequest {
                    token: Arc::clone(&task.cancel_token),
                    target_max_dim: task.target_max_dim,
                },
            );
            if let Some(previous) = previous {
                if !Arc::ptr_eq(&previous.token, &task.cancel_token) {
                    previous.token.store(true, AtomicOrdering::Release);
                }
            }
        }

        let mut state = self.shared.state.lock().expect("queue poisoned");
        if state.stop {
            return;
        }
        let seq = state.next_seq;
        state.next_seq = state.next_seq.wrapping_add(1);
        state.heap.push(Queued { task, seq });
        drop(state);
        self.shared.cv.notify_one();
    }

    /// Cancels and forgets every queued job for one file.
    pub fn cancel_file(&self, file_id: u64) {
        let mut active = self.shared.active.lock().expect("active map poisoned");
        active.retain(|(id, _), request| {
            if *id == file_id {
                request.token.store(true, AtomicOrdering::Release);
                false
            } else {
                true
            }
        });
    }

    /// Cancels every job whose file is not in `keep` — the prefetch-window
    /// transition that makes rapid navigation responsive.
    pub fn cancel_except(&self, keep: &[u64]) {
        let keep: HashSet<u64> = keep.iter().copied().collect();
        let mut active = self.shared.active.lock().expect("active map poisoned");
        active.retain(|(file_id, _), request| {
            if keep.contains(file_id) {
                true
            } else {
                request.token.store(true, AtomicOrdering::Release);
                false
            }
        });
    }

    /// Cancels everything and drops the pending queue.
    pub fn cancel_all(&self) {
        let mut active = self.shared.active.lock().expect("active map poisoned");
        for request in active.values() {
            request.token.store(true, AtomicOrdering::Release);
        }
        active.clear();
        let mut state = self.shared.state.lock().expect("queue poisoned");
        state.heap.clear();
    }

    pub fn pending_jobs(&self) -> usize {
        self.shared.state.lock().expect("queue poisoned").heap.len()
    }

    /// Non-blocking result poll; call from the event loop.
    pub fn try_next(&self) -> Option<DecodeEvent> {
        self.results.try_recv().ok()
    }

    /// Blocking wait with timeout, primarily for tests and batch tools.
    pub fn recv_timeout(&self, timeout: Duration) -> Option<DecodeEvent> {
        self.results.recv_timeout(timeout).ok()
    }

    /// Drains all currently available results.
    pub fn drain(&self) -> Vec<DecodeEvent> {
        let mut events = Vec::new();
        while let Some(event) = self.try_next() {
            events.push(event);
        }
        events
    }

    /// Stops the pool and waits for workers (in-flight codec calls finish).
    pub fn shutdown(&mut self) {
        {
            let mut state = self.shared.state.lock().expect("queue poisoned");
            state.stop = true;
            state.heap.clear();
        }
        if let Ok(mut active) = self.shared.active.lock() {
            for request in active.values() {
                request.token.store(true, AtomicOrdering::Release);
            }
            active.clear();
        }
        self.shared.cv.notify_all();
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

impl Drop for DecodeService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn worker_loop(
    shared: Arc<Shared>,
    registry: Arc<DecoderRegistry>,
    results: Sender<DecodeEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    loop {
        let queued = {
            let mut state = shared.state.lock().expect("queue poisoned");
            while state.heap.is_empty() && !state.stop {
                state = shared
                    .cv
                    .wait(state)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            if state.stop {
                return;
            }
            match state.heap.pop() {
                Some(queued) => queued,
                None => continue,
            }
        };

        let key = (queued.task.file_id, queued.task.level);
        let token = Arc::clone(&queued.task.cancel_token);

        if queued.task.is_cancelled() {
            retire(&shared, key, &token);
            continue;
        }

        let started = Instant::now();
        let result = decode_task(&registry, &queued.task);
        let elapsed = started.elapsed();

        // The result may have become stale while it was being computed.
        if queued.task.is_cancelled() {
            retire(&shared, key, &token);
            continue;
        }
        if let Err(error) = &result {
            if error.is_cancelled() {
                retire(&shared, key, &token);
                continue;
            }
        }

        if results
            .send(DecodeEvent {
                task: queued.task,
                result,
                elapsed,
            })
            .is_err()
        {
            retire(&shared, key, &token);
            return;
        }
        retire(&shared, key, &token);
        wake();
    }
}

/// Removes a finished request from the active map, but only if it is still the
/// request that this worker owns. A newer submission may have replaced it.
/// Does a running request produce at least the pixels a new request needs?
fn target_at_least(existing: Option<u32>, requested: Option<u32>) -> bool {
    match (existing, requested) {
        // `None` is full resolution.
        (None, _) => true,
        (Some(_), None) => false,
        (Some(existing), Some(requested)) => existing >= requested,
    }
}

fn retire(shared: &Shared, key: TaskKey, token: &Arc<AtomicBool>) {
    if let Ok(mut active) = shared.active.lock() {
        if active
            .get(&key)
            .is_some_and(|request| Arc::ptr_eq(&request.token, token))
        {
            active.remove(&key);
        }
    }
}

fn decode_task(registry: &DecoderRegistry, task: &DecodeTask) -> Result<DecodedFrame> {
    let decoder = registry
        .decoder_for(&task.path)
        .ok_or_else(|| PicaError::Unsupported(task.path.display().to_string()))?;

    match task.level {
        DecodeLevel::Preview => {
            match decoder.decode_fast_preview(&task.path, &task.cancel_token)? {
                Some(frame) => Ok(frame),
                None => {
                    let mut frame = decoder.decode_scaled(&task.path, 320, &task.cancel_token)?;
                    frame.is_preview = true;
                    Ok(frame)
                }
            }
        }
        DecodeLevel::ScreenFit => {
            let max_dim = task.target_max_dim.unwrap_or(2048).max(1);
            decoder.decode_scaled(&task.path, max_dim, &task.cancel_token)
        }
        DecodeLevel::FullRes => decoder.decode_full(&task.path, &task.cancel_token),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::{FormatDecoder, Probe};
    use crate::image_buf::ImageBuf;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::time::Duration;

    struct FakeDecoder {
        delay: Duration,
        calls: Arc<AtomicUsize>,
    }

    impl FakeDecoder {
        fn count(&self) {
            self.calls.fetch_add(1, AtomicOrdering::Relaxed);
        }

        fn frame() -> DecodedFrame {
            let img = ImageBuf::from_rgba8(1, 1, vec![255, 0, 0, 255]).unwrap();
            DecodedFrame {
                width: 1,
                height: 1,
                pixels_rgba8: img.into_rgba8(),
                is_preview: false,
                orientation: 1,
                icc_applied: false,
                source_width: 1,
                source_height: 1,
            }
        }
    }

    impl FormatDecoder for FakeDecoder {
        fn name(&self) -> &'static str {
            "FAKE"
        }
        fn supports(&self, ext: &str) -> bool {
            ext == "fake"
        }
        fn probe(&self, _path: &Path) -> Result<Probe> {
            Ok(Probe {
                format: "FAKE",
                width: 1,
                height: 1,
                orientation: 1,
                has_embedded_thumbnail: false,
                has_icc_profile: false,
            })
        }
        fn decode_fast_preview(
            &self,
            _path: &Path,
            _cancel: &AtomicBool,
        ) -> Result<Option<DecodedFrame>> {
            self.count();
            thread::sleep(self.delay);
            Ok(Some(Self::frame()))
        }
        fn decode_scaled(
            &self,
            _path: &Path,
            _max_dim: u32,
            _cancel: &AtomicBool,
        ) -> Result<DecodedFrame> {
            self.count();
            thread::sleep(self.delay);
            Ok(Self::frame())
        }
        fn decode_full(&self, _path: &Path, _cancel: &AtomicBool) -> Result<DecodedFrame> {
            self.count();
            thread::sleep(self.delay);
            Ok(Self::frame())
        }
    }

    fn service(delay_ms: u64) -> (DecodeService, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut registry = DecoderRegistry::new_default();
        registry.register(Box::new(FakeDecoder {
            delay: Duration::from_millis(delay_ms),
            calls: Arc::clone(&calls),
        }));
        (
            DecodeService::new(Arc::new(registry), Some(2), Arc::new(|| {})),
            calls,
        )
    }

    #[test]
    fn priority_ordering_prefers_preview_then_fifo() {
        let mut heap = BinaryHeap::new();
        let mut push = |priority, seq| {
            heap.push(Queued {
                task: DecodeTask {
                    file_id: seq,
                    path: PathBuf::from("x.fake"),
                    priority,
                    level: DecodeLevel::FullRes,
                    target_max_dim: None,
                    cancel_token: Arc::new(AtomicBool::new(false)),
                },
                seq,
            });
        };
        push(DecodePriority::BackgroundPrefetch, 0);
        push(DecodePriority::ScreenFit, 1);
        push(DecodePriority::FastPreview, 2);
        push(DecodePriority::FastPreview, 3);

        assert_eq!(heap.pop().unwrap().seq, 2, "oldest preview first");
        assert_eq!(heap.pop().unwrap().seq, 3);
        assert_eq!(heap.pop().unwrap().seq, 1);
        assert_eq!(heap.pop().unwrap().seq, 0);
    }

    #[test]
    fn decodes_and_reports_events() {
        let (svc, _calls) = service(0);
        svc.submit(DecodeTask::new(
            1,
            "a.fake",
            DecodeLevel::ScreenFit,
            Some(64),
        ));
        let event = svc
            .recv_timeout(Duration::from_secs(2))
            .expect("decode should complete");
        assert_eq!(event.task.file_id, 1);
        assert!(event.result.is_ok());
        assert_eq!(event.task.level, DecodeLevel::ScreenFit);
    }

    #[test]
    fn cancellation_after_submit_suppresses_result() {
        let (svc, _calls) = service(80);
        let task = DecodeTask::new(7, "slow.fake", DecodeLevel::FullRes, None);
        let token = Arc::clone(&task.cancel_token);
        svc.submit(task);
        token.store(true, AtomicOrdering::Release);
        assert!(
            svc.recv_timeout(Duration::from_millis(400)).is_none(),
            "cancelled job must not deliver an event"
        );
    }

    #[test]
    fn cancel_except_keeps_only_window_files() {
        let (svc, _calls) = service(60);
        let t1 = DecodeTask::new(1, "keep.fake", DecodeLevel::Preview, Some(64));
        let t2 = DecodeTask::new(2, "drop.fake", DecodeLevel::Preview, Some(64));
        let tok2 = Arc::clone(&t2.cancel_token);
        svc.submit(t1);
        svc.submit(t2);
        svc.cancel_except(&[1]);
        assert!(tok2.load(AtomicOrdering::Acquire));
        let event = svc
            .recv_timeout(Duration::from_secs(2))
            .expect("kept file should decode");
        assert_eq!(event.task.file_id, 1);
        assert!(svc.recv_timeout(Duration::from_millis(200)).is_none());
    }

    #[test]
    fn identical_request_is_coalesced_not_restarted() {
        let (svc, calls) = service(40);
        let first = DecodeTask::new(5, "x.fake", DecodeLevel::Preview, Some(64));
        let first_token = Arc::clone(&first.cancel_token);
        svc.submit(first);
        svc.submit(DecodeTask::new(5, "x.fake", DecodeLevel::Preview, Some(64)));

        assert!(
            !first_token.load(AtomicOrdering::Acquire),
            "an identical queued request must not be cancelled"
        );
        let event = svc
            .recv_timeout(Duration::from_secs(2))
            .expect("coalesced request should still decode");
        assert_eq!(event.task.file_id, 5);
        assert!(svc.recv_timeout(Duration::from_millis(200)).is_none());
        assert_eq!(calls.load(AtomicOrdering::Relaxed), 1);
    }

    #[test]
    fn in_flight_request_is_not_restarted() {
        let (svc, calls) = service(150);
        let first = DecodeTask::new(6, "slow.fake", DecodeLevel::ScreenFit, Some(64));
        let first_token = Arc::clone(&first.cancel_token);
        svc.submit(first);
        thread::sleep(Duration::from_millis(30)); // let a worker pick it up
        svc.submit(DecodeTask::new(
            6,
            "slow.fake",
            DecodeLevel::ScreenFit,
            Some(64),
        ));

        assert!(!first_token.load(AtomicOrdering::Acquire));
        let event = svc
            .recv_timeout(Duration::from_secs(2))
            .expect("in-flight request should finish");
        assert_eq!(event.task.file_id, 6);
        assert_eq!(calls.load(AtomicOrdering::Relaxed), 1);
    }

    #[test]
    fn smaller_target_does_not_replace_a_larger_request() {
        let (svc, _calls) = service(100);
        let first = DecodeTask::new(9, "x.fake", DecodeLevel::ScreenFit, Some(3000));
        let first_token = Arc::clone(&first.cancel_token);
        svc.submit(first);
        svc.submit(DecodeTask::new(
            9,
            "x.fake",
            DecodeLevel::ScreenFit,
            Some(1500),
        ));
        assert!(
            !first_token.load(AtomicOrdering::Acquire),
            "a larger in-flight decode already covers the smaller target"
        );
        let event = svc
            .recv_timeout(Duration::from_secs(2))
            .expect("original request should finish");
        assert_eq!(event.task.target_max_dim, Some(3000));
    }

    #[test]
    fn changed_target_replaces_the_running_request() {
        let (svc, _calls) = service(100);
        let first = DecodeTask::new(8, "x.fake", DecodeLevel::ScreenFit, Some(64));
        let first_token = Arc::clone(&first.cancel_token);
        svc.submit(first);
        svc.submit(DecodeTask::new(
            8,
            "x.fake",
            DecodeLevel::ScreenFit,
            Some(128),
        ));
        assert!(first_token.load(AtomicOrdering::Acquire));
        let event = svc
            .recv_timeout(Duration::from_secs(2))
            .expect("replacement should decode");
        assert_eq!(event.task.target_max_dim, Some(128));
    }
}

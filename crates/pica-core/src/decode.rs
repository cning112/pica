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
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{unbounded, Receiver, Sender};

use crate::error::{PicaError, Result};
use crate::fit::DecodeTarget;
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
    /// How large the result has to be.
    pub target: DecodeTarget,
    pub cancel_token: Arc<AtomicBool>,
}

impl DecodeTask {
    pub fn new(
        file_id: u64,
        path: impl Into<PathBuf>,
        level: DecodeLevel,
        target: DecodeTarget,
    ) -> Self {
        Self {
            file_id,
            path: path.into(),
            priority: level.priority(),
            level,
            target,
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
/// The token lets navigation cancel it; the target lets a genuine change (a
/// larger window, a rotation or crop) replace it while a request it already
/// satisfies is coalesced.
struct ActiveRequest {
    token: Arc<AtomicBool>,
    target: DecodeTarget,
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
    /// If a request for the same file and level that already satisfies this
    /// target is queued, running, or finished but not yet collected, this is a
    /// no-op: restarting it would throw away
    /// useful work — and with a non-abortable full-res decode, do so again and
    /// again during key-repeat navigation. Otherwise (e.g. the window grew or
    /// the image was rotated) the new request replaces and cancels the old one.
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
                    && existing.target.satisfies(&task.target)
                {
                    return;
                }
            }
            let previous = active.insert(
                key,
                ActiveRequest {
                    token: Arc::clone(&task.cancel_token),
                    target: task.target,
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
        self.results
            .try_recv()
            .ok()
            .map(|event| self.collect(event))
    }

    /// Blocking wait with timeout, primarily for tests and batch tools.
    pub fn recv_timeout(&self, timeout: Duration) -> Option<DecodeEvent> {
        self.results
            .recv_timeout(timeout)
            .ok()
            .map(|event| self.collect(event))
    }

    /// A request stays active until its result is handed out; otherwise a
    /// caller that re-plans before reading the result would decode it twice.
    fn collect(&self, event: DecodeEvent) -> DecodeEvent {
        retire(
            &self.shared,
            (event.task.file_id, event.task.level),
            &event.task.cancel_token,
        );
        event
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
        let result = decode_contained(&registry, &queued.task);
        let elapsed = started.elapsed();

        // The result may have become stale while it was being computed. A format
        // with no quick preview has nothing to report either.
        let Some(result) = result.transpose().filter(|_| !queued.task.is_cancelled()) else {
            retire(&shared, key, &token);
            continue;
        };
        if let Err(error) = &result {
            if error.is_cancelled() {
                retire(&shared, key, &token);
                continue;
            }
        }

        // The request stays active until the result is collected.
        if results
            .send(DecodeEvent {
                task: queued.task,
                result,
                elapsed,
            })
            .is_err()
        {
            return;
        }
        wake();
    }
}

/// Removes a request from the active map, but only if it is still the one that
/// holds `token`. A newer submission may have replaced it.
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

/// Runs one job so that a panicking decoder costs that image only (ADR-0003).
/// Decoders share no mutable state with the service, so unwinding past one
/// cannot leave anything inconsistent.
fn decode_contained(registry: &DecoderRegistry, task: &DecodeTask) -> Result<Option<DecodedFrame>> {
    panic::catch_unwind(AssertUnwindSafe(|| decode_task(registry, task))).unwrap_or_else(
        |payload| {
            let reason = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("unknown reason");
            Err(PicaError::decode(
                &task.path,
                format!("decoder crashed: {reason}"),
            ))
        },
    )
}

/// `Ok(None)`: there is no quick preview for this file.
fn decode_task(registry: &DecoderRegistry, task: &DecodeTask) -> Result<Option<DecodedFrame>> {
    let decoder = registry
        .decoder_for(&task.path)
        .ok_or_else(|| PicaError::Unsupported(task.path.display().to_string()))?;

    match task.level {
        DecodeLevel::Preview => decoder.decode_fast_preview(&task.path, &task.cancel_token),
        DecodeLevel::ScreenFit => decoder
            .decode_scaled(&task.path, task.target, &task.cancel_token)
            .map(Some),
        DecodeLevel::FullRes => decoder
            .decode_full(&task.path, &task.cancel_token)
            .map(Some),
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
            _target: DecodeTarget,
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
                    target: DecodeTarget::Full,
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
            DecodeTarget::LongEdge(64),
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
        let task = DecodeTask::new(7, "slow.fake", DecodeLevel::FullRes, DecodeTarget::Full);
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
        let t1 = DecodeTask::new(
            1,
            "keep.fake",
            DecodeLevel::Preview,
            DecodeTarget::LongEdge(64),
        );
        let t2 = DecodeTask::new(
            2,
            "drop.fake",
            DecodeLevel::Preview,
            DecodeTarget::LongEdge(64),
        );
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
        let first = DecodeTask::new(
            5,
            "x.fake",
            DecodeLevel::Preview,
            DecodeTarget::LongEdge(64),
        );
        let first_token = Arc::clone(&first.cancel_token);
        svc.submit(first);
        svc.submit(DecodeTask::new(
            5,
            "x.fake",
            DecodeLevel::Preview,
            DecodeTarget::LongEdge(64),
        ));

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
        let first = DecodeTask::new(
            6,
            "slow.fake",
            DecodeLevel::ScreenFit,
            DecodeTarget::LongEdge(64),
        );
        let first_token = Arc::clone(&first.cancel_token);
        svc.submit(first);
        thread::sleep(Duration::from_millis(30)); // let a worker pick it up
        svc.submit(DecodeTask::new(
            6,
            "slow.fake",
            DecodeLevel::ScreenFit,
            DecodeTarget::LongEdge(64),
        ));

        assert!(!first_token.load(AtomicOrdering::Acquire));
        let event = svc
            .recv_timeout(Duration::from_secs(2))
            .expect("in-flight request should finish");
        assert_eq!(event.task.file_id, 6);
        assert_eq!(calls.load(AtomicOrdering::Relaxed), 1);
    }

    /// Panics on every decode, like a codec hitting a malformed file.
    struct PanickingDecoder;

    impl FormatDecoder for PanickingDecoder {
        fn name(&self) -> &'static str {
            "BOOM"
        }
        fn supports(&self, ext: &str) -> bool {
            ext == "boom"
        }
        fn probe(&self, _path: &Path) -> Result<Probe> {
            panic!("probe exploded")
        }
        fn decode_fast_preview(
            &self,
            _path: &Path,
            _cancel: &AtomicBool,
        ) -> Result<Option<DecodedFrame>> {
            panic!("preview exploded")
        }
        fn decode_scaled(
            &self,
            _path: &Path,
            _target: DecodeTarget,
            _cancel: &AtomicBool,
        ) -> Result<DecodedFrame> {
            panic!("scaled decode exploded")
        }
        fn decode_full(&self, _path: &Path, _cancel: &AtomicBool) -> Result<DecodedFrame> {
            panic!("full decode exploded")
        }
    }

    #[test]
    fn a_panicking_decoder_reports_an_error_and_the_worker_survives() {
        let mut registry = DecoderRegistry::new_default();
        registry.register(Box::new(PanickingDecoder));
        registry.register(Box::new(FakeDecoder {
            delay: Duration::ZERO,
            calls: Arc::default(),
        }));
        // One worker: if the panic killed it, nothing else could finish.
        let svc = DecodeService::new(Arc::new(registry), Some(1), Arc::new(|| {}));
        let boom = || DecodeTask::new(1, "bad.boom", DecodeLevel::FullRes, DecodeTarget::Full);
        let wait = || {
            svc.recv_timeout(Duration::from_secs(5))
                .expect("every job reports back")
        };

        svc.submit(boom());
        let error = wait().result.unwrap_err().to_string();
        assert!(error.contains("full decode exploded"), "{error}");

        svc.submit(DecodeTask::new(
            2,
            "good.fake",
            DecodeLevel::FullRes,
            DecodeTarget::Full,
        ));
        assert!(wait().result.is_ok());

        // The failed request's slot was released, so it can be asked again.
        svc.submit(boom());
        assert!(wait().result.is_err());
    }

    #[test]
    fn a_format_without_a_quick_preview_delivers_nothing_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        // Never read: the preview is declined before the file is opened.
        std::fs::write(&path, b"").unwrap();
        let svc = DecodeService::new(
            Arc::new(DecoderRegistry::new_default()),
            Some(1),
            Arc::new(|| {}),
        );
        let preview =
            || DecodeTask::new(1, &path, DecodeLevel::Preview, DecodeTarget::LongEdge(320));
        svc.submit(preview());
        assert!(svc.recv_timeout(Duration::from_millis(300)).is_none());
        // The slot was released, so asking again is accepted and also quiet.
        svc.submit(preview());
        assert!(svc.recv_timeout(Duration::from_millis(100)).is_none());
        assert!(svc.shared.active.lock().unwrap().is_empty());
    }

    #[test]
    fn a_finished_but_uncollected_result_still_coalesces() {
        let (svc, calls) = service(0);
        let task = || DecodeTask::new(3, "x.fake", DecodeLevel::FullRes, DecodeTarget::Full);
        svc.submit(task());
        // Wait until the result is sitting in the channel, unread.
        while svc.results.is_empty() {
            thread::sleep(Duration::from_millis(1));
        }
        svc.submit(task());
        assert!(svc.recv_timeout(Duration::from_secs(2)).is_some());
        assert!(svc.recv_timeout(Duration::from_millis(200)).is_none());
        assert_eq!(calls.load(AtomicOrdering::Relaxed), 1);

        // Once collected, the same request decodes again.
        svc.submit(task());
        assert!(svc.recv_timeout(Duration::from_secs(2)).is_some());
        assert_eq!(calls.load(AtomicOrdering::Relaxed), 2);
    }

    #[test]
    fn smaller_target_does_not_replace_a_larger_request() {
        let (svc, _calls) = service(100);
        let first = DecodeTask::new(
            9,
            "x.fake",
            DecodeLevel::ScreenFit,
            DecodeTarget::LongEdge(3000),
        );
        let first_token = Arc::clone(&first.cancel_token);
        svc.submit(first);
        svc.submit(DecodeTask::new(
            9,
            "x.fake",
            DecodeLevel::ScreenFit,
            DecodeTarget::LongEdge(1500),
        ));
        assert!(
            !first_token.load(AtomicOrdering::Acquire),
            "a larger in-flight decode already covers the smaller target"
        );
        let event = svc
            .recv_timeout(Duration::from_secs(2))
            .expect("original request should finish");
        assert_eq!(event.task.target, DecodeTarget::LongEdge(3000));
    }

    #[test]
    fn changed_target_replaces_the_running_request() {
        let (svc, _calls) = service(100);
        let first = DecodeTask::new(
            8,
            "x.fake",
            DecodeLevel::ScreenFit,
            DecodeTarget::LongEdge(64),
        );
        let first_token = Arc::clone(&first.cancel_token);
        svc.submit(first);
        svc.submit(DecodeTask::new(
            8,
            "x.fake",
            DecodeLevel::ScreenFit,
            DecodeTarget::LongEdge(128),
        ));
        assert!(first_token.load(AtomicOrdering::Acquire));
        let event = svc
            .recv_timeout(Duration::from_secs(2))
            .expect("replacement should decode");
        assert_eq!(event.task.target, DecodeTarget::LongEdge(128));
    }
}

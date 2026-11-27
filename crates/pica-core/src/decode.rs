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

struct Shared {
    state: Mutex<QueueState>,
    cv: Condvar,
    tokens: Mutex<HashMap<TaskKey, Arc<AtomicBool>>>,
}

impl Shared {
    fn new() -> Self {
        Self {
            state: Mutex::new(QueueState::default()),
            cv: Condvar::new(),
            tokens: Mutex::new(HashMap::new()),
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

    /// Enqueues a job. If another job exists for the same `(file, level)`, its
    /// token is cancelled first so stale work cannot win.
    pub fn submit(&self, task: DecodeTask) {
        if task.is_cancelled() {
            return;
        }

        let key = (task.file_id, task.level);
        {
            let mut tokens = self.shared.tokens.lock().expect("token map poisoned");
            if let Some(previous) = tokens.insert(key, Arc::clone(&task.cancel_token)) {
                if !Arc::ptr_eq(&previous, &task.cancel_token) {
                    previous.store(true, AtomicOrdering::Release);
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
        let mut tokens = self.shared.tokens.lock().expect("token map poisoned");
        tokens.retain(|(id, _), token| {
            if *id == file_id {
                token.store(true, AtomicOrdering::Release);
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
        let mut tokens = self.shared.tokens.lock().expect("token map poisoned");
        tokens.retain(|(file_id, _), token| {
            if keep.contains(file_id) {
                true
            } else {
                token.store(true, AtomicOrdering::Release);
                false
            }
        });
    }

    /// Cancels everything and drops the pending queue.
    pub fn cancel_all(&self) {
        let mut tokens = self.shared.tokens.lock().expect("token map poisoned");
        for token in tokens.values() {
            token.store(true, AtomicOrdering::Release);
        }
        tokens.clear();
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

        if queued.task.is_cancelled() {
            continue;
        }

        let started = Instant::now();
        let result = decode_task(&registry, &queued.task);
        let elapsed = started.elapsed();

        // The result may have become stale while it was being computed.
        if queued.task.is_cancelled() {
            continue;
        }
        if let Err(error) = &result {
            if error.is_cancelled() {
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
            return;
        }
        wake();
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
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    struct FakeDecoder {
        delay: Duration,
    }

    impl FakeDecoder {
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
            thread::sleep(self.delay);
            Ok(Some(Self::frame()))
        }
        fn decode_scaled(
            &self,
            _path: &Path,
            _max_dim: u32,
            _cancel: &AtomicBool,
        ) -> Result<DecodedFrame> {
            thread::sleep(self.delay);
            Ok(Self::frame())
        }
        fn decode_full(&self, _path: &Path, _cancel: &AtomicBool) -> Result<DecodedFrame> {
            thread::sleep(self.delay);
            Ok(Self::frame())
        }
    }

    fn service(delay_ms: u64) -> DecodeService {
        let mut registry = DecoderRegistry::new_default();
        registry.register(Box::new(FakeDecoder {
            delay: Duration::from_millis(delay_ms),
        }));
        DecodeService::new(Arc::new(registry), Some(2), Arc::new(|| {}))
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
        let svc = service(0);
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
        let svc = service(80);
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
        let svc = service(60);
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
    fn submitting_same_level_cancels_previous_token() {
        let svc = service(0);
        let first = DecodeTask::new(5, "x.fake", DecodeLevel::Preview, Some(64));
        let first_token = Arc::clone(&first.cancel_token);
        svc.submit(first);
        let second = DecodeTask::new(5, "x.fake", DecodeLevel::Preview, Some(128));
        svc.submit(second);
        assert!(first_token.load(AtomicOrdering::Acquire));
    }
}

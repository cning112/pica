//! Non-destructive edit sidecars with crash-safe atomic writes.
//!
//! Each image gets a sibling `photo.jpg.sidecar.json`. Writes go through a
//! temporary file followed by `fsync` and `rename`, so a crash can leave either
//! the old sidecar or the new one — never a truncated file.
//!
//! No original pixels are ever modified here; export is a separate, explicit
//! operation.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::error::{PicaError, Result};
use crate::protect::check_writable_beside;

pub const SCHEMA_VERSION: u32 = 1;
pub const SIDECAR_SUFFIX: &str = ".sidecar.json";

fn default_version() -> u32 {
    SCHEMA_VERSION
}
fn default_contrast() -> f32 {
    1.0
}
fn default_crop() -> CropRect {
    CropRect::FULL
}

/// A normalized crop rectangle in image space (0..=1 on each axis).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CropRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl CropRect {
    pub const FULL: Self = Self {
        x: 0.0,
        y: 0.0,
        width: 1.0,
        height: 1.0,
    };

    pub fn is_full(&self) -> bool {
        const EPS: f32 = 1e-4;
        (self.x - 0.0).abs() < EPS
            && (self.y - 0.0).abs() < EPS
            && (self.width - 1.0).abs() < EPS
            && (self.height - 1.0).abs() < EPS
    }

    fn normalized(self) -> Self {
        let x = self.x.clamp(0.0, 1.0);
        let y = self.y.clamp(0.0, 1.0);
        let width = self.width.clamp(1e-3, 1.0);
        let height = self.height.clamp(1e-3, 1.0);
        Self {
            x: x.min(1.0 - 1e-3),
            y: y.min(1.0 - 1e-3),
            width: width.min(1.0 - x),
            height: height.min(1.0 - y),
        }
    }
}

impl Default for CropRect {
    fn default() -> Self {
        Self::FULL
    }
}

/// The entire non-destructive edit stack for one image.
///
/// Unknown JSON fields are preserved on read/write round-trips only if the app
/// adds them to this struct; forward-compatible readers simply ignore extras.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EditStack {
    #[serde(default = "default_version")]
    pub version: u32,
    /// Clockwise rotation in 90° steps, normalized to 0..=3.
    pub rotation_quarters: i32,
    #[serde(default = "default_crop")]
    pub crop: CropRect,
    pub exposure_ev: f32,
    #[serde(default = "default_contrast")]
    pub contrast: f32,
    /// Milliseconds since the Unix epoch, set by [`EditStack::touch`].
    pub updated_unix_ms: u64,
}

impl Default for EditStack {
    fn default() -> Self {
        Self {
            version: SCHEMA_VERSION,
            rotation_quarters: 0,
            crop: CropRect::FULL,
            exposure_ev: 0.0,
            contrast: 1.0,
            updated_unix_ms: 0,
        }
    }
}

impl EditStack {
    /// A stack that renders the original image unchanged.
    pub fn is_identity(&self) -> bool {
        self.normalized_rotation() == 0
            && self.crop.is_full()
            && self.exposure_ev.abs() < 1e-4
            && (self.contrast - 1.0).abs() < 1e-4
    }

    /// Whether two stacks render the same, whenever each was saved.
    pub fn same_adjustments(&self, other: &Self) -> bool {
        self.normalized_rotation() == other.normalized_rotation()
            && self.crop == other.crop
            && self.exposure_ev == other.exposure_ev
            && self.contrast == other.contrast
    }

    pub fn normalized_rotation(&self) -> i32 {
        self.rotation_quarters.rem_euclid(4)
    }

    /// Clamps values loaded from disk (or set by UI code) into safe ranges.
    pub fn normalize(&mut self) {
        self.version = self.version.max(1);
        self.rotation_quarters = self.normalized_rotation();
        self.crop = self.crop.normalized();
        self.exposure_ev = if self.exposure_ev.is_finite() {
            self.exposure_ev.clamp(-6.0, 6.0)
        } else {
            0.0
        };
        self.contrast = if self.contrast.is_finite() {
            self.contrast.clamp(0.0, 4.0)
        } else {
            1.0
        };
    }

    pub fn touch(&mut self) {
        self.updated_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
    }
}

/// `photo.jpg` → `photo.jpg.sidecar.json`, next to the original.
pub fn sidecar_path(image: &Path) -> PathBuf {
    let mut name = image.as_os_str().to_os_string();
    name.push(SIDECAR_SUFFIX);
    PathBuf::from(name)
}

fn temp_path(image: &Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = image
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "image".to_string());
    let tmp_name = format!(".{file_name}.sidecar.tmp.{pid}.{counter}");
    image.with_file_name(tmp_name)
}

/// Loads the sidecar for `image`, returning `None` when it does not exist.
/// Malformed JSON is reported as an error (the app can decide whether to
/// overwrite it or keep it for forensics).
pub fn load(image: &Path) -> Result<Option<EditStack>> {
    let path = sidecar_path(image);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(PicaError::io(&path, error)),
    };
    let mut stack: EditStack = serde_json::from_slice(&bytes)
        .map_err(|e| PicaError::decode(&path, format!("invalid sidecar JSON: {e}")))?;
    stack.normalize();
    Ok(Some(stack))
}

/// Atomically writes the edit stack for `image`.
///
/// Order: serialize → unique temp file → write → `sync_all` → `rename` →
/// best-effort parent-directory fsync. The temp file is removed on failure.
///
/// Refuses to write inside a photo library, or over a sidecar this version
/// cannot fully read (ADR-0011).
pub fn save_atomic(image: &Path, stack: &EditStack) -> Result<()> {
    check_writable_beside(image)?;
    let target = sidecar_path(image);
    check_replaceable(&target)?;
    let mut stack = stack.clone();
    stack.normalize();

    let mut bytes = serde_json::to_vec_pretty(&stack)
        .map_err(|e| PicaError::Invalid(format!("could not serialize sidecar: {e}")))?;
    bytes.push(b'\n');

    let tmp = temp_path(image);
    let write_result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        file.write_all(&bytes)?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &target)?;
        sync_parent_dir(&target);
        Ok(())
    })();

    if let Err(error) = write_result {
        let _ = fs::remove_file(&tmp);
        return Err(PicaError::io(&target, error));
    }
    Ok(())
}

/// An existing sidecar may only be replaced if nothing in it would be lost.
fn check_replaceable(sidecar: &Path) -> Result<()> {
    let bytes = match fs::read(sidecar) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(PicaError::io(sidecar, error)),
    };
    let name = sidecar
        .file_name()
        .unwrap_or(sidecar.as_os_str())
        .to_string_lossy();
    match serde_json::from_slice::<EditStack>(&bytes) {
        Ok(existing) if existing.version <= SCHEMA_VERSION => Ok(()),
        Ok(_) => Err(PicaError::refused(
            sidecar,
            format!("{name} was written by a newer version of Pica"),
        )),
        Err(_) => Err(PicaError::refused(
            sidecar,
            format!("{name} is damaged; move it aside to save new edits"),
        )),
    }
}

fn sync_parent_dir(path: &Path) {
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        // Directory fsync is best-effort: some filesystems reject it.
        if let Ok(dir) = fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// What the writer thread is asked to do, in order.
enum Message {
    Write(WriteJob),
    /// Answer once everything queued before this has been dealt with.
    Wait(Sender<()>),
}

/// A serialized write request for the background persister.
struct WriteJob {
    image: PathBuf,
    stack: EditStack,
    token: u64,
}

/// A sidecar write that did not reach disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteFailure {
    pub image: PathBuf,
    pub message: String,
}

/// Called on the writer thread when a failure is ready to be collected.
pub type FailureWaker = Arc<dyn Fn() + Send + Sync>;

/// Serializes sidecar writes on one background thread, keeping `fsync` off the
/// render thread.
///
/// `EditSession` owns debouncing; this only guarantees ordering and crash
/// safety. It also keeps an in-memory overlay of queued writes so reopening an
/// image before its write reaches disk cannot read a stale sidecar.
pub struct SidecarWriter {
    tx: Option<Sender<Message>>,
    handle: Option<JoinHandle<()>>,
    /// Latest unsaved stack per image (queued, in flight or failed), removed
    /// once durable.
    pending: Arc<Mutex<HashMap<PathBuf, (u64, EditStack)>>>,
    failures: Arc<Mutex<Vec<WriteFailure>>>,
    next_token: AtomicU64,
}

impl SidecarWriter {
    pub fn spawn() -> Self {
        Self::with_waker(Arc::new(|| {}))
    }

    /// Spawns the writer thread; `wake` fires after each failed write.
    pub fn with_waker(wake: FailureWaker) -> Self {
        let (tx, rx) = mpsc::channel::<Message>();
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let failures = Arc::new(Mutex::new(Vec::new()));
        let worker_pending = Arc::clone(&pending);
        let worker_failures = Arc::clone(&failures);
        let handle = thread::Builder::new()
            .name("pica-sidecar-writer".into())
            .spawn(move || {
                while let Ok(message) = rx.recv() {
                    let job = match message {
                        Message::Write(job) => job,
                        Message::Wait(done) => {
                            let _ = done.send(());
                            continue;
                        }
                    };
                    match save_atomic(&job.image, &job.stack) {
                        Ok(()) => {
                            if let Ok(mut pending) = worker_pending.lock() {
                                // Only clear if no newer write has replaced it.
                                if pending
                                    .get(&job.image)
                                    .is_some_and(|(token, _)| *token == job.token)
                                {
                                    pending.remove(&job.image);
                                }
                            }
                        }
                        // The stack stays pending, so the session still shows it.
                        Err(error) => {
                            tracing::warn!(%error, path = %job.image.display(), "sidecar write failed");
                            if let Ok(mut failures) = worker_failures.lock() {
                                failures.push(WriteFailure {
                                    image: job.image,
                                    message: error.to_string(),
                                });
                            }
                            wake();
                        }
                    }
                }
            })
            .expect("failed to spawn sidecar writer");
        Self {
            tx: Some(tx),
            handle: Some(handle),
            pending,
            failures,
            next_token: AtomicU64::new(1),
        }
    }

    /// Failures since the last call, oldest first.
    pub fn take_failures(&self) -> Vec<WriteFailure> {
        self.failures
            .lock()
            .map(|mut failures| std::mem::take(&mut *failures))
            .unwrap_or_default()
    }

    /// Queues an atomic write. Returns immediately; the latest value is also
    /// available through [`Self::pending_for`] until it is durable.
    pub fn write(&self, image: impl Into<PathBuf>, stack: EditStack) {
        let image = image.into();
        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut pending) = self.pending.lock() {
            pending.insert(image.clone(), (token, stack.clone()));
        }

        let sent = if let Some(tx) = &self.tx {
            tx.send(Message::Write(WriteJob {
                image: image.clone(),
                stack,
                token,
            }))
            .is_ok()
        } else {
            false
        };

        if !sent {
            tracing::warn!("sidecar writer thread is gone");
            if let Ok(mut pending) = self.pending.lock() {
                if pending
                    .get(&image)
                    .is_some_and(|(pending_token, _)| *pending_token == token)
                {
                    pending.remove(&image);
                }
            }
        }
    }

    /// Blocks until every write queued so far has succeeded or failed.
    pub fn wait(&self) {
        let (done, finished) = mpsc::channel();
        if let Some(tx) = &self.tx {
            if tx.send(Message::Wait(done)).is_ok() {
                let _ = finished.recv();
            }
        }
    }

    /// Returns the most recent stack queued for `image`, even if its write has
    /// not reached disk yet. This is what makes switch-back immediate and
    /// correct during the debounce/write window.
    pub fn pending_for(&self, image: &Path) -> Option<EditStack> {
        self.pending
            .lock()
            .ok()
            .and_then(|pending| pending.get(image).map(|(_, stack)| stack.clone()))
    }

    /// Stops accepting work and waits for queued writes to finish.
    pub fn shutdown(&mut self) {
        self.tx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        if let Ok(mut pending) = self.pending.lock() {
            pending.clear();
        }
    }
}

impl Drop for SidecarWriter {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidecar_path_is_a_sibling() {
        let path = sidecar_path(Path::new("/photos/DSC_0001.JPG"));
        assert_eq!(path, PathBuf::from("/photos/DSC_0001.JPG.sidecar.json"));
    }

    #[test]
    fn round_trips_through_disk() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("photo.jpg");
        fs::write(&image, b"not really a jpeg").unwrap();

        let mut stack = EditStack {
            rotation_quarters: 3,
            exposure_ev: 1.25,
            contrast: 1.4,
            ..Default::default()
        };
        stack.crop = CropRect {
            x: 0.1,
            y: 0.2,
            width: 0.5,
            height: 0.6,
        };
        stack.touch();
        save_atomic(&image, &stack).unwrap();

        let loaded = load(&image).unwrap().expect("sidecar should exist");
        assert_eq!(loaded.rotation_quarters, 3);
        assert!((loaded.exposure_ev - 1.25).abs() < 1e-6);
        assert_eq!(loaded.crop.width, 0.5);
        assert_eq!(loaded.version, SCHEMA_VERSION);
    }

    #[test]
    fn missing_sidecar_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("photo.jpg");
        fs::write(&image, b"x").unwrap();
        assert!(load(&image).unwrap().is_none());
    }

    #[test]
    fn corrupt_json_is_an_error_not_a_crash() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("photo.jpg");
        fs::write(&image, b"x").unwrap();
        fs::write(sidecar_path(&image), b"{ this is not json").unwrap();
        assert!(load(&image).is_err());
    }

    #[test]
    fn atomic_write_leaves_no_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("photo.jpg");
        fs::write(&image, b"x").unwrap();
        save_atomic(&image, &EditStack::default()).unwrap();

        let leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty(), "unexpected temp files: {leftovers:?}");
    }

    #[test]
    fn zero_and_negative_rotations_normalize() {
        let mut stack = EditStack {
            rotation_quarters: -1,
            ..Default::default()
        };
        stack.normalize();
        assert_eq!(stack.rotation_quarters, 3);
    }

    #[test]
    fn background_writer_persists_after_drop() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("photo.jpg");
        fs::write(&image, b"x").unwrap();
        let mut writer = SidecarWriter::spawn();
        writer.write(
            image.clone(),
            EditStack {
                exposure_ev: -0.75,
                ..Default::default()
            },
        );
        writer.shutdown();
        let loaded = load(&image)
            .unwrap()
            .expect("writer should flush on shutdown");
        assert!((loaded.exposure_ev + 0.75).abs() < 1e-6);
    }
}

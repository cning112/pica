//! Binds a non-destructive edit stack to the image it belongs to.
//!
//! The bug this module exists to prevent: the gallery cursor can move before a
//! debounced save fires. If "current image" is read at save time, the edit is
//! written into the *next* image's sidecar. Here the target path is captured
//! when the image is opened and never inferred from UI state again.
//!
//! It also hides the debounce, the flush-on-switch rule and the async
//! read-after-write window behind one interface, so the app only has to say
//! "open this image" / "the user edited" / "time passed".

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::sidecar::{self, EditStack, FailureWaker, SidecarWriter, WriteFailure};

/// Steps kept per image; far more than anyone takes back.
const MAX_STEPS: usize = 200;

/// What one image's adjustments were before and after each step (ADR-0022).
#[derive(Default)]
struct History {
    undo: Vec<EditStack>,
    redo: Vec<EditStack>,
}

/// One image's editable state plus the machinery that persists it.
pub struct EditSession {
    writer: SidecarWriter,
    image: Option<PathBuf>,
    stack: EditStack,
    dirty: bool,
    last_change: Option<Instant>,
    debounce: Duration,
    /// Kept for as long as the session, so returning to an image can still undo.
    histories: HashMap<PathBuf, History>,
}

impl EditSession {
    /// Spawns the sidecar writer. `debounce` is how long edits settle before an
    /// automatic save; callers may still force a flush at any time.
    pub fn new(debounce: Duration) -> Self {
        Self::with_waker(debounce, std::sync::Arc::new(|| {}))
    }

    /// Like [`Self::new`]; `wake` fires (on the writer thread) when a save has
    /// failed and [`Self::take_failures`] has something to report.
    pub fn with_waker(debounce: Duration, wake: FailureWaker) -> Self {
        Self {
            writer: SidecarWriter::with_waker(wake),
            image: None,
            stack: EditStack::default(),
            dirty: false,
            last_change: None,
            debounce,
            histories: HashMap::new(),
        }
    }

    /// Saves that failed since the last call. Their edits stay readable until
    /// the session shuts down.
    pub fn take_failures(&self) -> Vec<WriteFailure> {
        self.writer.take_failures()
    }

    pub fn image(&self) -> Option<&Path> {
        self.image.as_deref()
    }

    pub fn stack(&self) -> &EditStack {
        &self.stack
    }

    /// Mutable access for UI controls. The caller must call [`Self::mark_edited`]
    /// after making a change, otherwise it will not be persisted.
    pub fn stack_mut(&mut self) -> &mut EditStack {
        &mut self.stack
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn debounce(&self) -> Duration {
        self.debounce
    }

    /// Records an edit and starts the debounce window.
    pub fn mark_edited(&mut self) {
        self.mark_edited_at(Instant::now());
    }

    /// Clock-injectable form of [`Self::mark_edited`], for tests.
    pub fn mark_edited_at(&mut self, now: Instant) {
        self.stack.normalize();
        self.dirty = true;
        self.last_change = Some(now);
    }

    /// Starts an undo step: `before` is the stack as it was before the change
    /// now being made. Call it once per thing the person did, not for every
    /// value a drag passes through.
    pub fn remember(&mut self, before: EditStack) {
        let Some(image) = &self.image else {
            return;
        };
        let history = self.histories.entry(image.clone()).or_default();
        history.redo.clear();
        if history
            .undo
            .last()
            .is_some_and(|last| last.same_adjustments(&before))
        {
            return;
        }
        history.undo.push(before);
        if history.undo.len() > MAX_STEPS {
            history.undo.remove(0);
        }
    }

    /// Takes back the latest step. Returns whether anything changed.
    pub fn undo(&mut self) -> bool {
        self.travel(|history| (&mut history.undo, &mut history.redo))
    }

    /// Repeats the step last taken back. Returns whether anything changed.
    pub fn redo(&mut self) -> bool {
        self.travel(|history| (&mut history.redo, &mut history.undo))
    }

    /// Moves to the nearest stack in one list that differs from the present one,
    /// leaving the present one on the other.
    fn travel(
        &mut self,
        lists: impl Fn(&mut History) -> (&mut Vec<EditStack>, &mut Vec<EditStack>),
    ) -> bool {
        let Some(history) = self
            .image
            .as_ref()
            .and_then(|image| self.histories.get_mut(image))
        else {
            return false;
        };
        let (from, to) = lists(history);
        // A step that ended where it began is passed over.
        while let Some(stack) = from.pop() {
            if !stack.same_adjustments(&self.stack) {
                to.push(std::mem::replace(&mut self.stack, stack));
                self.mark_edited();
                return true;
            }
        }
        false
    }

    /// When the pending edit becomes due, if any.
    pub fn deadline(&self) -> Option<Instant> {
        if self.dirty {
            self.last_change.map(|at| at + self.debounce)
        } else {
            None
        }
    }

    /// Writes the edit stack if it is dirty and either `force` is set or the
    /// debounce has elapsed. Returns whether a write was queued.
    ///
    /// The write always targets [`Self::image`], which is why moving the gallery
    /// cursor first cannot misroute the edit.
    pub fn flush_due(&mut self, now: Instant, force: bool) -> bool {
        if !self.dirty {
            return false;
        }
        if !force {
            if let Some(last_change) = self.last_change {
                if now < last_change + self.debounce {
                    return false;
                }
            }
        }

        let Some(path) = self.image.clone() else {
            self.dirty = false;
            self.last_change = None;
            return false;
        };

        let mut stack = self.stack.clone();
        stack.normalize();
        stack.touch();
        self.writer.write(path, stack);
        self.dirty = false;
        self.last_change = None;
        true
    }

    /// Forces a save now (navigation, focus loss, quit).
    pub fn flush_now(&mut self) -> bool {
        self.flush_due(Instant::now(), true)
    }

    /// Flushes the current image, then loads `image`'s stack.
    ///
    /// The flush happens before the path changes, so this method is safe even
    /// when the caller has already advanced the gallery cursor. A queued write
    /// for the same image is preferred over disk, preventing a stale read when
    /// switching back during the write window.
    ///
    /// Returns a human-readable warning if the sidecar exists but is unreadable;
    /// the session then falls back to defaults (matching previous behaviour).
    pub fn open(&mut self, image: Option<PathBuf>) -> Option<String> {
        self.flush_due(Instant::now(), true);

        self.image = image;
        self.stack = EditStack::default();
        self.dirty = false;
        self.last_change = None;

        let path = self.image.as_ref()?;
        match self.saved_stack(path) {
            Ok(stack) => {
                self.stack = stack;
                None
            }
            Err(error) => Some(format!(
                "Sidecar for {} is unreadable: {error}",
                path.display()
            )),
        }
    }

    /// The edits that apply to `image` right now: the live stack for the open
    /// image, otherwise what is queued for or stored in its sidecar. An
    /// unreadable sidecar counts as unedited here; [`Self::open`] reports it.
    pub fn stack_for(&self, image: &Path) -> EditStack {
        if self.image.as_deref() == Some(image) {
            return self.stack.clone();
        }
        self.saved_stack(image).unwrap_or_default()
    }

    /// A queued write wins over disk, preventing a stale read during the write
    /// window.
    fn saved_stack(&self, image: &Path) -> crate::error::Result<EditStack> {
        if let Some(pending) = self.writer.pending_for(image) {
            return Ok(pending);
        }
        let mut stack = sidecar::load(image)?.unwrap_or_default();
        stack.normalize();
        Ok(stack)
    }

    /// Saves the open image's edits, waits until they are on disk and forgets
    /// the image, after which nothing more is written beside it. For use before
    /// the file is moved away.
    pub fn close(&mut self) {
        self.open(None);
        self.writer.wait();
    }

    /// Flushes and joins the writer thread. Safe to call more than once.
    pub fn shutdown(&mut self) {
        self.flush_now();
        self.writer.shutdown();
    }
}

impl Drop for EditSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sidecar::{save_atomic, sidecar_path};
    use std::fs;

    fn image(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, b"not really a jpeg").unwrap();
        path
    }

    #[test]
    fn a_failed_save_is_reported_and_the_edit_survives_switching_away() {
        use std::sync::mpsc;

        let dir = tempfile::tempdir().unwrap();
        let ok = image(dir.path(), "ok.jpg");
        // Writing next to an image in a folder that does not exist must fail.
        let gone = dir.path().join("removed").join("gone.jpg");

        let (woke, wakes) = mpsc::channel();
        let woke = std::sync::Mutex::new(woke);
        let mut session = EditSession::with_waker(
            Duration::from_millis(300),
            std::sync::Arc::new(move || {
                let _ = woke.lock().unwrap().send(());
            }),
        );
        session.open(Some(gone.clone()));
        session.stack_mut().rotation_quarters = 1;
        session.mark_edited();
        session.open(Some(ok));

        wakes
            .recv_timeout(Duration::from_secs(5))
            .expect("the failure wakes the owner");
        let failures = session.take_failures();
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].image, gone);
        assert!(!failures[0].message.is_empty());
        assert!(session.take_failures().is_empty());

        session.open(Some(gone));
        assert_eq!(session.stack().rotation_quarters, 1);
    }

    #[test]
    fn stack_for_reports_live_queued_and_stored_edits() {
        let dir = tempfile::tempdir().unwrap();
        let a = image(dir.path(), "a.jpg");
        let b = image(dir.path(), "b.jpg");
        let c = image(dir.path(), "c.jpg");
        save_atomic(
            &b,
            &EditStack {
                rotation_quarters: 1,
                ..Default::default()
            },
        )
        .unwrap();

        let mut session = EditSession::new(Duration::from_millis(300));
        session.open(Some(a.clone()));
        session.stack_mut().rotation_quarters = 3;
        session.mark_edited();

        // The open image: unsaved edits count.
        assert_eq!(session.stack_for(&a).rotation_quarters, 3);
        // Another image: its sidecar; none at all means unedited.
        assert_eq!(session.stack_for(&b).rotation_quarters, 1);
        assert!(session.stack_for(&c).is_identity());
        // Straight after switching, the write for `a` may still be queued.
        session.open(Some(c));
        assert_eq!(session.stack_for(&a).rotation_quarters, 3);
    }

    #[test]
    fn edits_are_saved_to_the_image_that_was_edited_not_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        let a = image(dir.path(), "a.jpg");
        let b = image(dir.path(), "b.jpg");

        // B already has its own sidecar; it must survive untouched.
        save_atomic(
            &b,
            &EditStack {
                contrast: 1.8,
                ..Default::default()
            },
        )
        .unwrap();

        let mut session = EditSession::new(Duration::from_millis(300));
        assert!(session.open(Some(a.clone())).is_none());
        session.stack_mut().exposure_ev = 1.0;
        session.mark_edited_at(Instant::now());

        // Simulates the old bug order: the gallery cursor has already advanced
        // to B when the pending save is flushed.
        assert!(session.open(Some(b.clone())).is_none());
        assert_eq!(session.image(), Some(b.as_path()));
        assert!((session.stack().contrast - 1.8).abs() < 1e-6);
        assert!(!session.is_dirty());

        session.shutdown();

        let a_saved = sidecar::load(&a).unwrap().expect("a sidecar");
        assert!((a_saved.exposure_ev - 1.0).abs() < 1e-6);
        let b_saved = sidecar::load(&b).unwrap().expect("b sidecar");
        assert!(b_saved.exposure_ev.abs() < 1e-6);
        assert!((b_saved.contrast - 1.8).abs() < 1e-6);
    }

    #[test]
    fn debounce_holds_until_the_deadline_then_writes() {
        let dir = tempfile::tempdir().unwrap();
        let a = image(dir.path(), "a.jpg");
        let t0 = Instant::now();
        let mut session = EditSession::new(Duration::from_millis(300));
        session.open(Some(a.clone()));

        session.stack_mut().contrast = 1.5;
        session.mark_edited_at(t0);
        assert_eq!(session.deadline(), Some(t0 + Duration::from_millis(300)));
        assert!(!session.flush_due(t0 + Duration::from_millis(299), false));
        assert!(session.is_dirty());
        assert!(session.flush_due(t0 + Duration::from_millis(300), false));
        assert!(!session.is_dirty());
        assert!(!session.flush_due(t0 + Duration::from_millis(400), false));

        session.shutdown();
        let saved = sidecar::load(&a).unwrap().expect("sidecar");
        assert!((saved.contrast - 1.5).abs() < 1e-6);
    }

    #[test]
    fn reopening_before_disk_write_sees_the_pending_edit() {
        let dir = tempfile::tempdir().unwrap();
        let a = image(dir.path(), "a.jpg");
        let mut session = EditSession::new(Duration::from_millis(300));
        session.open(Some(a.clone()));
        session.stack_mut().exposure_ev = -1.25;
        session.mark_edited();
        session.flush_now();

        // No shutdown: the write may still be queued. The session must prefer
        // its pending value over a possibly stale disk read.
        session.open(Some(a.clone()));
        assert!((session.stack().exposure_ev + 1.25).abs() < 1e-6);
    }

    #[test]
    fn switching_to_no_image_still_flushes() {
        let dir = tempfile::tempdir().unwrap();
        let a = image(dir.path(), "a.jpg");
        let mut session = EditSession::new(Duration::from_millis(300));
        session.open(Some(a.clone()));
        session.stack_mut().rotation_quarters = 2;
        session.mark_edited();
        assert!(session.open(None).is_none());
        assert_eq!(session.image(), None);
        session.shutdown();
        let saved = sidecar::load(&a).unwrap().expect("sidecar");
        assert_eq!(saved.rotation_quarters, 2);
    }

    #[test]
    fn corrupt_sidecar_warns_and_falls_back_to_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let a = image(dir.path(), "a.jpg");
        fs::write(sidecar_path(&a), b"{ not json").unwrap();

        let mut session = EditSession::new(Duration::from_millis(300));
        let warning = session.open(Some(a)).expect("warning expected");
        assert!(warning.contains("unreadable"));
        assert!(session.stack().is_identity());
        assert!(!session.is_dirty());
    }

    #[test]
    fn closing_leaves_the_edit_on_disk_and_nothing_pending() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("a.jpg");
        let mut session = EditSession::new(Duration::from_secs(60));
        session.open(Some(image.clone()));
        session.stack_mut().exposure_ev = 1.0;
        session.mark_edited();

        session.close();

        assert_eq!(session.image(), None);
        assert!(sidecar_path(&image).exists(), "written before returning");
    }

    /// A change the way the app makes one.
    fn expose(session: &mut EditSession, value: f32) {
        let before = session.stack().clone();
        session.stack_mut().exposure_ev = value;
        session.remember(before);
        session.mark_edited();
    }

    #[test]
    fn undo_and_redo_walk_the_steps_and_are_saved() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("a.jpg");
        let mut session = EditSession::new(Duration::from_secs(60));
        session.open(Some(image.clone()));
        expose(&mut session, 1.0);
        expose(&mut session, 2.0);

        assert!(session.undo());
        assert_eq!(session.stack().exposure_ev, 1.0);
        assert!(session.undo());
        assert_eq!(session.stack().exposure_ev, 0.0);
        assert!(!session.undo());
        assert!(session.redo());
        assert_eq!(session.stack().exposure_ev, 1.0);
        session.close();
        assert_eq!(sidecar::load(&image).unwrap().unwrap().exposure_ev, 1.0);
    }

    #[test]
    fn a_new_step_forgets_what_was_undone() {
        let mut session = EditSession::new(Duration::from_secs(60));
        let dir = tempfile::tempdir().unwrap();
        session.open(Some(dir.path().join("a.jpg")));
        expose(&mut session, 1.0);
        session.undo();
        expose(&mut session, 3.0);
        assert!(!session.redo());
        assert!(session.undo());
        assert_eq!(session.stack().exposure_ev, 0.0);
    }

    #[test]
    fn each_image_keeps_its_own_history() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = EditSession::new(Duration::from_secs(60));
        session.open(Some(dir.path().join("a.jpg")));
        expose(&mut session, 1.0);
        session.open(Some(dir.path().join("b.jpg")));
        assert!(!session.undo(), "nothing was done to this one");
        session.open(Some(dir.path().join("a.jpg")));
        assert!(session.undo());
        assert_eq!(session.stack().exposure_ev, 0.0);
    }

    #[test]
    fn a_step_that_changed_nothing_is_passed_over() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = EditSession::new(Duration::from_secs(60));
        session.open(Some(dir.path().join("a.jpg")));
        expose(&mut session, 1.0);
        // A drag that went nowhere.
        let before = session.stack().clone();
        session.remember(before);
        assert!(session.undo());
        assert_eq!(session.stack().exposure_ev, 0.0);
    }
}

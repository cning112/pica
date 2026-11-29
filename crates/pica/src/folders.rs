//! Which folder is on screen and which is on its way (ADR-0020).
//!
//! A folder that cannot be opened must leave the one on screen as it was, still
//! watched; and an answer about a folder since replaced must be ignored.

use crate::gallery::Request;

/// A scan to run on another thread; its answer comes back under `id`.
#[derive(Debug, Clone)]
pub struct ScanJob {
    pub id: u64,
    pub request: Request,
}

struct Folder<W> {
    id: u64,
    request: Request,
    /// Keeps the folder watched for as long as it is held.
    _watch: W,
    scanning: bool,
    /// It changed while it was being scanned.
    scan_again: bool,
    /// Its photos have yet to be counted on screen.
    announce: bool,
}

/// What a scan's answer is about.
#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    /// The folder on its way: show it with [`Folders::arrived`], or give it up
    /// with [`Folders::abandon`].
    Opening,
    /// The folder on screen; `announce` the first time.
    Shown { announce: bool },
    /// A folder no longer wanted.
    Stale,
}

pub struct Folders<W> {
    shown: Option<Folder<W>>,
    opening: Option<Folder<W>>,
    last_id: u64,
}

impl<W> Default for Folders<W> {
    fn default() -> Self {
        Self {
            shown: None,
            opening: None,
            last_id: 0,
        }
    }
}

impl<W> Folders<W> {
    /// The identifier the next folder will have, for its watcher to quote.
    pub fn next_id(&self) -> u64 {
        self.last_id + 1
    }

    /// A folder to show once its scan is in. What is on screen stays till then.
    pub fn open(&mut self, request: Request, watch: W) -> ScanJob {
        let (folder, job) = self.new_folder(request, watch, false);
        self.opening = Some(folder);
        job
    }

    /// A folder on screen at once, as the one file asked for, ahead of its
    /// scan.
    pub fn show(&mut self, request: Request, watch: W) -> ScanJob {
        let (folder, job) = self.new_folder(request, watch, true);
        self.shown = Some(folder);
        self.opening = None;
        job
    }

    fn new_folder(&mut self, request: Request, watch: W, announce: bool) -> (Folder<W>, ScanJob) {
        self.last_id += 1;
        let job = ScanJob {
            id: self.last_id,
            request: request.clone(),
        };
        let folder = Folder {
            id: self.last_id,
            request,
            _watch: watch,
            scanning: true,
            scan_again: false,
            announce,
        };
        (folder, job)
    }

    /// Something other than a folder is on screen.
    pub fn close(&mut self) {
        self.shown = None;
        self.opening = None;
    }

    /// The folder on screen.
    pub fn shown(&self) -> Option<&Request> {
        self.shown.as_ref().map(|folder| &folder.request)
    }

    /// The folder on its way.
    pub fn opening(&self) -> Option<&Request> {
        self.opening.as_ref().map(|folder| &folder.request)
    }

    pub fn scanning(&self) -> bool {
        self.opening.is_some() || self.shown.as_ref().is_some_and(|folder| folder.scanning)
    }

    /// A scan has answered.
    pub fn scanned(&mut self, id: u64) -> Answer {
        if self.opening.as_ref().is_some_and(|folder| folder.id == id) {
            return Answer::Opening;
        }
        match self.shown.as_mut().filter(|folder| folder.id == id) {
            Some(folder) => {
                folder.scanning = false;
                Answer::Shown {
                    announce: std::mem::take(&mut folder.announce),
                }
            }
            None => Answer::Stale,
        }
    }

    /// The folder on its way is now on screen.
    pub fn arrived(&mut self) {
        if let Some(mut folder) = self.opening.take() {
            folder.scanning = false;
            self.shown = Some(folder);
        }
    }

    /// The folder on its way is not coming.
    pub fn abandon(&mut self) {
        self.opening = None;
    }

    /// A watcher reports a change. Returns whether it concerns the folder on
    /// screen, which should be rescanned once things settle.
    pub fn changed(&mut self, id: u64) -> bool {
        if let Some(folder) = self.opening.as_mut().filter(|folder| folder.id == id) {
            folder.scan_again = true;
        }
        self.shown.as_ref().is_some_and(|folder| folder.id == id)
    }

    /// The scan that would bring the folder on screen up to date. `None` if one
    /// is running, which will be followed by another.
    pub fn rescan(&mut self) -> Option<ScanJob> {
        let folder = self.shown.as_mut()?;
        if folder.scanning {
            folder.scan_again = true;
            return None;
        }
        folder.scanning = true;
        folder.scan_again = false;
        Some(ScanJob {
            id: folder.id,
            request: folder.request.clone(),
        })
    }

    /// After an answer has been dealt with: another scan, if one is owed.
    pub fn owed_scan(&mut self) -> Option<ScanJob> {
        if self.shown.as_ref().is_some_and(|folder| folder.scan_again) {
            self.rescan()
        } else {
            None
        }
    }

    /// A scan could not be started.
    pub fn not_scanning(&mut self, id: u64) {
        if self.opening.as_ref().is_some_and(|folder| folder.id == id) {
            self.opening = None;
        }
        if let Some(folder) = self.shown.as_mut().filter(|folder| folder.id == id) {
            folder.scanning = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::Limits;
    use std::rc::Rc;

    fn request(name: &str) -> Request {
        Request {
            root: name.into(),
            selected: None,
            limits: Limits::TREE,
        }
    }

    /// Folders with `a` on screen, and a handle that counts its watcher.
    fn showing_a() -> (Folders<Rc<()>>, ScanJob, Rc<()>) {
        let mut folders = Folders::default();
        let watch = Rc::new(());
        let job = folders.open(request("a"), watch.clone());
        assert_eq!(folders.scanned(job.id), Answer::Opening);
        folders.arrived();
        (folders, job, watch)
    }

    #[test]
    fn a_folder_that_fails_to_open_leaves_the_shown_one_watched() {
        let (mut folders, a, watch) = showing_a();
        let b = folders.open(request("b"), Rc::new(()));
        assert!(folders.changed(a.id), "changes still count meanwhile");

        assert_eq!(folders.scanned(b.id), Answer::Opening);
        folders.abandon();

        assert_eq!(folders.shown().unwrap().root.to_str(), Some("a"));
        assert_eq!(Rc::strong_count(&watch), 2, "its watcher is still held");
        assert_eq!(folders.rescan().unwrap().id, a.id);
    }

    #[test]
    fn answers_about_replaced_folders_are_ignored() {
        let (mut folders, a, watch) = showing_a();
        let b = folders.open(request("b"), Rc::new(()));
        let c = folders.open(request("c"), Rc::new(()));

        assert_eq!(folders.scanned(b.id), Answer::Stale);
        assert_eq!(folders.scanned(c.id), Answer::Opening);
        folders.arrived();

        assert_eq!(folders.scanned(a.id), Answer::Stale);
        assert!(!folders.changed(a.id));
        assert_eq!(Rc::strong_count(&watch), 1, "no longer watched");
    }

    #[test]
    fn changes_during_a_scan_lead_to_another() {
        let (mut folders, a, _watch) = showing_a();
        assert!(folders.rescan().is_some());
        assert!(folders.rescan().is_none());
        assert!(folders.scanning());

        assert_eq!(folders.scanned(a.id), Answer::Shown { announce: false });
        assert!(folders.owed_scan().is_some());
        folders.scanned(a.id);
        assert!(folders.owed_scan().is_none());
        assert!(!folders.scanning());
    }

    #[test]
    fn a_change_while_opening_is_not_lost() {
        let mut folders = Folders::default();
        let job = folders.open(request("a"), ());
        assert!(!folders.changed(job.id), "nothing on screen to rescan yet");
        folders.scanned(job.id);
        folders.arrived();
        assert!(folders.owed_scan().is_some());
    }

    #[test]
    fn a_file_shown_at_once_is_announced_after_its_first_scan() {
        let mut folders = Folders::default();
        let job = folders.show(request("a"), ());
        assert_eq!(folders.scanned(job.id), Answer::Shown { announce: true });
        folders.rescan();
        assert_eq!(folders.scanned(job.id), Answer::Shown { announce: false });
    }
}

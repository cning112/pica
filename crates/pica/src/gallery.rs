//! The open photos and the cursor among them.
//!
//! Folders are read directly: no import step, no database. The gallery is a
//! list of photos plus a cursor. Each photo keeps an identifier for as long as
//! it is open, which is what caches and decode requests are filed under.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use pica_core::protect::is_photo_library;
use pica_core::{DecoderRegistry, LibraryItem, Photo};

use crate::prefetch::{self, Heading};
use crate::scan::{self, Limits, Scan, Skipped, Stamp};

/// What was asked to be opened, checked but not yet read.
#[derive(Debug, Clone)]
pub struct Request {
    /// The folder to read.
    pub root: PathBuf,
    /// The photo asked for, if a file was.
    pub selected: Option<PathBuf>,
    pub limits: Limits,
}

impl Request {
    /// A directory means every photo under it; a file means the photos beside
    /// it, starting there.
    pub fn new(path: &Path) -> Result<Self> {
        // Make relative paths absolute without resolving symlinks: a bare
        // `a.jpg` has an empty parent, and a symlink should be browsed in the
        // directory containing the link rather than its target.
        let path = std::path::absolute(path)
            .with_context(|| format!("could not resolve {}", path.display()))?;
        if path.is_dir() {
            if is_photo_library(&path) {
                bail!(
                    "Pica can’t open this photo library. Export the pictures you \
                     want to a folder and open that."
                );
            }
            Ok(Self {
                root: path,
                selected: None,
                limits: Limits::TREE,
            })
        } else if path.is_file() {
            let root = path
                .parent()
                .map(Path::to_path_buf)
                .context("path has no parent directory")?;
            Ok(Self {
                root,
                selected: Some(path),
                limits: Limits::FOLDER,
            })
        } else {
            bail!("{} does not exist", path.display());
        }
    }

    /// Reads the folder. This can take a while.
    pub fn scan(&self, registry: &DecoderRegistry) -> Result<Scan> {
        scan::scan(&self.root, registry, self.limits)
            .with_context(|| format!("could not read {}", self.root.display()))
    }

    pub fn name(&self) -> String {
        name_of(&self.root)
    }
}

#[derive(Debug)]
struct Entry {
    id: u64,
    photo: Photo,
    /// `None` until a scan has looked at the file, and for library pictures.
    stamp: Option<Stamp>,
}

#[derive(Debug, Default)]
pub struct Gallery {
    entries: Vec<Entry>,
    /// Where each identifier is in `entries`.
    positions: HashMap<u64, usize>,
    /// The folder the photos were found under; `None` for a photo library.
    root: Option<PathBuf>,
    index: usize,
    /// Direction of the last move, which steers prefetching.
    heading: Heading,
    next_id: u64,
}

impl Gallery {
    pub fn empty() -> Self {
        Self::default()
    }

    /// Shows the photos a scan found, and reports what could not be shown. The
    /// gallery is unchanged on failure.
    pub fn open(&mut self, request: &Request, found: Scan) -> Result<Skipped> {
        if found.photos.is_empty() {
            let mut message = format!("No photos to show in {}.", request.name());
            if let Some(summary) = found.skipped.summary() {
                message = format!("{message} {summary}");
            }
            bail!(message);
        }
        let index = request
            .selected
            .as_ref()
            .and_then(|selected| {
                found
                    .photos
                    .iter()
                    .position(|found| &found.path == selected)
            })
            .unwrap_or(0);
        let photos = found
            .photos
            .into_iter()
            .map(|found| (Photo::File(found.path), Some(found.stamp)));
        self.replace(photos, index);
        self.root = Some(request.root.clone());
        self.heading = Heading::Forward;
        Ok(found.skipped)
    }

    /// Shows the one file asked for, ahead of the scan that finds the rest.
    pub fn open_file(&mut self, root: &Path, file: PathBuf) {
        self.replace(std::iter::once((Photo::File(file), None)), 0);
        self.root = Some(root.to_path_buf());
        self.heading = Heading::Forward;
    }

    /// Brings the list up to date with a new scan of the same folder. A photo
    /// that is still there keeps its identifier, unless its file was rewritten.
    /// The current photo stays current; if it has gone, the next one that is
    /// still there takes its place. Returns whether anything changed.
    pub fn refresh(&mut self, found: Scan) -> bool {
        let old: HashMap<&Path, (u64, Option<Stamp>)> = self
            .entries
            .iter()
            .filter_map(|entry| Some((entry.photo.file()?, (entry.id, entry.stamp))))
            .collect();
        let mut changed = found.photos.len() != self.entries.len();
        let mut next_id = self.next_id;
        let entries: Vec<Entry> = found
            .photos
            .into_iter()
            .map(|found| {
                let kept = old
                    .get(found.path.as_path())
                    .filter(|(_, stamp)| stamp.is_none_or(|stamp| stamp == found.stamp))
                    .map(|(id, _)| *id);
                let id = kept.unwrap_or_else(|| {
                    changed = true;
                    next_id += 1;
                    next_id
                });
                Entry {
                    id,
                    photo: Photo::File(found.path),
                    stamp: Some(found.stamp),
                }
            })
            .collect();
        let places: HashMap<&Path, usize> = entries
            .iter()
            .enumerate()
            .filter_map(|(place, entry)| Some((entry.photo.file()?, place)))
            .collect();
        // The current photo, else the nearest after it, else the nearest before.
        let index = self
            .entries
            .iter()
            .skip(self.index)
            .chain(self.entries.iter().take(self.index).rev())
            .find_map(|entry| places.get(entry.photo.file()?).copied())
            .unwrap_or(0);
        changed |= entries
            .iter()
            .map(|entry| entry.id)
            .ne(self.entries.iter().map(|entry| entry.id));

        self.next_id = next_id;
        self.entries = entries;
        self.index = index;
        self.index_positions();
        changed
    }

    /// Shows a photo library, given oldest first, starting at the newest.
    pub fn show_library(&mut self, items: Vec<LibraryItem>) {
        let newest = items.len().saturating_sub(1);
        let photos = items.into_iter().map(|item| (Photo::Library(item), None));
        self.replace(photos, newest);
        self.root = None;
        // From the newest, the way to go is back.
        self.heading = Heading::Backward;
    }

    /// Swaps in a new list; every photo gets a fresh identifier.
    fn replace(&mut self, photos: impl Iterator<Item = (Photo, Option<Stamp>)>, index: usize) {
        self.entries = photos
            .map(|(photo, stamp)| {
                self.next_id += 1;
                Entry {
                    id: self.next_id,
                    photo,
                    stamp,
                }
            })
            .collect();
        self.index = index;
        self.index_positions();
    }

    fn index_positions(&mut self) {
        self.positions = self
            .entries
            .iter()
            .enumerate()
            .map(|(position, entry)| (entry.id, position))
            .collect();
    }

    /// The current photo's path below the opened folder, or its library name.
    pub fn current_name(&self) -> Option<String> {
        let photo = self.current()?;
        Some(match (photo.file(), &self.root) {
            (Some(path), Some(root)) => path
                .strip_prefix(root)
                .unwrap_or(path)
                .to_string_lossy()
                .into_owned(),
            _ => photo.name(),
        })
    }

    /// Takes a photo off the list. If it was current, the one after it takes
    /// its place, or the one before at the end.
    pub fn remove(&mut self, id: u64) {
        let Some(&position) = self.positions.get(&id) else {
            return;
        };
        self.entries.remove(position);
        if position < self.index || self.index == self.entries.len() {
            self.index = self.index.saturating_sub(1);
        }
        self.index_positions();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn index(&self) -> usize {
        self.index
    }

    pub fn current_id(&self) -> Option<u64> {
        self.entries.get(self.index).map(|entry| entry.id)
    }

    pub fn current(&self) -> Option<&Photo> {
        self.entries.get(self.index).map(|entry| &entry.photo)
    }

    pub fn photo(&self, id: u64) -> Option<&Photo> {
        let position = *self.positions.get(&id)?;
        self.entries.get(position).map(|entry| &entry.photo)
    }

    pub fn photos(&self) -> impl Iterator<Item = &Photo> {
        self.entries.iter().map(|entry| &entry.photo)
    }

    pub fn set_index(&mut self, index: usize) -> bool {
        if self.is_empty() {
            return false;
        }
        let index = index.min(self.len() - 1);
        if index == self.index {
            return false;
        }
        self.move_to(index);
        true
    }

    pub fn next(&mut self) -> bool {
        if self.is_empty() || self.index + 1 >= self.len() {
            return false;
        }
        self.move_to(self.index + 1);
        true
    }

    pub fn prev(&mut self) -> bool {
        if self.index == 0 {
            return false;
        }
        self.move_to(self.index - 1);
        true
    }

    pub fn first(&mut self) -> bool {
        self.set_index(0)
    }

    pub fn last(&mut self) -> bool {
        if self.is_empty() {
            return false;
        }
        self.set_index(self.len() - 1)
    }

    /// The identifiers of the photos worth preparing from here, most urgent
    /// first.
    pub fn prefetch_window(&self) -> Vec<u64> {
        prefetch::window(self.index as u64, self.len() as u64, self.heading)
            .into_iter()
            .filter_map(|position| self.entries.get(position as usize))
            .map(|entry| entry.id)
            .collect()
    }

    fn move_to(&mut self, index: usize) {
        self.heading = if index > self.index {
            Heading::Forward
        } else {
            Heading::Backward
        };
        self.index = index;
    }
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// Case-insensitive natural ordering: `IMG_2` sorts before `IMG_10`.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut a_chars = a.chars().flat_map(char::to_lowercase).peekable();
    let mut b_chars = b.chars().flat_map(char::to_lowercase).peekable();

    loop {
        match (a_chars.peek(), b_chars.peek()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ac), Some(bc)) => {
                if ac.is_ascii_digit() && bc.is_ascii_digit() {
                    let a_num = take_number(&mut a_chars);
                    let b_num = take_number(&mut b_chars);
                    let ord = a_num.cmp(&b_num);
                    if ord != Ordering::Equal {
                        return ord;
                    }
                } else {
                    let ac = *ac;
                    let bc = *bc;
                    if ac != bc {
                        return ac.cmp(&bc);
                    }
                    a_chars.next();
                    b_chars.next();
                }
            }
        }
    }
}

fn take_number(chars: &mut std::iter::Peekable<impl Iterator<Item = char>>) -> u128 {
    let mut value: u128 = 0;
    while let Some(c) = chars.peek() {
        if !c.is_ascii_digit() {
            break;
        }
        value = value
            .saturating_mul(10)
            .saturating_add(c.to_digit(10).unwrap_or(0) as u128);
        chars.next();
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn natural_sort_orders_numbers_numerically() {
        let mut names = vec!["IMG_10.jpg", "img_2.jpg", "IMG_1.jpg", "IMG_20.jpg"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            names,
            vec!["IMG_1.jpg", "img_2.jpg", "IMG_10.jpg", "IMG_20.jpg"]
        );
    }

    #[test]
    fn natural_sort_handles_prefixes() {
        assert_eq!(natural_cmp("a", "aa"), Ordering::Less);
        assert_eq!(natural_cmp("a2", "a10"), Ordering::Less);
        assert_eq!(natural_cmp("2", "10"), Ordering::Less);
        assert_eq!(natural_cmp("A", "a"), Ordering::Equal);
    }

    impl Gallery {
        /// Opens a path the way the app does, on this thread.
        fn load_from(&mut self, path: &Path, registry: &DecoderRegistry) -> Result<Skipped> {
            let request = Request::new(path)?;
            let found = request.scan(registry)?;
            self.open(&request, found)
        }

        fn rescan(&mut self, registry: &DecoderRegistry) -> bool {
            let request = Request::new(&self.root.clone().unwrap()).unwrap();
            self.refresh(request.scan(registry).unwrap())
        }

        fn names(&self) -> Vec<String> {
            self.photos().map(Photo::name).collect()
        }
    }

    fn folder(names: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for name in names {
            fs::write(dir.path().join(name), b"x").unwrap();
        }
        dir
    }

    #[test]
    fn a_rescan_picks_up_changes_and_keeps_the_place() {
        let dir = folder(&["a.jpg", "b.jpg", "c.jpg"]);
        let registry = DecoderRegistry::new_default();
        let mut gallery = Gallery::empty();
        gallery.load_from(dir.path(), &registry).unwrap();
        gallery.next();
        let current = gallery.current_id();
        assert!(!gallery.rescan(&registry), "nothing changed");

        fs::write(dir.path().join("0.jpg"), b"x").unwrap();
        assert!(gallery.rescan(&registry));

        assert_eq!(gallery.names(), ["0.jpg", "a.jpg", "b.jpg", "c.jpg"]);
        assert_eq!(gallery.current_id(), current);
        assert_eq!(gallery.index(), 2);
    }

    #[test]
    fn removing_the_current_photo_moves_to_its_neighbour() {
        let dir = folder(&["a.jpg", "b.jpg", "c.jpg"]);
        let registry = DecoderRegistry::new_default();
        let mut gallery = Gallery::empty();
        gallery.load_from(dir.path(), &registry).unwrap();
        gallery.next();

        fs::remove_file(dir.path().join("b.jpg")).unwrap();
        gallery.rescan(&registry);
        assert_eq!(gallery.current().unwrap().name(), "c.jpg");

        fs::remove_file(dir.path().join("c.jpg")).unwrap();
        gallery.rescan(&registry);
        assert_eq!(gallery.current().unwrap().name(), "a.jpg");

        fs::remove_file(dir.path().join("a.jpg")).unwrap();
        gallery.rescan(&registry);
        assert!(gallery.is_empty());
        assert_eq!(gallery.current_id(), None);

        fs::write(dir.path().join("d.jpg"), b"x").unwrap();
        assert!(gallery.rescan(&registry));
        assert_eq!(gallery.current().unwrap().name(), "d.jpg");
    }

    #[test]
    fn removing_a_photo_keeps_the_place() {
        let dir = folder(&["a.jpg", "b.jpg", "c.jpg", "d.jpg"]);
        let registry = DecoderRegistry::new_default();
        let mut gallery = Gallery::empty();
        gallery.load_from(dir.path(), &registry).unwrap();
        gallery.set_index(2);
        let first = gallery.entries[0].id;

        gallery.remove(first);
        assert_eq!(gallery.current().unwrap().name(), "c.jpg");
        gallery.remove(gallery.current_id().unwrap());
        assert_eq!(gallery.current().unwrap().name(), "d.jpg");
        gallery.remove(gallery.current_id().unwrap());
        assert_eq!(gallery.current().unwrap().name(), "b.jpg");
        gallery.remove(gallery.current_id().unwrap());
        assert!(gallery.is_empty() && gallery.current_id().is_none());
    }

    #[test]
    fn a_rewritten_file_gets_a_new_identifier() {
        let dir = folder(&["a.jpg", "b.jpg"]);
        let registry = DecoderRegistry::new_default();
        let mut gallery = Gallery::empty();
        gallery.load_from(dir.path(), &registry).unwrap();
        let before = gallery.current_id().unwrap();

        fs::write(dir.path().join("a.jpg"), b"longer than before").unwrap();

        assert!(gallery.rescan(&registry));
        assert_ne!(gallery.current_id(), Some(before));
        assert!(gallery.photo(before).is_none());
    }

    #[test]
    fn a_file_shown_ahead_of_its_folder_keeps_its_identifier() {
        let dir = folder(&["a.jpg", "b.jpg"]);
        let registry = DecoderRegistry::new_default();
        let mut gallery = Gallery::empty();
        let request = Request::new(&dir.path().join("b.jpg")).unwrap();
        gallery.open_file(&request.root, request.selected.clone().unwrap());
        let shown = gallery.current_id();

        assert!(gallery.refresh(request.scan(&registry).unwrap()));

        assert_eq!(gallery.len(), 2);
        assert_eq!(gallery.current_id(), shown);
        assert_eq!(gallery.index(), 1);
    }

    /// The prefetch window as positions in the list.
    fn window(gallery: &Gallery) -> Vec<usize> {
        gallery
            .prefetch_window()
            .iter()
            .map(|id| gallery.positions[id])
            .collect()
    }

    #[test]
    fn a_library_opens_on_its_newest_picture() {
        let items = (1..=6)
            .map(|n| LibraryItem {
                id: format!("id-{n}"),
                name: format!("picture {n}"),
            })
            .collect();
        let mut gallery = Gallery::empty();
        gallery.show_library(items);
        assert_eq!(gallery.current_name().unwrap(), "picture 6");
        assert_eq!(window(&gallery), [5, 4, 3, 2]);
    }

    #[test]
    fn identifiers_are_not_reused_by_the_next_folder() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.jpg"), b"x").unwrap();
        let registry = DecoderRegistry::new_default();
        let mut gallery = Gallery::empty();
        gallery.load_from(dir.path(), &registry).unwrap();
        let first = gallery.current_id().unwrap();
        gallery.load_from(dir.path(), &registry).unwrap();
        assert_ne!(gallery.current_id(), Some(first));
        assert!(gallery.photo(first).is_none());
    }

    #[test]
    fn prefetch_window_follows_the_direction_of_travel() {
        let mut gallery = Gallery::empty();
        let dir = tempfile::tempdir().unwrap();
        for i in 1..=9 {
            fs::write(dir.path().join(format!("{i}.jpg")), b"x").unwrap();
        }
        let registry = DecoderRegistry::new_default();
        gallery.load_from(dir.path(), &registry).unwrap();
        assert_eq!(window(&gallery), [0, 1, 2, 3]);

        gallery.last();
        gallery.prev();
        assert_eq!(window(&gallery), [7, 6, 5, 4, 8]);
        gallery.next();
        assert_eq!(window(&gallery), [8, 7]);
        gallery.set_index(4);
        assert_eq!(window(&gallery), [4, 3, 2, 1, 5]);

        // A freshly opened folder looks forward again.
        gallery
            .load_from(&dir.path().join("5.jpg"), &registry)
            .unwrap();
        assert_eq!(window(&gallery), [4, 5, 6, 7, 3]);
    }

    #[test]
    fn bare_filename_opens_the_current_directory() {
        let registry = DecoderRegistry::new_default();
        // Create a uniquely named JPEG in the current directory so the path
        // genuinely has no parent component.
        let file = tempfile::Builder::new()
            .prefix("pica-bare-")
            .suffix(".jpg")
            .tempfile_in(".")
            .unwrap();
        let name = file
            .path()
            .file_name()
            .expect("temp file has a name")
            .to_os_string();

        let mut gallery = Gallery::empty();
        gallery
            .load_from(Path::new(&name), &registry)
            .expect("bare filenames must resolve against the current directory");
        assert_eq!(
            gallery.current().unwrap().file().unwrap().file_name(),
            Some(name.as_os_str())
        );
    }

    #[cfg(unix)]
    #[test]
    fn selecting_a_symlinked_file_keeps_its_own_directory() {
        let real = tempfile::tempdir().unwrap();
        let links = tempfile::tempdir().unwrap();
        std::fs::write(real.path().join("a.jpg"), b"x").unwrap();
        let link = links.path().join("link.jpg");
        std::os::unix::fs::symlink(real.path().join("a.jpg"), &link).unwrap();

        let registry = DecoderRegistry::new_default();
        let mut gallery = Gallery::empty();
        gallery.load_from(&link, &registry).unwrap();
        assert_eq!(gallery.len(), 1);
        assert_eq!(gallery.current().unwrap().file(), Some(link.as_path()));
    }

    #[test]
    fn a_folder_includes_subfolders_and_a_file_does_not() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("trip")).unwrap();
        for name in ["a.jpg", "trip/b.jpg"] {
            fs::write(dir.path().join(name), b"x").unwrap();
        }
        let registry = DecoderRegistry::new_default();
        let mut gallery = Gallery::empty();

        gallery.load_from(dir.path(), &registry).unwrap();
        assert_eq!(gallery.len(), 2);
        gallery.next();
        assert_eq!(
            gallery.current_name().unwrap().replace('\\', "/"),
            "trip/b.jpg"
        );

        gallery
            .load_from(&dir.path().join("a.jpg"), &registry)
            .unwrap();
        assert_eq!(gallery.len(), 1);
    }

    #[test]
    fn an_empty_result_says_why_and_keeps_the_old_photos() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.jpg"), b"x").unwrap();
        let phone = tempfile::tempdir().unwrap();
        fs::write(phone.path().join("IMG_1.heic"), b"x").unwrap();
        let registry = DecoderRegistry::new_default();
        let mut gallery = Gallery::empty();
        gallery.load_from(dir.path(), &registry).unwrap();

        let error = gallery.load_from(phone.path(), &registry).unwrap_err();

        assert!(
            error.to_string().ends_with("Skipped 1 HEIC file."),
            "{error}"
        );
        assert_eq!(gallery.len(), 1);
    }

    #[test]
    fn load_file_selects_it_inside_its_directory() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a.jpg", "b.jpg", "c.jpg"] {
            fs::write(dir.path().join(name), b"x").unwrap();
        }
        let registry = DecoderRegistry::new_default();
        let mut gallery = Gallery::empty();
        gallery
            .load_from(&dir.path().join("b.jpg"), &registry)
            .unwrap();
        assert_eq!(gallery.len(), 3);
        assert_eq!(gallery.current().unwrap().name(), "b.jpg");
    }
}

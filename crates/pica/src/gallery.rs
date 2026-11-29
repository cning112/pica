//! The open photos and the cursor among them.
//!
//! Phase 1 works directly on directories: no import step, no database. The
//! gallery is just a sorted list of supported paths plus a cursor.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use pica_core::protect::is_photo_library;
use pica_core::DecoderRegistry;

use crate::prefetch::{self, Heading};
use crate::scan::{self, Limits, Skipped};

#[derive(Debug, Default)]
pub struct Gallery {
    paths: Vec<PathBuf>,
    /// The folder the photos were found under.
    root: PathBuf,
    index: usize,
    /// Direction of the last move, which steers prefetching.
    heading: Heading,
}

impl Gallery {
    pub fn empty() -> Self {
        Self::default()
    }

    /// Loads every photo under a directory, or those beside a file with that
    /// file selected, and reports what could not be shown. The gallery is
    /// unchanged on failure.
    pub fn load_from(&mut self, path: &Path, registry: &DecoderRegistry) -> Result<Skipped> {
        // Make relative paths absolute without resolving symlinks: a bare
        // `a.jpg` has an empty parent, and a symlink should be browsed in the
        // directory containing the link rather than its target.
        let path = std::path::absolute(path)
            .with_context(|| format!("could not resolve {}", path.display()))?;
        let (dir, selected, limits) = if path.is_dir() {
            if is_photo_library(&path) {
                bail!(
                    "Pica can’t open photo libraries yet. Export the pictures you \
                     want to a folder and open that."
                );
            }
            (path, None, Limits::TREE)
        } else if path.is_file() {
            let parent = path
                .parent()
                .map(Path::to_path_buf)
                .context("path has no parent directory")?;
            (parent, Some(path), Limits::FOLDER)
        } else {
            bail!("{} does not exist", path.display());
        };

        let found = scan::scan(&dir, registry, limits)
            .with_context(|| format!("could not read {}", dir.display()))?;
        if found.photos.is_empty() {
            let mut message = format!("No photos to show in {}.", name_of(&dir));
            if let Some(summary) = found.skipped.summary() {
                message = format!("{message} {summary}");
            }
            bail!(message);
        }

        let index = selected
            .as_ref()
            .and_then(|selected| found.photos.iter().position(|photo| photo == selected))
            .unwrap_or(0);

        self.paths = found.photos;
        self.root = dir;
        self.index = index;
        self.heading = Heading::Forward;
        Ok(found.skipped)
    }

    /// The current photo's path below the opened folder.
    pub fn current_name(&self) -> Option<String> {
        let path = self.current()?;
        Some(
            path.strip_prefix(&self.root)
                .unwrap_or(path)
                .to_string_lossy()
                .into_owned(),
        )
    }

    pub fn len(&self) -> usize {
        self.paths.len()
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    pub fn index(&self) -> usize {
        self.index
    }

    pub fn current_id(&self) -> Option<u64> {
        if self.is_empty() {
            None
        } else {
            Some(self.index as u64)
        }
    }

    pub fn current(&self) -> Option<&Path> {
        self.paths.get(self.index).map(PathBuf::as_path)
    }

    pub fn path_at(&self, id: u64) -> Option<&Path> {
        self.paths.get(id as usize).map(PathBuf::as_path)
    }

    pub fn set_index(&mut self, index: usize) -> bool {
        if self.is_empty() {
            return false;
        }
        let index = index.min(self.paths.len() - 1);
        if index == self.index {
            return false;
        }
        self.move_to(index);
        true
    }

    pub fn next(&mut self) -> bool {
        if self.is_empty() || self.index + 1 >= self.paths.len() {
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
        self.set_index(self.paths.len() - 1)
    }

    /// The images worth preparing from here, most urgent first.
    pub fn prefetch_window(&self) -> Vec<u64> {
        prefetch::window(self.index as u64, self.len() as u64, self.heading)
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

    #[test]
    fn prefetch_window_follows_the_direction_of_travel() {
        let mut gallery = Gallery::empty();
        let dir = tempfile::tempdir().unwrap();
        for i in 1..=9 {
            fs::write(dir.path().join(format!("{i}.jpg")), b"x").unwrap();
        }
        let registry = DecoderRegistry::new_default();
        gallery.load_from(dir.path(), &registry).unwrap();
        assert_eq!(gallery.prefetch_window(), [0, 1, 2, 3]);

        gallery.last();
        gallery.prev();
        assert_eq!(gallery.prefetch_window(), [7, 6, 5, 4, 8]);
        gallery.next();
        assert_eq!(gallery.prefetch_window(), [8, 7]);
        gallery.set_index(4);
        assert_eq!(gallery.prefetch_window(), [4, 3, 2, 1, 5]);

        // A freshly opened folder looks forward again.
        gallery
            .load_from(&dir.path().join("5.jpg"), &registry)
            .unwrap();
        assert_eq!(gallery.prefetch_window(), [4, 5, 6, 7, 3]);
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
            gallery.current().and_then(|path| path.file_name()),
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
        assert_eq!(gallery.current().unwrap(), link);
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
        assert_eq!(gallery.current().unwrap().file_name().unwrap(), "b.jpg");
    }
}

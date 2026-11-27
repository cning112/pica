//! Folder scanning and indexed navigation.
//!
//! Phase 1 works directly on directories: no import step, no database. The
//! gallery is just a sorted list of supported paths plus a cursor.

use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use pica_core::DecoderRegistry;

#[derive(Debug, Default)]
pub struct Gallery {
    paths: Vec<PathBuf>,
    index: usize,
}

impl Gallery {
    pub fn empty() -> Self {
        Self::default()
    }

    /// Loads a directory, or the directory containing `path`, selecting the
    /// requested file when one is given.
    pub fn load_from(&mut self, path: &Path, registry: &DecoderRegistry) -> Result<()> {
        // Make relative paths absolute without resolving symlinks: a bare
        // `a.jpg` has an empty parent, and a symlink should be browsed in the
        // directory containing the link rather than its target.
        let path = std::path::absolute(path)
            .with_context(|| format!("could not resolve {}", path.display()))?;
        let (dir, selected) = if path.is_dir() {
            (path, None)
        } else {
            let parent = path
                .parent()
                .map(Path::to_path_buf)
                .context("path has no parent directory")?;
            (parent, Some(path))
        };

        let mut paths = scan_directory(&dir, registry)?;
        if paths.is_empty() {
            bail!("no supported images in {}", dir.display());
        }
        paths.sort_by(|a, b| natural_path_cmp(a, b));

        let index = selected
            .as_ref()
            .and_then(|selected| paths.iter().position(|candidate| candidate == selected))
            .unwrap_or(0);

        self.paths = paths;
        self.index = index;
        Ok(())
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
        self.index = index;
        true
    }

    pub fn next(&mut self) -> bool {
        if self.is_empty() || self.index + 1 >= self.paths.len() {
            return false;
        }
        self.index += 1;
        true
    }

    pub fn prev(&mut self) -> bool {
        if self.index == 0 {
            return false;
        }
        self.index -= 1;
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

    /// Current ± `radius`, clipped to the gallery, including the current item.
    pub fn window_ids(&self, radius: usize) -> Vec<u64> {
        if self.is_empty() {
            return Vec::new();
        }
        let start = self.index.saturating_sub(radius);
        let end = (self.index + radius).min(self.paths.len() - 1);
        (start..=end).map(|i| i as u64).collect()
    }

    pub fn neighbours_in_window(&self, id: u64, radius: usize) -> bool {
        let Some(current) = self.current_id() else {
            return false;
        };
        id.abs_diff(current) <= radius as u64
    }
}

/// Lists supported, non-hidden files directly inside `dir` (not recursive).
pub fn scan_directory(dir: &Path, registry: &DecoderRegistry) -> Result<Vec<PathBuf>> {
    let entries =
        fs::read_dir(dir).with_context(|| format!("could not read directory {}", dir.display()))?;

    let mut paths = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                tracing::warn!(%error, "skipping unreadable directory entry");
                continue;
            }
        };
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') {
            continue;
        }
        // `file_type()` does not follow symlinks; photo libraries sometimes
        // link files, so resolve through `is_file()`.
        if !path.is_file() {
            continue;
        }
        if registry.supports(&path) {
            paths.push(path);
        }
    }

    paths.sort_by(|a, b| natural_path_cmp(a, b));
    Ok(paths)
}

/// Case-insensitive natural ordering: `IMG_2` sorts before `IMG_10`.
pub fn natural_path_cmp(a: &Path, b: &Path) -> Ordering {
    let a = a
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let b = b
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    natural_cmp(&a, &b)
}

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
    fn scans_supported_files_only() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.jpg"), b"x").unwrap();
        fs::write(dir.path().join("b.txt"), b"x").unwrap();
        fs::write(dir.path().join(".hidden.jpg"), b"x").unwrap();
        fs::write(dir.path().join("c.JPEG"), b"x").unwrap();
        fs::create_dir(dir.path().join("nested")).unwrap();

        let registry = DecoderRegistry::new_default();
        let paths = scan_directory(dir.path(), &registry).unwrap();
        let names: Vec<_> = paths
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["a.jpg", "c.JPEG"]);
    }

    #[test]
    fn window_ids_clip_at_edges() {
        let mut gallery = Gallery::empty();
        let dir = tempfile::tempdir().unwrap();
        for name in ["1.jpg", "2.jpg", "3.jpg", "4.jpg"] {
            fs::write(dir.path().join(name), b"x").unwrap();
        }
        let registry = DecoderRegistry::new_default();
        gallery.load_from(dir.path(), &registry).unwrap();
        assert_eq!(gallery.window_ids(2), vec![0, 1, 2]);

        gallery.set_index(2);
        assert_eq!(gallery.window_ids(2), vec![0, 1, 2, 3]);
        assert!(gallery.neighbours_in_window(0, 2));
        assert!(!gallery.neighbours_in_window(9, 2));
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

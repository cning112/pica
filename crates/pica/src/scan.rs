//! Finding the photos under a path, and accounting for what was left out
//! (ADR-0013).

use std::cmp::Ordering;
use std::collections::VecDeque;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use pica_core::formats::extension_of;
use pica_core::protect::is_photo_library;
use pica_core::DecoderRegistry;

use crate::gallery::natural_cmp;

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Folder levels below the one opened.
    pub depth: usize,
    /// Directory entries looked at before giving up.
    pub entries: usize,
}

impl Limits {
    /// Only the files directly inside the folder.
    pub const FOLDER: Self = Self {
        depth: 0,
        entries: 100_000,
    };
    /// The folder and everything beneath it.
    pub const TREE: Self = Self {
        depth: 8,
        entries: 100_000,
    };
}

/// What a scan saw but cannot show.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub heic: usize,
    pub avif: usize,
    pub raw: usize,
    pub libraries: usize,
    pub unreadable: usize,
    /// A limit stopped the walk before it finished.
    pub truncated: bool,
}

impl Skipped {
    /// A sentence or two for the person who opened the folder.
    pub fn summary(&self) -> Option<String> {
        let counted = [
            (self.heic, "HEIC file", "HEIC files"),
            (self.avif, "AVIF file", "AVIF files"),
            (self.raw, "RAW file", "RAW files"),
            (self.libraries, "photo library", "photo libraries"),
            (
                self.unreadable,
                "folder that could not be read",
                "folders that could not be read",
            ),
        ];
        let parts: Vec<String> = counted
            .into_iter()
            .filter(|(count, _, _)| *count > 0)
            .map(|(count, one, many)| format!("{count} {}", if count == 1 { one } else { many }))
            .collect();

        let mut sentences = Vec::new();
        if !parts.is_empty() {
            sentences.push(format!("Skipped {}.", parts.join(", ")));
        }
        if self.truncated {
            sentences.push("Only part of this folder was searched.".to_string());
        }
        (!sentences.is_empty()).then(|| sentences.join(" "))
    }

    fn count_unsupported(&mut self, path: &Path) {
        match extension_of(path).as_deref() {
            Some("heic" | "heif") => self.heic += 1,
            Some("avif") => self.avif += 1,
            Some("dng" | "cr2" | "cr3" | "nef" | "arw" | "raf" | "orf" | "rw2" | "pef" | "srw") => {
                self.raw += 1
            }
            _ => {}
        }
    }
}

/// Enough about a file to notice that it was rewritten.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    length: u64,
    modified: Option<SystemTime>,
}

#[derive(Debug, Clone)]
pub struct Found {
    pub path: PathBuf,
    pub stamp: Stamp,
}

#[derive(Debug, Clone, Default)]
pub struct Scan {
    /// Folder by folder, each in natural name order.
    pub photos: Vec<Found>,
    pub skipped: Skipped,
}

/// Walks `root`, skipping hidden entries, symlinked folders and photo
/// libraries. Fails only if `root` itself cannot be read.
pub fn scan(root: &Path, registry: &DecoderRegistry, limits: Limits) -> io::Result<Scan> {
    let mut found = Scan::default();
    let mut seen = 0;
    // Breadth first, so a limit keeps what is nearest the folder opened.
    let mut folders = VecDeque::from([(root.to_path_buf(), 0)]);

    'walk: while let Some((folder, depth)) = folders.pop_front() {
        let entries = match fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(error) if depth == 0 => return Err(error),
            Err(error) => {
                tracing::warn!(%error, folder = %folder.display(), "skipping unreadable folder");
                found.skipped.unreadable += 1;
                continue;
            }
        };
        let mut subfolders = Vec::new();
        for entry in entries {
            if seen == limits.entries {
                found.skipped.truncated = true;
                break 'walk;
            }
            seen += 1;

            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    tracing::warn!(%error, "skipping unreadable directory entry");
                    continue;
                }
            };
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let path = entry.path();
            // `file_type` does not follow symlinks, which keeps the walk out of
            // loops; linked files still count through `is_file`.
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                if is_photo_library(&path) {
                    found.skipped.libraries += 1;
                } else if limits.depth > 0 {
                    subfolders.push(path);
                }
            } else if let Ok(metadata) = fs::metadata(&path) {
                if !metadata.is_file() {
                    continue;
                }
                if registry.supports(&path) {
                    let stamp = Stamp {
                        length: metadata.len(),
                        modified: metadata.modified().ok(),
                    };
                    found.photos.push(Found { path, stamp });
                } else {
                    found.skipped.count_unsupported(&path);
                }
            }
        }
        if depth < limits.depth {
            folders.extend(subfolders.into_iter().map(|path| (path, depth + 1)));
        } else if limits.depth > 0 && !subfolders.is_empty() {
            found.skipped.truncated = true;
        }
    }

    found.photos.sort_by(|a, b| tree_order(&a.path, &b.path));
    Ok(found)
}

/// A folder's own photos come before those of its subfolders.
fn tree_order(a: &Path, b: &Path) -> Ordering {
    let folder = |path: &Path| -> Vec<String> {
        path.parent()
            .map(|parent| {
                parent
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default()
    };
    let (folder_a, folder_b) = (folder(a), folder(b));
    folder_a
        .iter()
        .zip(&folder_b)
        .map(|(x, y)| natural_cmp(x, y).then_with(|| x.cmp(y)))
        .find(|order| order.is_ne())
        .unwrap_or_else(|| folder_a.len().cmp(&folder_b.len()))
        .then_with(|| {
            let name = |path: &Path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default()
            };
            natural_cmp(&name(a), &name(b))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(files: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for file in files {
            let path = dir.path().join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"x").unwrap();
        }
        dir
    }

    fn run(root: &Path, limits: Limits) -> (Vec<String>, Skipped) {
        let found = scan(root, &DecoderRegistry::new_default(), limits).unwrap();
        let photos = found
            .photos
            .iter()
            .map(|found| {
                let relative = found.path.strip_prefix(root).unwrap();
                relative.to_string_lossy().replace('\\', "/")
            })
            .collect();
        (photos, found.skipped)
    }

    #[test]
    fn a_tree_is_listed_folder_by_folder() {
        let dir = tree(&[
            "2024/trip10/a.jpg",
            "2024/trip2/b.jpg",
            "2024/trip2/a.jpg",
            "2024/z.jpg",
            "top.jpg",
        ]);
        let (photos, skipped) = run(dir.path(), Limits::TREE);
        assert_eq!(
            photos,
            [
                "top.jpg",
                "2024/z.jpg",
                "2024/trip2/a.jpg",
                "2024/trip2/b.jpg",
                "2024/trip10/a.jpg",
            ]
        );
        assert_eq!(skipped, Skipped::default());
    }

    #[test]
    fn a_single_folder_ignores_subfolders() {
        let dir = tree(&["a.jpg", "b.txt", ".hidden.jpg", "c.JPEG", "nested/d.jpg"]);
        let (photos, skipped) = run(dir.path(), Limits::FOLDER);
        assert_eq!(photos, ["a.jpg", "c.JPEG"]);
        assert_eq!(skipped, Skipped::default());
    }

    #[test]
    fn counts_what_it_cannot_show_and_stays_out_of_libraries() {
        let dir = tree(&[
            "a.jpg",
            "b.HEIC",
            "c.heif",
            "d.cr3",
            "notes.txt",
            ".cache/e.jpg",
            "Photos Library.photoslibrary/originals/f.jpg",
        ]);
        let (photos, skipped) = run(dir.path(), Limits::TREE);
        assert_eq!(photos, ["a.jpg"]);
        assert_eq!(
            skipped.summary().as_deref(),
            Some("Skipped 2 HEIC files, 1 RAW file, 1 photo library.")
        );
    }

    #[test]
    fn limits_are_reported() {
        let dir = tree(&["1.jpg", "a/2.jpg", "a/b/3.jpg"]);

        let (photos, skipped) = run(
            dir.path(),
            Limits {
                depth: 1,
                entries: 100,
            },
        );
        assert_eq!(photos, ["1.jpg", "a/2.jpg"]);
        assert!(skipped.truncated);

        let (photos, skipped) = run(
            dir.path(),
            Limits {
                depth: 8,
                entries: 2,
            },
        );
        assert_eq!(photos, ["1.jpg"]);
        assert!(skipped.truncated);
    }

    #[cfg(unix)]
    #[test]
    fn does_not_follow_symlinked_folders() {
        let dir = tree(&["a.jpg"]);
        std::os::unix::fs::symlink(dir.path(), dir.path().join("loop")).unwrap();
        assert_eq!(run(dir.path(), Limits::TREE).0, ["a.jpg"]);
    }
}

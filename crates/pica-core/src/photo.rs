//! What a photo is, wherever it is kept (ADR-0018).

use std::path::{Path, PathBuf};

/// One photo.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Photo {
    File(PathBuf),
    Library(LibraryItem),
}

/// A picture held by a system photo library.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LibraryItem {
    /// The library's own identifier, the same from one launch to the next.
    pub id: String,
    /// What to call it on screen.
    pub name: String,
}

impl Photo {
    pub fn name(&self) -> String {
        match self {
            Self::File(path) => path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned(),
            Self::Library(item) => item.name.clone(),
        }
    }

    /// The file behind this photo, if it is one.
    pub fn file(&self) -> Option<&Path> {
        match self {
            Self::File(path) => Some(path),
            Self::Library(_) => None,
        }
    }

    /// The path whose sidecar holds this photo's edits: the file itself, or a
    /// name inside `library_edits` made from the item's identifier.
    pub fn edit_key(&self, library_edits: &Path) -> PathBuf {
        match self {
            Self::File(path) => path.clone(),
            Self::Library(item) => library_edits.join(file_name_for(&item.id)),
        }
    }
}

/// An identifier as one file name: library identifiers contain slashes. Two
/// different identifiers never give the same name.
fn file_name_for(id: &str) -> String {
    let mut name = String::with_capacity(id.len());
    for byte in id.bytes() {
        if byte.is_ascii_alphanumeric() || byte == b'-' {
            name.push(char::from(byte));
        } else {
            name.push_str(&format!("_{byte:02X}"));
        }
    }
    name
}

impl From<PathBuf> for Photo {
    fn from(path: PathBuf) -> Self {
        Self::File(path)
    }
}

impl From<&Path> for Photo {
    fn from(path: &Path) -> Self {
        Self::File(path.to_path_buf())
    }
}

impl From<&PathBuf> for Photo {
    fn from(path: &PathBuf) -> Self {
        Self::File(path.clone())
    }
}

impl From<&str> for Photo {
    fn from(path: &str) -> Self {
        Self::File(PathBuf::from(path))
    }
}

impl From<LibraryItem> for Photo {
    fn from(item: LibraryItem) -> Self {
        Self::Library(item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_library_items_edits_live_in_the_given_folder() {
        let photo = Photo::from(LibraryItem {
            id: "9F2C-1/L0/001".to_string(),
            name: "2024-05-12".to_string(),
        });
        let key = photo.edit_key(Path::new("/data/edits"));
        assert_eq!(key, Path::new("/data/edits/9F2C-1_2FL0_2F001"));
        assert_eq!(photo.file(), None);
    }

    #[test]
    fn different_identifiers_get_different_names() {
        assert_ne!(file_name_for("a/b"), file_name_for("a_b"));
        assert_ne!(file_name_for("a_2Fb"), file_name_for("a/b"));
        assert!(!file_name_for("../..").contains(['/', '.']));
    }

    #[test]
    fn a_files_edits_sit_beside_it() {
        let photo = Photo::from("/photos/a.jpg");
        assert_eq!(
            photo.edit_key(Path::new("/data")),
            Path::new("/photos/a.jpg")
        );
        assert_eq!(photo.name(), "a.jpg");
    }
}

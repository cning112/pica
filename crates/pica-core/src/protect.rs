//! Where Pica refuses to write (ADR-0011).

use std::path::{Path, PathBuf};

use crate::error::{PicaError, Result};

/// Directory extensions of packages another application manages.
const LIBRARY_EXTENSIONS: &[&str] = &[
    "photoslibrary",
    "photolibrary",
    "migratedphotolibrary",
    "aplibrary",
    "lrlibrary",
    "lrdata",
];

/// Whether `dir` is itself a photo library package.
pub fn is_photo_library(dir: &Path) -> bool {
    dir.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            LIBRARY_EXTENSIONS
                .iter()
                .any(|library| extension.eq_ignore_ascii_case(library))
        })
}

/// The photo library holding `path`, looked up both as written and with
/// symlinks resolved.
pub fn photo_library_of(path: &Path) -> Option<PathBuf> {
    let in_path = |path: &Path| {
        path.ancestors()
            .skip(1)
            .find(|ancestor| is_photo_library(ancestor))
            .map(Path::to_path_buf)
    };
    in_path(path).or_else(|| path.canonicalize().ok().and_then(|real| in_path(&real)))
}

/// Refuses a new file next to `image` when that would modify a photo library.
pub fn check_writable_beside(image: &Path) -> Result<()> {
    match photo_library_of(image) {
        None => Ok(()),
        Some(library) => Err(PicaError::refused(
            image,
            format!(
                "Pica does not write inside {}",
                library
                    .file_name()
                    .unwrap_or(library.as_os_str())
                    .to_string_lossy()
            ),
        )),
    }
}

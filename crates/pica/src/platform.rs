//! What this platform adds to Pica.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;

use pica_core::DecoderRegistry;

use crate::folder_library::FolderLibrary;

/// Calls `open` with what the system asks Pica to open, for as long as the
/// returned value is kept. Call before the event loop runs.
#[cfg(target_os = "macos")]
pub fn listen_for_opens(open: impl Fn(PathBuf) + 'static) -> impl Sized {
    pica_apple::on_open_documents(move |paths| {
        // Of a selection, the first is shown in its folder (ADR-0025).
        if let Some(first) = paths.into_iter().next() {
            open(first);
        }
    })
}

/// Elsewhere a file to open arrives as an argument, so nothing listens.
#[cfg(not(target_os = "macos"))]
pub fn listen_for_opens(_open: impl Fn(PathBuf) + 'static) -> NotListening {
    NotListening
}

#[cfg(not(target_os = "macos"))]
pub struct NotListening;

/// Everything Pica can show here: its formats and the system photo library.
pub fn sources() -> DecoderRegistry {
    let mut registry = decoders();
    if let Some(folder) = std::env::var_os("PICA_FAKE_LIBRARY") {
        registry.set_library(Arc::new(FolderLibrary::new(folder.into(), decoders())));
        return registry;
    }
    // Apple Photos (ADR-0019).
    #[cfg(target_os = "macos")]
    registry.set_library(Arc::new(pica_apple::PhotoKitLibrary));
    registry
}

/// Every format Pica can show here.
pub fn decoders() -> DecoderRegistry {
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut registry = DecoderRegistry::new_default();
    // HEIC comes from the system decoder (ADR-0017), which is also faster at
    // screen-size JPEG (ADR-0027).
    #[cfg(target_os = "macos")]
    {
        registry.register(Box::new(pica_apple::ImageIoFormat));
        registry.prefer(Box::new(pica_apple::SystemJpegFormat));
    }
    registry
}

/// Where the edits of library pictures are kept. `PICA_DATA_DIR` moves Pica's
/// data folder.
pub fn library_edits_dir() -> PathBuf {
    data_dir(std::env::consts::OS, |name| std::env::var_os(name)).join("library-edits")
}

/// Where copies of library pictures are written. `PICA_EXPORT_DIR` overrides it.
pub fn export_dir() -> PathBuf {
    let env = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
    if let Some(dir) = env("PICA_EXPORT_DIR") {
        return dir.into();
    }
    let home = env(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    home.map_or_else(std::env::temp_dir, PathBuf::from)
        .join("Pictures")
        .join("Pica Exports")
}

fn data_dir(os: &str, env: impl Fn(&str) -> Option<OsString>) -> PathBuf {
    let var = |name: &str| {
        env(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    if let Some(dir) = var("PICA_DATA_DIR") {
        return dir;
    }
    let found = match os {
        "macos" => var("HOME").map(|home| home.join("Library/Application Support/Pica")),
        "windows" => var("APPDATA").map(|data| data.join("Pica")),
        _ => var("XDG_DATA_HOME")
            .or_else(|| var("HOME").map(|home| home.join(".local/share")))
            .map(|data| data.join("pica")),
    };
    found.unwrap_or_else(|| std::env::temp_dir().join("pica"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn data_lives_where_each_platform_expects() {
        let home = |name: &str| (name == "HOME").then(|| OsString::from("/home/me"));
        assert_eq!(
            data_dir("macos", home),
            Path::new("/home/me/Library/Application Support/Pica")
        );
        assert_eq!(
            data_dir("linux", home),
            Path::new("/home/me/.local/share/pica")
        );
    }

    #[test]
    fn heic_is_viewable_on_macos_only() {
        let supported = decoders().supports(Path::new("a.HEIC"));
        assert_eq!(supported, cfg!(target_os = "macos"));
    }
}

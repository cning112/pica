//! Watching the open folder for changes (ADR-0020).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use notify::event::ModifyKind;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use pica_core::DecoderRegistry;

/// Watches a folder for as long as it is kept.
pub struct FolderWatch {
    _watcher: RecommendedWatcher,
}

impl FolderWatch {
    /// Calls `changed`, on another thread, whenever the photos under `root` may
    /// have changed. It says so often; the caller waits for things to settle.
    pub fn start(
        root: &Path,
        recursive: bool,
        registry: Arc<DecoderRegistry>,
        changed: impl Fn() + Send + 'static,
    ) -> notify::Result<Self> {
        // Some systems report resolved paths, whatever was asked for.
        let resolved = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let roots: [PathBuf; 2] = [root.to_path_buf(), resolved];
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<Event>| match event {
                Ok(event) if matters(&event, &roots, &registry) => changed(),
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(%error, "folder watch");
                    changed();
                }
            })?;
        let mode = if recursive {
            RecursiveMode::Recursive
        } else {
            RecursiveMode::NonRecursive
        };
        watcher.watch(root, mode)?;
        Ok(Self { _watcher: watcher })
    }
}

/// Whether an event could change what a scan finds. Pica's own sidecars and
/// temporary files must not count.
fn matters(event: &Event, roots: &[PathBuf], registry: &DecoderRegistry) -> bool {
    if event.need_rescan() {
        return true;
    }
    if matches!(event.kind, EventKind::Access(_)) {
        return false;
    }
    // Something that has gone can no longer be asked whether it was a folder.
    let may_remove = matches!(
        event.kind,
        EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
    );
    event.paths.iter().any(|path| {
        let below = roots
            .iter()
            .find_map(|root| path.strip_prefix(root).ok())
            .unwrap_or(path);
        let hidden = below
            .components()
            .any(|part| part.as_os_str().to_string_lossy().starts_with('.'));
        let sidecar = path.to_string_lossy().ends_with(".sidecar.json");
        !hidden && !sidecar && (may_remove || registry.supports(path) || path.is_dir())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{CreateKind, RemoveKind};
    use std::sync::mpsc;
    use std::time::Duration;

    fn event(kind: EventKind, path: &str) -> bool {
        let event = Event::new(kind).add_path(path.into());
        matters(
            &event,
            &[PathBuf::from("/photos")],
            &DecoderRegistry::new_default(),
        )
    }

    #[test]
    fn only_changes_a_scan_could_see_count() {
        let create = EventKind::Create(CreateKind::File);
        assert!(event(create, "/photos/trip/a.jpg"));
        assert!(!event(create, "/photos/notes.txt"));
        assert!(!event(create, "/photos/.a.jpg.sidecar.tmp.1.2"));
        assert!(!event(create, "/photos/.cache/a.jpg"));
        assert!(!event(create, "/photos/a.jpg.sidecar.json"));
        // A removed folder, whatever its name.
        let remove = EventKind::Remove(RemoveKind::Any);
        assert!(event(remove, "/photos/Trip.2024"));
        assert!(!event(remove, "/photos/a.jpg.sidecar.json"));
    }

    #[test]
    fn a_new_photo_in_a_subfolder_is_noticed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("trip")).unwrap();
        let (changed, changes) = mpsc::channel();
        let registry = Arc::new(DecoderRegistry::new_default());
        let _watch = FolderWatch::start(dir.path(), true, registry, move || {
            let _ = changed.send(());
        })
        .unwrap();

        std::fs::write(dir.path().join("trip/a.jpg"), b"x").unwrap();

        changes
            .recv_timeout(Duration::from_secs(10))
            .expect("the watcher reports the new file");
    }
}

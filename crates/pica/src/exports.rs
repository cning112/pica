//! Background exports: one thread each, results collected by the UI thread.

use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use pica_core::export::export;
use pica_core::{DecoderRegistry, EditStack};

pub type ExportResult = Result<PathBuf, String>;

pub struct Exports {
    sender: Sender<ExportResult>,
    results: Receiver<ExportResult>,
    threads: Vec<JoinHandle<()>>,
}

impl Default for Exports {
    fn default() -> Self {
        let (sender, results) = mpsc::channel();
        Self {
            sender,
            results,
            threads: Vec::new(),
        }
    }
}

impl Exports {
    /// Exports `source` with `edits`; `wake` fires once the result is ready.
    pub fn start(
        &mut self,
        registry: Arc<DecoderRegistry>,
        source: PathBuf,
        edits: EditStack,
        wake: impl FnOnce() + Send + 'static,
    ) {
        let sender = self.sender.clone();
        let work = move || {
            let result = panic::catch_unwind(AssertUnwindSafe(|| {
                export(&registry, &source, &edits, &AtomicBool::new(false))
            }));
            let result = match result {
                Ok(result) => result.map_err(|error| error.to_string()),
                Err(_) => Err(format!("{} could not be processed", source.display())),
            };
            let _ = sender.send(result);
            wake();
        };
        match thread::Builder::new()
            .name("pica-export".into())
            .spawn(work)
        {
            Ok(handle) => self.threads.push(handle),
            Err(error) => {
                let _ = self.sender.send(Err(error.to_string()));
            }
        }
    }

    /// Results that have arrived since the last call.
    pub fn finished(&mut self) -> Vec<ExportResult> {
        self.threads.retain(|thread| !thread.is_finished());
        self.results.try_iter().collect()
    }

    /// Blocks until every running export has finished.
    pub fn wait(&mut self) {
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn reports_each_export_once() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("a.png");
        image::RgbaImage::new(4, 4).save(&good).unwrap();
        let registry = Arc::new(DecoderRegistry::new_default());
        let mut exports = Exports::default();
        let (woke, wakes) = mpsc::channel();
        for source in [good, dir.path().join("missing.png")] {
            let woke = woke.clone();
            exports.start(registry.clone(), source, EditStack::default(), move || {
                let _ = woke.send(());
            });
        }
        for _ in 0..2 {
            wakes.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        let mut results = exports.finished();
        results.sort_by_key(Result::is_err);
        assert_eq!(results[0], Ok(dir.path().join("a-edited.png")));
        assert!(results[1].is_err());
        assert!(exports.finished().is_empty());
    }
}

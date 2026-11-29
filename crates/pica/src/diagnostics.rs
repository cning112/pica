//! The log file and panic report (ADR-0015).

use std::backtrace::Backtrace;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::panic;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use tracing_subscriber::fmt::writer::MakeWriterExt;
use tracing_subscriber::EnvFilter;

const FILE_NAME: &str = "pica.log";
/// Past this size the log is set aside and a new one started.
const MAX_BYTES: u64 = 5 * 1024 * 1024;

/// Sends messages to standard error and the log file, and records panics.
/// Returns the log file's path if it could be opened.
pub fn init() -> Option<PathBuf> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let opened = log_dir(std::env::consts::OS, |name| std::env::var_os(name))
        .map(|dir| open_log(&dir, MAX_BYTES));
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .with_ansi(false);

    let path = match opened {
        Some(Ok((path, file))) => {
            let _ = builder
                .with_writer(io::stderr.and(Mutex::new(file)))
                .try_init();
            Some(path)
        }
        other => {
            let _ = builder.with_writer(io::stderr).try_init();
            if let Some(Err(error)) = other {
                tracing::warn!(%error, "no log file");
            }
            None
        }
    };

    let report = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        tracing::error!("{info}\n{}", Backtrace::force_capture());
        report(info);
    }));
    path
}

/// Where this platform keeps logs. `PICA_LOG_DIR` overrides it.
fn log_dir(os: &str, env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let var = |name: &str| {
        env(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    if let Some(dir) = var("PICA_LOG_DIR") {
        return Some(dir);
    }
    match os {
        "macos" => var("HOME").map(|home| home.join("Library/Logs/Pica")),
        "windows" => var("LOCALAPPDATA").map(|data| data.join("Pica").join("logs")),
        _ => var("XDG_STATE_HOME")
            .or_else(|| var("HOME").map(|home| home.join(".local/state")))
            .map(|state| state.join("pica")),
    }
}

/// Opens the log for appending, first setting aside one that has grown past
/// `max_bytes`.
fn open_log(dir: &Path, max_bytes: u64) -> io::Result<(PathBuf, File)> {
    fs::create_dir_all(dir)?;
    let path = dir.join(FILE_NAME);
    if fs::metadata(&path).is_ok_and(|log| log.len() > max_bytes) {
        fs::rename(&path, dir.join(format!("{FILE_NAME}.1")))?;
    }
    let file = OpenOptions::new().create(true).append(true).open(&path)?;
    Ok((path, file))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn dir_for(os: &str, vars: &[(&str, &str)]) -> Option<PathBuf> {
        log_dir(os, |name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(value))
        })
    }

    #[test]
    fn each_platform_has_its_own_log_folder() {
        let home = [("HOME", "/home/a")];
        assert_eq!(
            dir_for("macos", &home),
            Some("/home/a/Library/Logs/Pica".into())
        );
        assert_eq!(
            dir_for("linux", &home),
            Some("/home/a/.local/state/pica".into())
        );
        assert_eq!(
            dir_for("linux", &[("HOME", "/home/a"), ("XDG_STATE_HOME", "/s")]),
            Some("/s/pica".into())
        );
        assert_eq!(
            dir_for("windows", &[("LOCALAPPDATA", "C:/data")]),
            Some(Path::new("C:/data").join("Pica").join("logs"))
        );
        assert_eq!(
            dir_for("macos", &[("PICA_LOG_DIR", "/logs")]),
            Some("/logs".into())
        );
        assert_eq!(dir_for("macos", &[]), None);
    }

    #[test]
    fn a_large_log_is_set_aside_once() {
        let dir = tempfile::tempdir().unwrap();
        let (path, mut file) = open_log(dir.path(), 8).unwrap();
        file.write_all(b"first run, long").unwrap();
        drop(file);

        let (_, mut file) = open_log(dir.path(), 8).unwrap();
        file.write_all(b"second").unwrap();
        drop(file);
        open_log(dir.path(), 8).unwrap();

        assert_eq!(fs::read(&path).unwrap(), b"second");
        assert_eq!(
            fs::read(dir.path().join("pica.log.1")).unwrap(),
            b"first run, long"
        );
    }
}

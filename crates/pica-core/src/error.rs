//! Error types shared by every Pica subsystem.

use std::io;
use std::path::{Path, PathBuf};

/// Result alias used throughout `pica-core`.
pub type Result<T> = std::result::Result<T, PicaError>;

/// A user-facing error. Every variant carries enough context to be shown in the
/// UI without the caller having to re-open the file.
#[derive(Debug, thiserror::Error)]
pub enum PicaError {
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("could not decode {path}: {message}")]
    Decode { path: PathBuf, message: String },

    #[error("unsupported image format: {0}")]
    Unsupported(String),

    /// A write that would have destroyed something (ADR-0011).
    #[error("{reason}")]
    Refused { path: PathBuf, reason: String },

    /// A system photo library could not do what was asked.
    #[error("{0}")]
    Library(String),

    #[error("operation cancelled")]
    Cancelled,

    #[error("invalid image data: {0}")]
    Invalid(String),
}

impl PicaError {
    pub fn io(path: impl AsRef<Path>, source: io::Error) -> Self {
        Self::Io {
            path: path.as_ref().to_path_buf(),
            source,
        }
    }

    pub fn refused(path: impl AsRef<Path>, reason: impl Into<String>) -> Self {
        Self::Refused {
            path: path.as_ref().to_path_buf(),
            reason: reason.into(),
        }
    }

    pub fn decode(path: impl AsRef<Path>, err: impl std::fmt::Display) -> Self {
        Self::Decode {
            path: path.as_ref().to_path_buf(),
            message: err.to_string(),
        }
    }

    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }

    /// What went wrong, without the path, for messages that already name the
    /// file.
    pub fn reason(&self) -> String {
        match self {
            Self::Io { source, .. } if source.kind() == io::ErrorKind::NotFound => {
                "the file no longer exists".to_string()
            }
            Self::Io { source, .. } => source.to_string(),
            Self::Decode { message, .. } => message.clone(),
            other => other.to_string(),
        }
    }
}

/// Returns `Err(Cancelled)` if the cooperative cancellation flag is set.
#[inline]
pub fn check_cancelled(cancel: &std::sync::atomic::AtomicBool) -> Result<()> {
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        Err(PicaError::Cancelled)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reason_does_not_repeat_the_path() {
        let decode = PicaError::decode("/photos/a.jpg", "bad marker");
        assert_eq!(decode.reason(), "bad marker");

        let gone = PicaError::io("/photos/a.jpg", io::ErrorKind::NotFound.into());
        assert_eq!(gone.reason(), "the file no longer exists");
    }
}

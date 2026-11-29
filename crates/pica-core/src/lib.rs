//! Pica core: decoding, metadata, caches and edit sidecars.
//!
//! This crate is deliberately UI-free and GPU-free so its behaviour can be
//! tested on headless CI machines. The desktop binary lives in `crates/pica`.
//!
//! See `ARCHITECTURE.md` at the repository root for the invariants this code is
//! expected to uphold.

#![forbid(unsafe_code)]

pub mod budget;
pub mod cache;
pub mod color;
pub mod decode;
pub mod description;
pub mod edit_session;
pub mod error;
pub mod export;
pub mod fit;
pub mod formats;
pub mod image_buf;
pub mod library;
pub mod metadata;
pub mod photo;
pub mod protect;
pub mod sidecar;

pub use decode::{DecodeEvent, DecodeLevel, DecodePriority, DecodeService, DecodeTask};
pub use edit_session::EditSession;
pub use error::{PicaError, Result};
pub use fit::{DecodeTarget, FitSpec};
pub use formats::{DecodedFrame, DecoderRegistry, FormatDecoder, Probe};
pub use image_buf::ImageBuf;
pub use library::PhotoLibrary;
pub use photo::{LibraryItem, Photo};
pub use sidecar::{CropRect, EditStack, SidecarWriter, WriteFailure};

/// Semantic version of the core crate.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

//! The macOS frameworks Pica calls, behind safe interfaces (ADR-0017). Every
//! `unsafe` block in the project lives in this crate.
//!
//! Empty on other platforms.

#![cfg(target_os = "macos")]

mod bitmap;
pub mod imageio;
mod jpeg;
mod open_events;
mod photos;

pub use imageio::ImageIoFormat;
pub use jpeg::SystemJpegFormat;
pub use open_events::{on_open_documents, OpenDocuments};
pub use photos::PhotoKitLibrary;

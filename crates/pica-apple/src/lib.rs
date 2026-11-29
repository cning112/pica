//! The macOS frameworks Pica calls, behind safe interfaces (ADR-0017). Every
//! `unsafe` block in the project lives in this crate.
//!
//! Empty on other platforms.

#![cfg(target_os = "macos")]

mod bitmap;
pub mod imageio;

pub use imageio::ImageIoFormat;

//! A system photo library: the second place photos come from (ADR-0018).

use std::sync::atomic::AtomicBool;

use crate::error::Result;
use crate::fit::DecodeTarget;
use crate::formats::DecodedFrame;
use crate::photo::LibraryItem;

/// Everything needed to write a copy of a library picture.
pub struct Original {
    /// Every pixel, upright and in sRGB.
    pub frame: DecodedFrame,
    /// Its EXIF block, TIFF-structured, if it has one.
    pub exif: Option<Vec<u8>>,
    /// Captions and keywords, as [`crate::description`] segments.
    pub description: Vec<Vec<u8>>,
    /// The picture's file name without an extension.
    pub file_stem: String,
}

/// A library Pica reads and never writes. Calls block, possibly while a picture
/// is downloaded, so they belong on worker threads.
pub trait PhotoLibrary: Send + Sync {
    /// Every picture, oldest first, asking for permission if need be.
    fn list(&self) -> Result<Vec<LibraryItem>>;

    /// A small picture that is quick to get, or `None` if there is none.
    fn preview(&self, item: &LibraryItem, cancel: &AtomicBool) -> Result<Option<DecodedFrame>>;

    /// A picture at least as large as `target` asks.
    fn scaled(
        &self,
        item: &LibraryItem,
        target: DecodeTarget,
        cancel: &AtomicBool,
    ) -> Result<DecodedFrame>;

    fn original(&self, item: &LibraryItem, cancel: &AtomicBool) -> Result<Original>;
}

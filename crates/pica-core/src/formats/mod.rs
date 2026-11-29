//! Format decoders behind a single trait.
//!
//! JPEG has its own pipeline; other raster formats share one. The trait exposes
//! three decode entry points (fast preview, viewport-scaled, full) so HEIC,
//! AVIF or RAW decoders can be added without the app learning anything new.

mod jpeg;
mod raster;

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use crate::error::{PicaError, Result};
use crate::fit::DecodeTarget;
use crate::image_buf::ImageBuf;
use crate::library::PhotoLibrary;
use crate::metadata::ExifInfo;
use crate::photo::{LibraryItem, Photo};

pub use jpeg::JpegFormat;
pub use raster::RasterFormat;

/// Largest frame that will be allocated.
pub const MAX_DECODE_PIXELS: u64 = 120_000_000;

/// Refuses images that would take unreasonable memory (ADR-0003).
pub fn check_size(width: u32, height: u32, limit: u64) -> Result<()> {
    let pixels = u64::from(width) * u64::from(height);
    if pixels > limit {
        return Err(PicaError::Invalid(format!(
            "refusing to decode {width}x{height} ({pixels} px, limit {limit})"
        )));
    }
    Ok(())
}

/// Header-only information, cheap enough to gather while scanning a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    pub format: &'static str,
    /// Dimensions as stored on disk (before EXIF orientation).
    pub width: u32,
    pub height: u32,
    pub orientation: u16,
    pub has_embedded_thumbnail: bool,
    pub has_icc_profile: bool,
}

/// A decoded frame, already normalized for display.
#[derive(Debug, Clone)]
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    /// EXIF-oriented and (where applicable) ICC-corrected RGBA8.
    pub pixels_rgba8: Vec<u8>,
    /// True for EXIF-thumbnail / low-resolution placeholders.
    pub is_preview: bool,
    /// Orientation that was applied to produce this frame.
    pub orientation: u16,
    /// Whether an ICC → sRGB transform was applied.
    pub icc_applied: bool,
    /// Dimensions before orientation was applied.
    pub source_width: u32,
    pub source_height: u32,
}

impl DecodedFrame {
    pub fn byte_len(&self) -> usize {
        self.pixels_rgba8.len()
    }

    pub fn image_buf(&self) -> Result<ImageBuf> {
        ImageBuf::from_rgba8(self.width, self.height, self.pixels_rgba8.clone())
    }

    /// Number of bytes this frame costs in a cache.
    pub fn footprint(&self) -> usize {
        self.pixels_rgba8.capacity().max(self.pixels_rgba8.len())
    }

    /// Dimensions of the *full-resolution* image after EXIF orientation.
    ///
    /// A preview frame may be much smaller than the image it represents; view
    /// geometry must use these dimensions so zoom percentages stay honest.
    pub fn logical_dimensions(&self) -> (u32, u32) {
        let (width, height) = (self.source_width.max(1), self.source_height.max(1));
        if (5..=8).contains(&self.orientation) {
            (height, width)
        } else {
            (width, height)
        }
    }
}

/// The pluggable decoder interface from the architecture handoff.
pub trait FormatDecoder: Send + Sync {
    /// Human-readable format name (e.g. "JPEG").
    fn name(&self) -> &'static str;

    /// Whether this decoder handles `ext` (lowercase, without the dot).
    fn supports(&self, ext: &str) -> bool;

    /// Reads dimensions and metadata without decoding pixels.
    fn probe(&self, path: &Path) -> Result<Probe>;

    /// Level 0: the cheapest acceptable pixels. May use an embedded EXIF
    /// thumbnail, and may fall back to a tiny scaled decode. `Ok(None)` means
    /// nothing is cheaper than the scaled decode, so no preview is delivered.
    fn decode_fast_preview(&self, path: &Path, cancel: &AtomicBool)
        -> Result<Option<DecodedFrame>>;

    /// Level 1: decode using codec-native downscaling (JPEG DCT scaling). The
    /// result's long edge is at least `target.long_edge_for(..)` of the image's
    /// oriented dimensions, which the decoder learns from the header.
    fn decode_scaled(
        &self,
        path: &Path,
        target: DecodeTarget,
        cancel: &AtomicBool,
    ) -> Result<DecodedFrame>;

    /// Level 2: full-resolution decode.
    fn decode_full(&self, path: &Path, cancel: &AtomicBool) -> Result<DecodedFrame>;
}

/// Where pixels come from: a decoder for each file extension, and the system
/// photo library if there is one.
pub struct DecoderRegistry {
    decoders: Vec<Box<dyn FormatDecoder>>,
    library: Option<Arc<dyn PhotoLibrary>>,
}

impl Default for DecoderRegistry {
    fn default() -> Self {
        Self::new_default()
    }
}

impl DecoderRegistry {
    pub fn new_default() -> Self {
        Self {
            decoders: vec![Box::new(JpegFormat), Box::new(RasterFormat)],
            library: None,
        }
    }

    pub fn register(&mut self, decoder: Box<dyn FormatDecoder>) {
        self.decoders.push(decoder);
    }

    /// Registers a decoder ahead of those already there, to take over the
    /// extensions it supports.
    pub fn prefer(&mut self, decoder: Box<dyn FormatDecoder>) {
        self.decoders.insert(0, decoder);
    }

    pub fn set_library(&mut self, library: Arc<dyn PhotoLibrary>) {
        self.library = Some(library);
    }

    pub fn library(&self) -> Option<&Arc<dyn PhotoLibrary>> {
        self.library.as_ref()
    }

    /// The library holding `item`.
    fn library_for(&self, item: &LibraryItem) -> Result<&dyn PhotoLibrary> {
        self.library.as_deref().ok_or_else(|| {
            PicaError::Library(format!(
                "there is no photo library to read {} from",
                item.name
            ))
        })
    }

    /// Level 0 for any photo; see [`FormatDecoder::decode_fast_preview`].
    pub fn decode_preview(
        &self,
        photo: &Photo,
        cancel: &AtomicBool,
    ) -> Result<Option<DecodedFrame>> {
        match photo {
            Photo::File(path) => require_decoder(self, path)?.decode_fast_preview(path, cancel),
            Photo::Library(item) => self.library_for(item)?.preview(item, cancel),
        }
    }

    /// Level 1 for any photo; see [`FormatDecoder::decode_scaled`].
    pub fn decode_scaled(
        &self,
        photo: &Photo,
        target: DecodeTarget,
        cancel: &AtomicBool,
    ) -> Result<DecodedFrame> {
        match photo {
            Photo::File(path) => require_decoder(self, path)?.decode_scaled(path, target, cancel),
            Photo::Library(item) => self.library_for(item)?.scaled(item, target, cancel),
        }
    }

    /// Every pixel of any photo.
    pub fn decode_full(&self, photo: &Photo, cancel: &AtomicBool) -> Result<DecodedFrame> {
        match photo {
            Photo::File(path) => require_decoder(self, path)?.decode_full(path, cancel),
            Photo::Library(item) => Ok(self.library_for(item)?.original(item, cancel)?.frame),
        }
    }

    pub fn decoder_for(&self, path: &Path) -> Option<&dyn FormatDecoder> {
        let ext = extension_of(path)?;
        self.decoders
            .iter()
            .find(|d| d.supports(&ext))
            .map(|d| d.as_ref())
    }

    pub fn supports(&self, path: &Path) -> bool {
        self.decoder_for(path).is_some()
    }

    /// Extensions handled by the registered decoders (lowercase, no dot).
    pub fn supported_extensions(&self) -> Vec<String> {
        // Decoders do not enumerate extensions, so probe a representative set.
        const CANDIDATES: &[&str] = &[
            "jpg", "jpeg", "jpe", "jfif", "png", "gif", "bmp", "webp", "avif", "heic", "heif",
            "tif", "tiff", "dng", "cr2", "cr3", "nef", "arw", "raf", "orf", "rw2",
        ];
        CANDIDATES
            .iter()
            .filter(|ext| self.decoders.iter().any(|d| d.supports(ext)))
            .map(|ext| (*ext).to_string())
            .collect()
    }
}

pub fn extension_of(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.trim_start_matches('.').to_ascii_lowercase())
        .filter(|e| !e.is_empty())
}

pub fn require_decoder<'a>(
    registry: &'a DecoderRegistry,
    path: &Path,
) -> Result<&'a dyn FormatDecoder> {
    registry.decoder_for(path).ok_or_else(|| {
        PicaError::Unsupported(
            path.extension()
                .and_then(|e| e.to_str())
                .unwrap_or("<no extension>")
                .to_string(),
        )
    })
}

/// Shared helper: finish a decoded buffer into a display frame.
pub(crate) fn finish_frame(
    image: ImageBuf,
    info: &ExifInfo,
    icc: Option<&[u8]>,
    is_preview: bool,
    cancel: &AtomicBool,
    source_width: u32,
    source_height: u32,
) -> Result<DecodedFrame> {
    let orientation = info.orientation;
    let mut image = image.oriented(orientation);
    let icc_applied = crate::color::normalize_to_srgb(&mut image, icc, cancel)?;
    let (width, height) = image.dimensions();
    Ok(DecodedFrame {
        width,
        height,
        pixels_rgba8: image.into_rgba8(),
        is_preview,
        orientation,
        icc_applied,
        source_width,
        source_height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_viewable_extension_is_listed() {
        let registry = DecoderRegistry::new_default();
        let listed = registry.supported_extensions();
        for ext in [
            "jpg", "jpeg", "jpe", "jfif", "png", "gif", "bmp", "webp", "tif", "tiff",
        ] {
            assert!(listed.iter().any(|listed| listed == ext), "{ext}");
        }
    }

    #[test]
    fn extension_matching_is_case_insensitive() {
        assert_eq!(
            extension_of(Path::new("/tmp/Photo.JPG")).as_deref(),
            Some("jpg")
        );
        assert_eq!(extension_of(Path::new("/tmp/photo")), None);
    }

    #[test]
    fn default_registry_recognises_jpeg_and_raster_formats() {
        let registry = DecoderRegistry::new_default();
        for name in [
            "a.jpg", "a.JPEG", "a.png", "a.gif", "a.webp", "a.Tif", "a.bmp",
        ] {
            assert!(registry.supports(Path::new(name)), "{name}");
        }
        assert!(!registry.supports(Path::new("a.heic")));
        assert!(registry.supported_extensions().contains(&"jpg".to_string()));
    }
}

//! HEIC through ImageIO (ADR-0017).

use std::path::Path;
use std::sync::atomic::AtomicBool;

use objc2_core_foundation::{
    CFBoolean, CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType, CFURL,
};
use objc2_image_io::{
    kCGImagePropertyOrientation, kCGImagePropertyPixelHeight, kCGImagePropertyPixelWidth,
    kCGImageSourceCreateThumbnailFromImageAlways, kCGImageSourceCreateThumbnailWithTransform,
    kCGImageSourceShouldCacheImmediately, kCGImageSourceThumbnailMaxPixelSize, CGImageSource,
};
use pica_core::budget::PixelBudget;
use pica_core::error::check_cancelled;
use pica_core::fit::FIT_TARGET_FRACTION;
use pica_core::formats::{check_size, FormatDecoder, Probe, MAX_DECODE_PIXELS};
use pica_core::{DecodeTarget, DecodedFrame, PicaError, Result};

use crate::bitmap;

/// Largest stored image that will be opened at all.
const MAX_SOURCE_PIXELS: u64 = 250_000_000;

pub struct ImageIoFormat;

/// What the header says: stored size and EXIF orientation.
#[derive(Debug, Clone, Copy)]
struct Header {
    width: u32,
    height: u32,
    orientation: u16,
}

impl Header {
    /// Width and height as displayed.
    fn oriented(self) -> (u32, u32) {
        if (5..=8).contains(&self.orientation) {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        }
    }
}

/// An opened image, from a file or from bytes in memory.
struct Source {
    source: CFRetained<CGImageSource>,
    header: Header,
}

impl Source {
    fn file(path: &Path) -> Result<Self> {
        // A missing file deserves a better message than "cannot decode".
        std::fs::metadata(path).map_err(|e| PicaError::io(path, e))?;
        let url = CFURL::from_file_path(path)
            .ok_or_else(|| PicaError::decode(path, "the path cannot be opened"))?;
        // SAFETY: no options are passed.
        let source = unsafe { CGImageSource::with_url(&url, None) }
            .ok_or_else(|| PicaError::decode(path, "macOS cannot read this file"))?;
        Self::new(source, path)
    }

    fn bytes(bytes: &[u8], name: &Path) -> Result<Self> {
        let data = CFData::from_bytes(bytes);
        // SAFETY: no options are passed.
        let source = unsafe { CGImageSource::with_data(&data, None) }
            .ok_or_else(|| PicaError::decode(name, "macOS cannot read this image"))?;
        Self::new(source, name)
    }

    fn new(source: CFRetained<CGImageSource>, name: &Path) -> Result<Self> {
        // SAFETY: no options are passed.
        let properties = unsafe { source.properties_at_index(0, None) }
            .ok_or_else(|| PicaError::decode(name, "the file holds no readable image"))?;
        // SAFETY: ImageIO's property dictionaries have string keys.
        let properties =
            unsafe { CFRetained::cast_unchecked::<CFDictionary<CFString, CFType>>(properties) };
        let number = |key: &CFString| {
            properties
                .get(key)
                .and_then(|value| value.downcast_ref::<CFNumber>().and_then(CFNumber::as_i64))
        };
        // SAFETY: constant CFStrings exported by ImageIO.
        let (width, height, orientation) = unsafe {
            (
                number(kCGImagePropertyPixelWidth),
                number(kCGImagePropertyPixelHeight),
                number(kCGImagePropertyOrientation),
            )
        };
        let side =
            |value: Option<i64>| value.and_then(|v| u32::try_from(v).ok()).filter(|v| *v > 0);
        let (Some(width), Some(height)) = (side(width), side(height)) else {
            return Err(PicaError::decode(name, "the image has no size"));
        };
        check_size(width, height, MAX_SOURCE_PIXELS)?;
        let orientation = orientation
            .and_then(|value| u16::try_from(value).ok())
            .filter(|value| (1..=8).contains(value))
            .unwrap_or(1);
        Ok(Self {
            source,
            header: Header {
                width,
                height,
                orientation,
            },
        })
    }

    /// An upright image no longer than `long_edge`. With `from_image` false only
    /// a thumbnail already stored in the file is returned.
    fn render(&self, long_edge: Option<u32>, from_image: bool) -> Option<Result<bitmap::Pixels>> {
        let edge = long_edge.map(|edge| CFNumber::new_i64(i64::from(edge)));
        let yes: &CFType = CFBoolean::new(true).as_ref();
        let no: &CFType = CFBoolean::new(false).as_ref();
        let flag = if from_image { yes } else { no };
        // SAFETY: constant CFStrings exported by ImageIO.
        let (mut keys, mut values): (Vec<&CFString>, Vec<&CFType>) = unsafe {
            (
                vec![
                    kCGImageSourceCreateThumbnailFromImageAlways,
                    kCGImageSourceCreateThumbnailWithTransform,
                    kCGImageSourceShouldCacheImmediately,
                ],
                vec![flag, yes, yes],
            )
        };
        if let Some(edge) = &edge {
            // SAFETY: as above.
            keys.push(unsafe { kCGImageSourceThumbnailMaxPixelSize });
            values.push((**edge).as_ref());
        }
        let options = CFDictionary::<CFString, CFType>::from_slices(&keys, &values);
        // SAFETY: the keys are ImageIO's, each with the value type it documents.
        let image = unsafe { self.source.thumbnail_at_index(0, Some(options.as_opaque())) }?;
        Some(bitmap::to_srgb(&image).map_err(PicaError::Invalid))
    }

    fn frame(&self, pixels: bitmap::Pixels, is_preview: bool) -> DecodedFrame {
        DecodedFrame {
            width: pixels.width,
            height: pixels.height,
            pixels_rgba8: pixels.rgba,
            is_preview,
            orientation: self.header.orientation,
            // CoreGraphics converted whatever the file used.
            icc_applied: true,
            source_width: self.header.width,
            source_height: self.header.height,
        }
    }

    fn decode(
        &self,
        name: &Path,
        target: DecodeTarget,
        cancel: &AtomicBool,
    ) -> Result<DecodedFrame> {
        check_cancelled(cancel)?;
        let (width, height) = self.header.oriented();
        let long = width.max(height);
        let wanted = match target {
            // ImageIO scales to any size, so a fit view needs none of the slack
            // that coarse JPEG scale steps are allowed.
            DecodeTarget::Fit(_) => {
                (target.long_edge_for(width, height) as f32 / FIT_TARGET_FRACTION).ceil() as u32
            }
            _ => target.long_edge_for(width, height),
        }
        .min(long);
        let scale = f64::from(wanted) / f64::from(long);
        let scaled = |side: u32| (f64::from(side) * scale).ceil() as u32;
        check_size(scaled(width), scaled(height), MAX_DECODE_PIXELS)?;

        let _room = PixelBudget::shared().reserve(width, height, cancel)?;
        let pixels = self
            .render(Some(wanted), true)
            .ok_or_else(|| PicaError::decode(name, "macOS could not decode this image"))??;
        check_cancelled(cancel)?;
        Ok(self.frame(pixels, false))
    }

    /// The thumbnail stored in the file, if it shows the same picture shape.
    fn preview(&self, cancel: &AtomicBool) -> Result<Option<DecodedFrame>> {
        check_cancelled(cancel)?;
        let Some(pixels) = self.render(None, false) else {
            return Ok(None);
        };
        let pixels = pixels?;
        let (width, height) = self.header.oriented();
        let expected = f64::from(width) / f64::from(height);
        let actual = f64::from(pixels.width) / f64::from(pixels.height);
        if (actual / expected - 1.0).abs() > 0.03 {
            return Ok(None);
        }
        Ok(Some(self.frame(pixels, true)))
    }
}

/// Decodes an image held in memory; `name` is only used in messages.
pub fn decode_bytes(
    bytes: &[u8],
    name: &Path,
    target: DecodeTarget,
    cancel: &AtomicBool,
) -> Result<DecodedFrame> {
    Source::bytes(bytes, name)?.decode(name, target, cancel)
}

impl FormatDecoder for ImageIoFormat {
    fn name(&self) -> &'static str {
        "HEIC"
    }

    fn supports(&self, ext: &str) -> bool {
        matches!(ext, "heic" | "heif")
    }

    fn probe(&self, path: &Path) -> Result<Probe> {
        let header = Source::file(path)?.header;
        Ok(Probe {
            format: "HEIC",
            width: header.width,
            height: header.height,
            orientation: header.orientation,
            has_embedded_thumbnail: false,
            has_icc_profile: false,
        })
    }

    fn decode_fast_preview(
        &self,
        path: &Path,
        cancel: &AtomicBool,
    ) -> Result<Option<DecodedFrame>> {
        Source::file(path)?.preview(cancel)
    }

    fn decode_scaled(
        &self,
        path: &Path,
        target: DecodeTarget,
        cancel: &AtomicBool,
    ) -> Result<DecodedFrame> {
        Source::file(path)?.decode(path, target, cancel)
    }

    fn decode_full(&self, path: &Path, cancel: &AtomicBool) -> Result<DecodedFrame> {
        Source::file(path)?.decode(path, DecodeTarget::Full, cancel)
    }
}

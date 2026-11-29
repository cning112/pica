//! PNG, GIF, WebP, BMP and TIFF through the `image` crate (ADR-0008).
//!
//! None of these shrinks while decoding, so every request decodes the whole
//! image and then averages it down to the size a JPEG decode would produce.

use std::path::Path;
use std::sync::atomic::AtomicBool;

use image::{DynamicImage, ImageDecoder, ImageReader, Limits};

use super::{check_size, DecodedFrame, FormatDecoder, Probe, MAX_DECODE_PIXELS};
use crate::budget::PixelBudget;
use crate::error::{check_cancelled, PicaError, Result};
use crate::fit::DecodeTarget;
use crate::image_buf::ImageBuf;

/// Decoder allocations beyond this are refused: the largest allowed image at
/// 16 bits per channel.
const MAX_ALLOCATION: u64 = MAX_DECODE_PIXELS * 8;

pub struct RasterFormat;

/// A decoder positioned after the header, with the size already vetted.
fn open(path: &Path) -> Result<impl ImageDecoder> {
    let mut reader = ImageReader::open(path)
        .and_then(ImageReader::with_guessed_format)
        .map_err(|e| PicaError::io(path, e))?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_ALLOCATION);
    reader.limits(limits);
    let decoder = reader
        .into_decoder()
        .map_err(|e| PicaError::decode(path, e))?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 {
        return Err(PicaError::decode(path, "image has a zero dimension"));
    }
    check_size(width, height, MAX_DECODE_PIXELS)?;
    Ok(decoder)
}

fn decode(path: &Path, target: DecodeTarget, cancel: &AtomicBool) -> Result<DecodedFrame> {
    check_cancelled(cancel)?;
    let mut decoder = open(path)?;
    // Metadata is optional: a broken block must not hide a readable image.
    let orientation = decoder
        .orientation()
        .map_or(1, |orientation| u16::from(orientation.to_exif()));
    let icc = decoder.icc_profile().ok().flatten();
    let (source_width, source_height) = decoder.dimensions();
    // Held until the picture has been reduced to what is wanted (ADR-0028).
    let _room = PixelBudget::shared().reserve(source_width, source_height, cancel)?;

    let pixels = DynamicImage::from_decoder(decoder)
        .map_err(|e| PicaError::decode(path, e))?
        .into_rgba8();
    check_cancelled(cancel)?;
    let image = ImageBuf::from_rgba8(source_width, source_height, pixels.into_raw())?;

    let (width, height) = if (5..=8).contains(&orientation) {
        (source_height, source_width)
    } else {
        (source_width, source_height)
    };
    let long = width.max(height);
    let wanted = target.long_edge_for(width, height);
    let factor = [8, 4, 2]
        .into_iter()
        .find(|factor| long.div_ceil(*factor) >= wanted)
        .unwrap_or(1);

    // Reducing first leaves less to rotate and colour-convert.
    let mut image = image.reduced(factor).oriented(orientation);
    check_cancelled(cancel)?;
    let icc_applied = crate::color::normalize_to_srgb(&mut image, icc.as_deref(), cancel)?;
    let (width, height) = image.dimensions();
    Ok(DecodedFrame {
        width,
        height,
        pixels_rgba8: image.into_rgba8(),
        is_preview: false,
        orientation,
        icc_applied,
        source_width,
        source_height,
    })
}

impl FormatDecoder for RasterFormat {
    fn name(&self) -> &'static str {
        "raster"
    }

    fn supports(&self, ext: &str) -> bool {
        matches!(ext, "png" | "gif" | "webp" | "bmp" | "tif" | "tiff")
    }

    fn probe(&self, path: &Path) -> Result<Probe> {
        let mut decoder = open(path)?;
        let (width, height) = decoder.dimensions();
        Ok(Probe {
            format: "raster",
            width,
            height,
            orientation: decoder
                .orientation()
                .map_or(1, |orientation| u16::from(orientation.to_exif())),
            has_embedded_thumbnail: false,
            has_icc_profile: decoder.icc_profile().ok().flatten().is_some(),
        })
    }

    fn decode_fast_preview(
        &self,
        _path: &Path,
        _cancel: &AtomicBool,
    ) -> Result<Option<DecodedFrame>> {
        // A preview would cost as much as the screen-size decode.
        Ok(None)
    }

    fn decode_scaled(
        &self,
        path: &Path,
        target: DecodeTarget,
        cancel: &AtomicBool,
    ) -> Result<DecodedFrame> {
        decode(path, target, cancel)
    }

    fn decode_full(&self, path: &Path, cancel: &AtomicBool) -> Result<DecodedFrame> {
        decode(path, DecodeTarget::Full, cancel)
    }
}

//! JPEG decoding with DCT shrink-on-load, EXIF previews and ICC handling.

use std::fs::File;
use std::io::{BufReader, Cursor};
use std::path::Path;
use std::sync::atomic::AtomicBool;

use jpeg_decoder::{Decoder, PixelFormat};

use super::{DecodedFrame, FormatDecoder, Probe};
use crate::error::{check_cancelled, PicaError, Result};
use crate::fit::DecodeTarget;
use crate::image_buf::ImageBuf;
use crate::metadata::read_exif;

/// Largest frame that will be allocated.
const MAX_DECODE_PIXELS: u64 = 120_000_000;
/// Largest stored image that will be touched at all: progressive JPEG needs
/// coefficient buffers for every pixel even when scaled (ADR-0003).
const MAX_SOURCE_PIXELS: u64 = 250_000_000;
/// A preview decode fallback target when no usable EXIF thumbnail exists.
const PREVIEW_FALLBACK_DIM: u32 = 320;
/// Embedded thumbnails larger than this are treated as suspicious and ignored.
const MAX_THUMB_PIXELS: u64 = 4_000_000;

/// JPEG via `jpeg-decoder`, which exposes libjpeg-compatible scale factors of
/// 1/8, 1/4, 1/2 and 1 — a true DCT-domain shrink rather than a post-resize.
pub struct JpegFormat;

impl JpegFormat {
    fn open_decoder(path: &Path) -> Result<Decoder<BufReader<File>>> {
        let file = File::open(path).map_err(|e| PicaError::io(path, e))?;
        Ok(Decoder::new(BufReader::new(file)))
    }
}

impl FormatDecoder for JpegFormat {
    fn name(&self) -> &'static str {
        "JPEG"
    }

    fn supports(&self, ext: &str) -> bool {
        matches!(ext, "jpg" | "jpeg" | "jpe" | "jfif")
    }

    fn probe(&self, path: &Path) -> Result<Probe> {
        let exif = read_exif(path)?;
        let mut decoder = Self::open_decoder(path)?;
        decoder
            .read_info()
            .map_err(|e| PicaError::decode(path, e))?;
        let info = decoder
            .info()
            .ok_or_else(|| PicaError::decode(path, "JPEG header contains no frame"))?;
        if info.width == 0 || info.height == 0 {
            return Err(PicaError::decode(path, "JPEG has a zero dimension"));
        }
        Ok(Probe {
            format: "JPEG",
            width: u32::from(info.width),
            height: u32::from(info.height),
            orientation: exif.orientation,
            has_embedded_thumbnail: exif.thumbnail.is_some(),
            has_icc_profile: decoder.icc_profile().is_some(),
        })
    }

    fn decode_fast_preview(
        &self,
        path: &Path,
        cancel: &AtomicBool,
    ) -> Result<Option<DecodedFrame>> {
        check_cancelled(cancel)?;
        let exif = read_exif(path)?;
        check_cancelled(cancel)?;

        // Level 0: use the EXIF thumbnail when present and orientation-consistent.
        if let Some(thumb) = &exif.thumbnail {
            let source = header_dimensions(path).ok().flatten();
            if let Some(frame) = decode_thumbnail(&thumb.jpeg, exif.orientation, source, cancel)? {
                return Ok(Some(frame));
            }
        }

        // Fall back to a cheap scaled decode rather than pretending a thumbnail
        // exists (many modern cameras omit it).
        let target = DecodeTarget::LongEdge(PREVIEW_FALLBACK_DIM);
        let mut frame = self.decode_scaled(path, target, cancel)?;
        frame.is_preview = true;
        Ok(Some(frame))
    }

    fn decode_scaled(
        &self,
        path: &Path,
        target: DecodeTarget,
        cancel: &AtomicBool,
    ) -> Result<DecodedFrame> {
        decode_file(path, target, cancel)
    }

    fn decode_full(&self, path: &Path, cancel: &AtomicBool) -> Result<DecodedFrame> {
        decode_file(path, DecodeTarget::Full, cancel)
    }
}

fn decode_file(path: &Path, target: DecodeTarget, cancel: &AtomicBool) -> Result<DecodedFrame> {
    check_cancelled(cancel)?;
    let exif = read_exif(path)?;
    check_cancelled(cancel)?;

    let mut decoder = JpegFormat::open_decoder(path)?;
    decoder
        .read_info()
        .map_err(|e| PicaError::decode(path, e))?;
    let info = decoder
        .info()
        .ok_or_else(|| PicaError::decode(path, "JPEG header contains no frame"))?;
    // `info()` reports the *output* size once `scale` has run, so capture the
    // original dimensions first.
    let (source_width, source_height) = (u32::from(info.width), u32::from(info.height));
    check_size(source_width, source_height, MAX_SOURCE_PIXELS)?;

    let (out_w, out_h) = match target {
        DecodeTarget::Full => (info.width, info.height),
        _ => {
            // The target is defined on the image as displayed; EXIF
            // orientations 5–8 swap the stored axes.
            let (width, height) = if (5..=8).contains(&exif.orientation) {
                (source_height, source_width)
            } else {
                (source_width, source_height)
            };
            let edge = target
                .long_edge_for(width, height)
                .clamp(1, u16::MAX as u32) as u16;
            // `scale` performs a DCT-domain shrink: it picks the smallest of
            // 1/8, 1/4, 1/2 and 1 that reaches `edge` on either axis.
            decoder
                .scale(edge, edge)
                .map_err(|e| PicaError::decode(path, e))?
        }
    };

    if out_w == 0 || out_h == 0 {
        return Err(PicaError::decode(path, "decoded JPEG has a zero dimension"));
    }
    check_size(u32::from(out_w), u32::from(out_h), MAX_DECODE_PIXELS)?;

    check_cancelled(cancel)?;
    let raw = decoder.decode().map_err(|e| PicaError::decode(path, e))?;
    check_cancelled(cancel)?;

    let info = decoder
        .info()
        .ok_or_else(|| PicaError::decode(path, "JPEG header contains no frame"))?;
    let image = pixels_to_rgba(&raw, out_w, out_h, info.pixel_format, path)?;
    let icc = decoder.icc_profile();

    super::finish_frame(
        image,
        &exif,
        icc.as_deref(),
        false,
        cancel,
        source_width,
        source_height,
    )
}

fn check_size(width: u32, height: u32, limit: u64) -> Result<()> {
    let pixels = u64::from(width) * u64::from(height);
    if pixels > limit {
        return Err(PicaError::Invalid(format!(
            "refusing to decode {width}x{height} ({pixels} px, limit {limit})"
        )));
    }
    Ok(())
}

/// Cheap header-only dimensions of the main image, used to keep preview
/// geometry/zoom anchored to the real image size.
fn header_dimensions(path: &Path) -> Result<Option<(u32, u32)>> {
    let mut decoder = JpegFormat::open_decoder(path)?;
    if decoder.read_info().is_err() {
        return Ok(None);
    }
    Ok(decoder
        .info()
        .map(|info| (u32::from(info.width), u32::from(info.height))))
}

fn decode_thumbnail(
    jpeg: &[u8],
    orientation: u16,
    source_dimensions: Option<(u32, u32)>,
    cancel: &AtomicBool,
) -> Result<Option<DecodedFrame>> {
    check_cancelled(cancel)?;
    let mut decoder = Decoder::new(Cursor::new(jpeg));
    if decoder.read_info().is_err() {
        return Ok(None);
    }
    let Some(info) = decoder.info() else {
        return Ok(None);
    };
    let pixels = u64::from(info.width) * u64::from(info.height);
    if pixels == 0 || pixels > MAX_THUMB_PIXELS {
        return Ok(None);
    }

    check_cancelled(cancel)?;
    let raw = match decoder.decode() {
        Ok(raw) => raw,
        Err(_) => return Ok(None),
    };
    check_cancelled(cancel)?;

    let image = pixels_to_rgba(
        &raw,
        info.width,
        info.height,
        info.pixel_format,
        Path::new("<exif thumbnail>"),
    )?;
    // Thumbnails are normally sRGB. Honour their own ICC profile if present, but
    // never fall back to the primary image's profile: the thumbnail may have
    // been rendered into a different space by the camera.
    let icc = decoder.icc_profile();
    let mut image = image.oriented(orientation);
    let icc_applied = crate::color::normalize_to_srgb(&mut image, icc.as_deref(), cancel)?;
    let (width, height) = image.dimensions();
    let (source_width, source_height) =
        source_dimensions.unwrap_or((u32::from(info.width), u32::from(info.height)));

    Ok(Some(DecodedFrame {
        width,
        height,
        pixels_rgba8: image.into_rgba8(),
        is_preview: true,
        orientation,
        icc_applied,
        source_width,
        source_height,
    }))
}

fn pixels_to_rgba(
    raw: &[u8],
    width: u16,
    height: u16,
    format: PixelFormat,
    path: &Path,
) -> Result<ImageBuf> {
    let w = u32::from(width);
    let h = u32::from(height);
    let expected_px = w as usize * h as usize;

    match format {
        PixelFormat::RGB24 => {
            if raw.len() != expected_px * 3 {
                return Err(size_mismatch(path, raw.len(), expected_px * 3));
            }
            ImageBuf::from_rgb8(w, h, raw)
        }
        PixelFormat::L8 => {
            if raw.len() != expected_px {
                return Err(size_mismatch(path, raw.len(), expected_px));
            }
            ImageBuf::from_luma8(w, h, raw)
        }
        PixelFormat::L16 => {
            // `jpeg-decoder` emits native-endian u16 samples; keep the high byte.
            if raw.len() != expected_px * 2 {
                return Err(size_mismatch(path, raw.len(), expected_px * 2));
            }
            let luma: Vec<u8> = raw
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| (u16::from_ne_bytes(*c) >> 8) as u8)
                .collect();
            ImageBuf::from_luma8(w, h, &luma)
        }
        PixelFormat::CMYK32 => {
            if raw.len() != expected_px * 4 {
                return Err(size_mismatch(path, raw.len(), expected_px * 4));
            }
            // `jpeg-decoder` inverts Adobe CMYK so 255 means no ink. Approximate
            // conversion: R = C'*K'/255 (same for G/B). Not colour-managed, but
            // CMYK JPEGs are rare and this beats refusing to display them.
            let mut rgba = Vec::with_capacity(expected_px * 4);
            for px in raw.as_chunks::<4>().0 {
                let c = u16::from(px[0]);
                let m = u16::from(px[1]);
                let y = u16::from(px[2]);
                let k = u16::from(px[3]);
                rgba.push((c * k / 255) as u8);
                rgba.push((m * k / 255) as u8);
                rgba.push((y * k / 255) as u8);
                rgba.push(255);
            }
            ImageBuf::from_rgba8(w, h, rgba)
        }
    }
}

fn size_mismatch(path: &Path, actual: usize, expected: usize) -> PicaError {
    PicaError::decode(path, format!("decoded {actual} bytes, expected {expected}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_support() {
        let jpeg = JpegFormat;
        assert!(jpeg.supports("jpg"));
        assert!(jpeg.supports("jpeg"));
        assert!(jpeg.supports("jfif"));
        assert!(!jpeg.supports("png"));
        assert_eq!(jpeg.name(), "JPEG");
    }
}

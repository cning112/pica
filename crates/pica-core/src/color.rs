//! Colour management: convert embedded ICC profiles into the sRGB working
//! space on the CPU, before upload.
//!
//! The GPU then samples `Rgba8UnormSrgb` textures, which hardware-decodes the
//! sRGB transfer function, so every shader calculation happens in linear light.

use std::sync::atomic::{AtomicBool, Ordering};

use rayon::prelude::*;

use crate::error::{PicaError, Result};
use crate::image_buf::ImageBuf;

/// A prepared ICC → sRGB transform for RGBA8 pixels.
pub struct SrgbTransform {
    transform: qcms::Transform,
}

impl SrgbTransform {
    /// Builds a transform from an embedded ICC profile. Returns `None` for
    /// malformed profiles or unsupported colour spaces; colour management is
    /// best-effort and must never fail a decode.
    pub fn from_icc(icc: &[u8]) -> Option<Self> {
        if icc.len() < 128 || icc.len() > 16 * 1024 * 1024 {
            return None;
        }
        let source = qcms::Profile::new_from_slice(icc, false)?;
        // Already sRGB: running a transform would only cost time and may round
        // pixel values through a matrix unnecessarily.
        if source.is_sRGB() {
            return None;
        }
        let srgb = qcms::Profile::new_sRGB();
        let transform = qcms::Transform::new(
            &source,
            &srgb,
            qcms::DataType::RGBA8,
            qcms::Intent::Perceptual,
        )?;
        Some(Self { transform })
    }

    /// Applies the transform to chunks of rows in parallel (ADR-0005), checking
    /// cancellation before each. Colour conversion of a 100 MP image is not
    /// instantaneous, so it participates in the same abort protocol as decoding.
    pub fn apply(&self, image: &mut ImageBuf, cancel: &AtomicBool) -> Result<()> {
        const CHUNK_ROWS: u32 = 64;
        let stride = image.stride();
        if stride == 0 {
            return Ok(());
        }
        let rows_per_chunk = CHUNK_ROWS.min(image.height());
        let bytes_per_chunk = rows_per_chunk as usize * stride;
        let pixels = image.rgba8_mut();

        pixels
            .par_chunks_mut(bytes_per_chunk)
            .try_for_each(|chunk| {
                if cancel.load(Ordering::Relaxed) {
                    return Err(PicaError::Cancelled);
                }
                self.transform.apply(chunk);
                Ok(())
            })
    }
}

/// Converts `image` into sRGB if `icc` is present and usable.
///
/// Returns `true` when a transform was actually applied. Missing profiles are
/// already treated as sRGB (the overwhelmingly common case).
pub fn normalize_to_srgb(
    image: &mut ImageBuf,
    icc: Option<&[u8]>,
    cancel: &AtomicBool,
) -> Result<bool> {
    let Some(icc) = icc else {
        return Ok(false);
    };
    let Some(transform) = SrgbTransform::from_icc(icc) else {
        tracing::debug!("ignoring unusable embedded ICC profile");
        return Ok(false);
    };
    transform.apply(image, cancel)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn garbage_profile_is_ignored() {
        assert!(SrgbTransform::from_icc(b"definitely not an ICC profile").is_none());
        assert!(SrgbTransform::from_icc(&[]).is_none());
    }

    #[test]
    fn missing_profile_is_a_noop() {
        let mut img = ImageBuf::from_rgba8(2, 2, vec![10; 16]).unwrap();
        assert!(!normalize_to_srgb(&mut img, None, &AtomicBool::new(false)).unwrap());
        assert_eq!(img.rgba8(), &[10; 16]);
    }
}

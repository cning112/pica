//! A tightly packed RGBA8 image buffer plus EXIF orientation normalization.
//!
//! Pica keeps decoded pixels in a single canonical layout (8-bit RGBA, straight
//! alpha, row-major) so every later stage — colour management, GPU upload,
//! thumbnail encoding — only has one representation to understand.

use rayon::prelude::*;

use crate::error::{PicaError, Result};

pub const CHANNELS: usize = 4;
/// Pixels handed to a thread at a time by the per-pixel stages (ADR-0005).
const PARALLEL_PIXELS: usize = 64 * 1024;
/// Edge of the square tiles `oriented` works in.
const TILE: usize = 64;

/// A decoded, tightly packed RGBA8 image.
#[derive(Clone, PartialEq, Eq)]
pub struct ImageBuf {
    width: u32,
    height: u32,
    /// `width * height * 4` bytes.
    rgba8: Vec<u8>,
}

impl std::fmt::Debug for ImageBuf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImageBuf")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("bytes", &self.rgba8.len())
            .finish()
    }
}

impl ImageBuf {
    /// Builds a buffer from packed RGBA8 bytes.
    pub fn from_rgba8(width: u32, height: u32, rgba8: Vec<u8>) -> Result<Self> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(CHANNELS))
            .ok_or_else(|| {
                PicaError::Invalid(format!("image dimensions overflow: {width}x{height}"))
            })?;
        if rgba8.len() != expected {
            return Err(PicaError::Invalid(format!(
                "pixel buffer is {} bytes, expected {expected} for {width}x{height} RGBA8",
                rgba8.len()
            )));
        }
        if width == 0 || height == 0 {
            return Err(PicaError::Invalid("image has a zero dimension".into()));
        }
        Ok(Self {
            width,
            height,
            rgba8,
        })
    }

    /// Builds a buffer from RGB8 bytes (alpha is set to opaque).
    pub fn from_rgb8(width: u32, height: u32, rgb8: &[u8]) -> Result<Self> {
        let px = (width as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| PicaError::Invalid("image dimensions overflow".into()))?;
        if rgb8.len() != px * 3 {
            return Err(PicaError::Invalid(format!(
                "RGB buffer is {} bytes, expected {} for {width}x{height}",
                rgb8.len(),
                px * 3
            )));
        }
        let mut rgba8 = vec![255u8; px * 4];
        rgba8
            .par_chunks_mut(PARALLEL_PIXELS * 4)
            .zip(rgb8.par_chunks(PARALLEL_PIXELS * 3))
            .for_each(|(out, input)| {
                let out = out.as_chunks_mut::<4>().0;
                for (to, from) in out.iter_mut().zip(input.as_chunks::<3>().0) {
                    to[..3].copy_from_slice(from);
                }
            });
        Self::from_rgba8(width, height, rgba8)
    }

    /// Builds a buffer from 8-bit grayscale samples (replicated across RGB).
    pub fn from_luma8(width: u32, height: u32, luma: &[u8]) -> Result<Self> {
        let px = (width as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| PicaError::Invalid("image dimensions overflow".into()))?;
        if luma.len() != px {
            return Err(PicaError::Invalid(format!(
                "luma buffer is {} bytes, expected {px} for {width}x{height}",
                luma.len()
            )));
        }
        let mut rgba8 = Vec::with_capacity(px * 4);
        for &v in luma {
            rgba8.extend_from_slice(&[v, v, v, 255]);
        }
        Self::from_rgba8(width, height, rgba8)
    }

    #[inline]
    pub fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    pub fn height(&self) -> u32 {
        self.height
    }

    #[inline]
    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    #[inline]
    pub fn stride(&self) -> usize {
        self.width as usize * CHANNELS
    }

    #[inline]
    pub fn rgba8(&self) -> &[u8] {
        &self.rgba8
    }

    /// Returns the mutable pixel slice, for colour transforms in place.
    #[inline]
    pub fn rgba8_mut(&mut self) -> &mut [u8] {
        &mut self.rgba8
    }

    #[inline]
    pub fn byte_len(&self) -> usize {
        self.rgba8.len()
    }

    #[inline]
    pub fn pixel_count(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }

    pub fn into_rgba8(self) -> Vec<u8> {
        self.rgba8
    }

    #[inline]
    fn pixel(&self, x: u32, y: u32) -> [u8; CHANNELS] {
        let offset = (y as usize * self.width as usize + x as usize) * CHANNELS;
        let mut px = [0u8; CHANNELS];
        px.copy_from_slice(&self.rgba8[offset..offset + CHANNELS]);
        px
    }

    /// Applies an EXIF orientation (1..=8) and returns the normalized image.
    ///
    /// Orientation values follow EXIF 2.32 §4.6.4. Unrecognised values (0, 9+)
    /// are treated as `1` (no transform) rather than failing the whole decode.
    pub fn oriented(self, orientation: u16) -> Self {
        if !(2..=8).contains(&orientation) {
            return self;
        }

        let (src_w, src_h) = self.dimensions();
        let (dst_w, dst_h) = if matches!(orientation, 5..=8) {
            (src_h, src_w)
        } else {
            (src_w, src_h)
        };

        let src = &self.rgba8;
        let mut out = vec![0u8; src.len()];
        let row_bytes = dst_w as usize * CHANNELS;
        // Bands of rows run in parallel; within a band the work goes tile by
        // tile, so quarter turns (which read the source column-wise) stay in
        // cache.
        out.par_chunks_mut(row_bytes.max(1) * TILE)
            .enumerate()
            .for_each(|(band, rows)| {
                let top = (band * TILE) as u32;
                for left in (0..dst_w).step_by(TILE) {
                    let right = dst_w.min(left + TILE as u32);
                    for (offset, row) in rows.chunks_exact_mut(row_bytes).enumerate() {
                        let y = top + offset as u32;
                        for x in left..right {
                            let (sx, sy) = match orientation {
                                2 => (src_w - 1 - x, y),             // mirror horizontal
                                3 => (src_w - 1 - x, src_h - 1 - y), // rotate 180
                                4 => (x, src_h - 1 - y),             // mirror vertical
                                5 => (y, x),                         // transpose
                                6 => (y, src_h - 1 - x),             // rotate 90° CW
                                7 => (src_w - 1 - y, src_h - 1 - x), // transverse
                                8 => (src_w - 1 - y, x),             // rotate 90° CCW
                                _ => unreachable!("orientation filtered above"),
                            };
                            let from = (sy as usize * src_w as usize + sx as usize) * CHANNELS;
                            let to = x as usize * CHANNELS;
                            row[to..to + CHANNELS].copy_from_slice(&src[from..from + CHANNELS]);
                        }
                    }
                }
            });

        Self {
            width: dst_w,
            height: dst_h,
            rgba8: out,
        }
    }

    /// The `width` × `height` region starting at `(x, y)`, clipped to the image.
    pub fn cropped(self, x: u32, y: u32, width: u32, height: u32) -> Self {
        let (src_w, src_h) = self.dimensions();
        let x = x.min(src_w);
        let y = y.min(src_h);
        let (width, height) = (width.min(src_w - x), height.min(src_h - y));
        if (width, height) == (src_w, src_h) {
            return self;
        }
        let stride = self.stride();
        let row_bytes = width as usize * CHANNELS;
        let mut out = Vec::with_capacity(row_bytes * height as usize);
        for row in y..y + height {
            let from = row as usize * stride + x as usize * CHANNELS;
            out.extend_from_slice(&self.rgba8[from..from + row_bytes]);
        }
        Self {
            width,
            height,
            rgba8: out,
        }
    }

    /// Shrinks by a whole factor, averaging each `factor` × `factor` block (less
    /// at the right and bottom edges). The result is `ceil(side / factor)` on
    /// each side. Colour is weighted by alpha, so hidden colour under
    /// transparent pixels does not bleed in.
    pub fn reduced(self, factor: u32) -> Self {
        if factor <= 1 {
            return self;
        }
        let (src_w, src_h) = self.dimensions();
        let (dst_w, dst_h) = (src_w.div_ceil(factor), src_h.div_ceil(factor));
        let src = &self.rgba8;
        let mut out = vec![0u8; dst_w as usize * dst_h as usize * CHANNELS];
        out.par_chunks_mut((dst_w as usize * CHANNELS).max(1))
            .enumerate()
            .for_each(|(row, pixels)| {
                let top = row as u32 * factor;
                for (column, pixel) in pixels.as_chunks_mut::<CHANNELS>().0.iter_mut().enumerate() {
                    let left = column as u32 * factor;
                    let (mut colour, mut alpha, mut count) = ([0u32; 3], 0u32, 0u32);
                    for y in top..src_h.min(top + factor) {
                        for x in left..src_w.min(left + factor) {
                            let at = (y as usize * src_w as usize + x as usize) * CHANNELS;
                            let a = u32::from(src[at + 3]);
                            for (sum, value) in colour.iter_mut().zip(&src[at..at + 3]) {
                                *sum += u32::from(*value) * a;
                            }
                            alpha += a;
                            count += 1;
                        }
                    }
                    // A fully transparent block has no colour to keep.
                    for (to, sum) in pixel.iter_mut().zip(colour) {
                        *to = (sum + alpha / 2).checked_div(alpha).unwrap_or(0) as u8;
                    }
                    pixel[3] = ((alpha + count / 2) / count.max(1)) as u8;
                }
            });

        Self {
            width: dst_w,
            height: dst_h,
            rgba8: out,
        }
    }

    /// Rotates by whole 90° steps (positive = clockwise) without touching EXIF.
    /// Used by the editor's non-destructive rotation control.
    pub fn rotated_quarters(self, quarters: i32) -> Self {
        match quarters.rem_euclid(4) {
            1 => self.oriented(6),
            2 => self.oriented(3),
            3 => self.oriented(8),
            _ => self,
        }
    }

    /// Bilinear downscale to fit within `max_dim` on the longer edge. Returns the
    /// input unchanged when it already fits. Intended for gallery thumbnails.
    pub fn downscaled_to_fit(self, max_dim: u32) -> Self {
        let (w, h) = self.dimensions();
        if max_dim == 0 || (w <= max_dim && h <= max_dim) {
            return self;
        }
        let scale = max_dim as f32 / w.max(h) as f32;
        let dst_w = ((w as f32 * scale).round() as u32).max(1);
        let dst_h = ((h as f32 * scale).round() as u32).max(1);
        self.resize_bilinear(dst_w, dst_h)
    }

    /// Bilinear resample to exact dimensions.
    pub fn resize_bilinear(self, dst_w: u32, dst_h: u32) -> Self {
        let (src_w, src_h) = self.dimensions();
        let dst_w = dst_w.max(1);
        let dst_h = dst_h.max(1);
        if (dst_w, dst_h) == (src_w, src_h) {
            return self;
        }

        let mut out = vec![0u8; dst_w as usize * dst_h as usize * CHANNELS];
        let x_ratio = src_w as f32 / dst_w as f32;
        let y_ratio = src_h as f32 / dst_h as f32;

        for dy in 0..dst_h {
            let sy = ((dy as f32 + 0.5) * y_ratio - 0.5).max(0.0);
            let y0 = sy.floor() as u32;
            let y1 = (y0 + 1).min(src_h - 1);
            let fy = sy - y0 as f32;

            for dx in 0..dst_w {
                let sx = ((dx as f32 + 0.5) * x_ratio - 0.5).max(0.0);
                let x0 = sx.floor() as u32;
                let x1 = (x0 + 1).min(src_w - 1);
                let fx = sx - x0 as f32;

                let p00 = self.pixel(x0, y0);
                let p10 = self.pixel(x1, y0);
                let p01 = self.pixel(x0, y1);
                let p11 = self.pixel(x1, y1);
                let dst = (dy as usize * dst_w as usize + dx as usize) * CHANNELS;
                for c in 0..CHANNELS {
                    let top = p00[c] as f32 * (1.0 - fx) + p10[c] as f32 * fx;
                    let bottom = p01[c] as f32 * (1.0 - fx) + p11[c] as f32 * fx;
                    let value = top * (1.0 - fy) + bottom * fy;
                    out[dst + c] = value.round().clamp(0.0, 255.0) as u8;
                }
            }
        }

        Self {
            width: dst_w,
            height: dst_h,
            rgba8: out,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2x3 source where every pixel is uniquely identifiable by its red channel.
    fn marker_image() -> ImageBuf {
        let width = 2u32;
        let height = 3u32;
        let mut data = Vec::new();
        for y in 0..height {
            for x in 0..width {
                data.extend_from_slice(&[(y * width + x) as u8, 0, 0, 255]);
            }
        }
        ImageBuf::from_rgba8(width, height, data).unwrap()
    }

    fn reds(img: &ImageBuf) -> Vec<u8> {
        img.rgba8()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| p[0])
            .collect()
    }

    #[test]
    fn orientation_one_is_identity() {
        let img = marker_image();
        assert_eq!(img.clone().oriented(1).dimensions(), (2, 3));
        assert_eq!(reds(&img.oriented(1)), vec![0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn orientation_two_mirrors_horizontally() {
        // 0 1      1 0
        // 2 3  ->  3 2
        // 4 5      5 4
        assert_eq!(reds(&marker_image().oriented(2)), vec![1, 0, 3, 2, 5, 4]);
    }

    #[test]
    fn orientation_three_rotates_180() {
        assert_eq!(reds(&marker_image().oriented(3)), vec![5, 4, 3, 2, 1, 0]);
    }

    #[test]
    fn orientation_four_mirrors_vertically() {
        assert_eq!(reds(&marker_image().oriented(4)), vec![4, 5, 2, 3, 0, 1]);
    }

    #[test]
    fn orientation_six_rotates_clockwise_and_swaps_dimensions() {
        // 0 1      4 2 0
        // 2 3  ->  5 3 1
        // 4 5
        let out = marker_image().oriented(6);
        assert_eq!(out.dimensions(), (3, 2));
        assert_eq!(reds(&out), vec![4, 2, 0, 5, 3, 1]);
    }

    #[test]
    fn orientation_eight_rotates_counter_clockwise() {
        // 0 1      1 3 5
        // 2 3  ->  0 2 4
        // 4 5
        let out = marker_image().oriented(8);
        assert_eq!(out.dimensions(), (3, 2));
        assert_eq!(reds(&out), vec![1, 3, 5, 0, 2, 4]);
    }

    #[test]
    fn orientation_five_is_transpose() {
        let out = marker_image().oriented(5);
        assert_eq!(out.dimensions(), (3, 2));
        assert_eq!(reds(&out), vec![0, 2, 4, 1, 3, 5]);
    }

    #[test]
    fn orientation_seven_is_anti_transpose() {
        let out = marker_image().oriented(7);
        assert_eq!(out.dimensions(), (3, 2));
        assert_eq!(reds(&out), vec![5, 3, 1, 4, 2, 0]);
    }

    /// A source whose every pixel encodes its own coordinates.
    fn coordinate_image(width: u32, height: u32) -> ImageBuf {
        let data = (0..height)
            .flat_map(|y| {
                (0..width).flat_map(move |x| {
                    [x as u8, y as u8, (x >> 8) as u8 | (y >> 8 << 4) as u8, 255]
                })
            })
            .collect();
        ImageBuf::from_rgba8(width, height, data).unwrap()
    }

    #[test]
    fn large_images_are_oriented_correctly_across_tiles_and_threads() {
        // Neither side is a multiple of the tile size.
        let (w, h) = (517u32, 389u32);
        let source = coordinate_image(w, h);
        for orientation in 2..=8u16 {
            let out = source.clone().oriented(orientation);
            let (dw, dh) = out.dimensions();
            assert_eq!((dw, dh), if orientation >= 5 { (h, w) } else { (w, h) });
            for y in 0..dh {
                for x in 0..dw {
                    let from = match orientation {
                        2 => (w - 1 - x, y),
                        3 => (w - 1 - x, h - 1 - y),
                        4 => (x, h - 1 - y),
                        5 => (y, x),
                        6 => (y, h - 1 - x),
                        7 => (w - 1 - y, h - 1 - x),
                        _ => (w - 1 - y, x),
                    };
                    assert_eq!(
                        out.pixel(x, y),
                        source.pixel(from.0, from.1),
                        "orientation {orientation} at {x},{y}"
                    );
                }
            }
        }
    }

    #[test]
    fn large_rgb_buffers_expand_to_opaque_rgba() {
        let (w, h) = (700u32, 301u32);
        let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i % 251) as u8).collect();
        let image = ImageBuf::from_rgb8(w, h, &rgb).unwrap();
        for (rgba, rgb) in image
            .rgba8()
            .as_chunks::<4>()
            .0
            .iter()
            .zip(rgb.as_chunks::<3>().0)
        {
            assert_eq!(rgba, &[rgb[0], rgb[1], rgb[2], 255]);
        }
    }

    #[test]
    fn invalid_orientation_is_identity() {
        assert_eq!(reds(&marker_image().oriented(0)), vec![0, 1, 2, 3, 4, 5]);
        assert_eq!(reds(&marker_image().oriented(42)), vec![0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn rotated_quarters_cycles() {
        let img = marker_image();
        assert_eq!(img.clone().rotated_quarters(0).dimensions(), (2, 3));
        assert_eq!(img.clone().rotated_quarters(1).dimensions(), (3, 2));
        assert_eq!(img.clone().rotated_quarters(4).dimensions(), (2, 3));
        assert_eq!(img.clone().rotated_quarters(-1).dimensions(), (3, 2));
    }

    #[test]
    fn downscale_preserves_aspect_within_bounds() {
        let buf = vec![128u8; 100 * 50 * 4];
        let img = ImageBuf::from_rgba8(100, 50, buf).unwrap();
        let out = img.downscaled_to_fit(25);
        assert_eq!(out.dimensions(), (25, 13));
        assert_eq!(out.rgba8().len(), 25 * 13 * 4);
    }

    #[test]
    fn rejects_mismatched_buffers() {
        assert!(ImageBuf::from_rgba8(2, 2, vec![0; 15]).is_err());
        assert!(ImageBuf::from_rgba8(0, 2, vec![]).is_err());
    }
}

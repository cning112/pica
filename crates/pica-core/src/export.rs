//! Writes a copy of a photo with its edits applied (ADR-0009).
//!
//! The pixel maths here must match the image shader: crop, then rotate, then
//! exposure and contrast in linear light. The GPU self-test compares the two.

use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{Cursor, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder};
use rayon::prelude::*;

use crate::description;
use crate::error::{check_cancelled, PicaError, Result};
use crate::formats::{extension_of, require_decoder, DecodedFrame, DecoderRegistry};
use crate::image_buf::ImageBuf;
use crate::metadata::{build_app1_segment, exif_for_export, read_exif_payload};
use crate::photo::LibraryItem;
use crate::protect::check_writable_beside;
use crate::sidecar::EditStack;

pub const JPEG_QUALITY: u8 = 92;
/// Numbered names tried before giving up.
const MAX_COPIES: u32 = 1000;

/// Writes `source` with `edits` applied to a new file next to it and returns
/// that file's path. Existing files are never replaced.
pub fn export(
    registry: &DecoderRegistry,
    source: &Path,
    edits: &EditStack,
    cancel: &AtomicBool,
) -> Result<PathBuf> {
    check_writable_beside(source)?;
    let frame = require_decoder(registry, source)?.decode_full(source, cancel)?;
    // Photographs are written as JPEG; everything else keeps every pixel.
    let jpeg = matches!(
        extension_of(source).as_deref(),
        Some("jpg" | "jpeg" | "jpe" | "jfif" | "heic" | "heif")
    );
    let (exif, description) = if jpeg {
        (
            read_exif_payload(source)?,
            description::from_jpeg_file(source)?,
        )
    } else {
        (None, Vec::new())
    };
    let bytes = render(frame, edits, jpeg, exif, &description, cancel)?;
    let folder = source.parent().unwrap_or(Path::new(""));
    let stem = source.file_stem().unwrap_or_default();
    write_new(folder, stem, if jpeg { "jpg" } else { "png" }, &bytes)
}

/// Writes a library picture with `edits` applied into `folder`, creating it if
/// need be. Existing files are never replaced.
pub fn export_from_library(
    registry: &DecoderRegistry,
    item: &LibraryItem,
    edits: &EditStack,
    folder: &Path,
    cancel: &AtomicBool,
) -> Result<PathBuf> {
    let library = registry
        .library()
        .ok_or_else(|| PicaError::Library("there is no photo library".to_string()))?;
    let original = library.original(item, cancel)?;
    let bytes = render(
        original.frame,
        edits,
        true,
        original.exif,
        &original.description,
        cancel,
    )?;
    // A name from the library must stay a single file name.
    let stem = original.file_stem.replace(['/', '\\', ':'], "-");
    // Before anything is created, folders included.
    check_writable_beside(&folder.join(&stem))?;
    fs::create_dir_all(folder).map_err(|e| PicaError::io(folder, e))?;
    write_new(folder, stem.as_ref(), "jpg", &bytes)
}

/// The bytes of the edited copy.
fn render(
    frame: DecodedFrame,
    edits: &EditStack,
    jpeg: bool,
    exif: Option<Vec<u8>>,
    description: &[Vec<u8>],
    cancel: &AtomicBool,
) -> Result<Vec<u8>> {
    let image = ImageBuf::from_rgba8(frame.width, frame.height, frame.pixels_rgba8)?;
    let image = bake(image, edits);
    check_cancelled(cancel)?;
    let bytes = if jpeg {
        let exif =
            exif.and_then(|tiff| exif_for_export(&tiff, image.dimensions(), !edits.crop.is_full()));
        encode_jpeg(&image, exif.as_deref(), description)?
    } else {
        encode_png(&image)?
    };
    check_cancelled(cancel)?;
    Ok(bytes)
}

/// Applies the edit stack to a display-oriented sRGB image.
pub fn bake(image: ImageBuf, edits: &EditStack) -> ImageBuf {
    let mut edits = edits.clone();
    edits.normalize();

    let mut image = if edits.crop.is_full() {
        image
    } else {
        let (width, height) = image.dimensions();
        let span = |start: f32, length: f32, side: u32| {
            let from = ((start * side as f32).round() as u32).min(side - 1);
            let to = (((start + length) * side as f32).round() as u32).clamp(from + 1, side);
            (from, to - from)
        };
        let (x, w) = span(edits.crop.x, edits.crop.width, width);
        let (y, h) = span(edits.crop.y, edits.crop.height, height);
        image.cropped(x, y, w, h)
    }
    .rotated_quarters(edits.rotation_quarters);

    if edits.exposure_ev.abs() >= 1e-4 || (edits.contrast - 1.0).abs() >= 1e-4 {
        let table = tone_table(edits.exposure_ev, edits.contrast);
        image
            .rgba8_mut()
            .par_chunks_mut(256 * 1024)
            .for_each(|chunk| {
                for pixel in chunk.as_chunks_mut::<4>().0 {
                    for value in &mut pixel[..3] {
                        *value = table[usize::from(*value)];
                    }
                }
            });
    }
    image
}

/// Stored sRGB value → stored sRGB value after exposure, then contrast around
/// 18 % grey, both in linear light.
fn tone_table(exposure_ev: f32, contrast: f32) -> [u8; 256] {
    std::array::from_fn(|value| {
        let stored = value as f32 / 255.0;
        let linear = if stored <= 0.04045 {
            stored / 12.92
        } else {
            ((stored + 0.055) / 1.055).powf(2.4)
        };
        let adjusted = ((linear * exposure_ev.exp2() - 0.18) * contrast + 0.18).clamp(0.0, 1.0);
        let encoded = if adjusted <= 0.003_130_8 {
            adjusted * 12.92
        } else {
            1.055 * adjusted.powf(1.0 / 2.4) - 0.055
        };
        (encoded * 255.0).round() as u8
    })
}

fn encode_jpeg(image: &ImageBuf, exif: Option<&[u8]>, description: &[Vec<u8>]) -> Result<Vec<u8>> {
    let (width, height) = image.dimensions();
    let rgb: Vec<u8> = image
        .rgba8()
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
        .collect();
    let mut out = Cursor::new(Vec::new());
    JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY)
        .write_image(&rgb, width, height, ExtendedColorType::Rgb8)
        .map_err(|e| PicaError::Invalid(format!("could not encode JPEG: {e}")))?;
    let mut out = out.into_inner();
    // Directly after the start-of-image marker, EXIF first, as it belongs.
    let mut header = exif.map(build_app1_segment).unwrap_or_default();
    description
        .iter()
        .for_each(|segment| header.extend_from_slice(segment));
    out.splice(2..2, header);
    Ok(out)
}

fn encode_png(image: &ImageBuf) -> Result<Vec<u8>> {
    let (width, height) = image.dimensions();
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(image.rgba8(), width, height, ExtendedColorType::Rgba8)
        .map_err(|e| PicaError::Invalid(format!("could not encode PNG: {e}")))?;
    Ok(out)
}

/// Claims an unused `stem-edited[-n].ext` in `folder`, then fills it
/// atomically.
fn write_new(folder: &Path, stem: &OsStr, extension: &str, bytes: &[u8]) -> Result<PathBuf> {
    let mut base = stem.to_os_string();
    base.push("-edited");
    for copy in 1..=MAX_COPIES {
        let mut name = base.clone();
        if copy > 1 {
            name.push(format!("-{copy}"));
        }
        name.push(format!(".{extension}"));
        let target = folder.join(name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
        {
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(PicaError::io(&target, error)),
        }

        let temporary = target.with_extension(format!("{extension}.part"));
        let written = (|| -> std::io::Result<()> {
            let mut file = fs::File::create(&temporary)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temporary, &target)
        })();
        return match written {
            Ok(()) => Ok(target),
            Err(error) => {
                let _ = fs::remove_file(&temporary);
                let _ = fs::remove_file(&target);
                Err(PicaError::io(&target, error))
            }
        };
    }
    Err(PicaError::Invalid(format!(
        "{} already has {MAX_COPIES} edited copies",
        stem.to_string_lossy()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sidecar::CropRect;

    /// 4×2 with the column in red and the row in green.
    fn grid() -> ImageBuf {
        let data = (0..2u8)
            .flat_map(|y| (0..4u8).flat_map(move |x| [x, y, 0, 255]))
            .collect();
        ImageBuf::from_rgba8(4, 2, data).unwrap()
    }

    fn positions(image: &ImageBuf) -> Vec<(u8, u8)> {
        image
            .rgba8()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| (p[0], p[1]))
            .collect()
    }

    #[test]
    fn identity_edits_change_nothing() {
        assert_eq!(bake(grid(), &EditStack::default()).rgba8(), grid().rgba8());
    }

    #[test]
    fn crops_then_rotates_clockwise() {
        let edits = EditStack {
            crop: CropRect {
                x: 0.5,
                y: 0.0,
                width: 0.5,
                height: 1.0,
            },
            rotation_quarters: 1,
            ..Default::default()
        };
        let out = bake(grid(), &edits);
        assert_eq!(out.dimensions(), (2, 2));
        // Columns 2–3 of the source, turned a quarter clockwise.
        assert_eq!(positions(&out), [(2, 1), (2, 0), (3, 1), (3, 0)]);
    }

    #[test]
    fn a_sliver_crop_keeps_at_least_one_pixel() {
        let edits = EditStack {
            crop: CropRect {
                x: 0.999,
                y: 0.999,
                width: 0.001,
                height: 0.001,
            },
            ..Default::default()
        };
        assert_eq!(bake(grid(), &edits).dimensions(), (1, 1));
    }

    #[test]
    fn exposure_doubles_linear_light() {
        let table = tone_table(1.0, 1.0);
        // sRGB 100 is 0.127 linear; doubled, 0.254 encodes back to 138.
        assert_eq!(table[100], 138);
        assert_eq!(table[0], 0);
        assert_eq!(table[255], 255);
    }

    #[test]
    fn contrast_pivots_on_middle_grey() {
        // 18 % linear grey is stored as about 118.
        let table = tone_table(0.0, 2.0);
        assert!((117..=119).contains(&table[118]));
        assert!(table[60] < 60);
        assert!(table[180] > 180);
    }
}

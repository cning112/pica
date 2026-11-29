//! Screen-size JPEG through ImageIO keeps what the app relies on.

#![cfg(target_os = "macos")]

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use image::{ImageFormat, Rgb, RgbImage};
use pica_apple::SystemJpegFormat;
use pica_core::formats::FormatDecoder;
use pica_core::metadata::{build_app1_segment, build_tiff};
use pica_core::{DecodeTarget, EditStack, FitSpec};

/// A 400×200 JPEG, left half red and right half blue, with an orientation.
fn write(dir: &std::path::Path, orientation: u16) -> PathBuf {
    let image = RgbImage::from_fn(400, 200, |x, _| {
        if x < 200 {
            Rgb([220, 20, 20])
        } else {
            Rgb([20, 20, 220])
        }
    });
    let mut bytes = Cursor::new(Vec::new());
    image.write_to(&mut bytes, ImageFormat::Jpeg).unwrap();
    let mut bytes = bytes.into_inner();
    bytes.splice(2..2, build_app1_segment(&build_tiff(orientation, None)));
    let path = dir.join(format!("o{orientation}.jpg"));
    std::fs::write(&path, bytes).unwrap();
    path
}

fn screen(width: u32, height: u32) -> DecodeTarget {
    DecodeTarget::Fit(FitSpec::new(width, height, &EditStack::default()))
}

#[test]
fn a_screen_size_decode_is_upright_and_the_size_of_the_screen() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), 6);
    let idle = AtomicBool::new(false);

    let frame = SystemJpegFormat
        .decode_scaled(&path, screen(100, 100), &idle)
        .unwrap();

    assert_eq!((frame.width, frame.height), (50, 100));
    assert_eq!(frame.logical_dimensions(), (200, 400));
    // Turned clockwise, the red left half is on top.
    let top = &frame.pixels_rgba8[(10 * 50 + 25) * 4..][..3];
    assert!(top[0] > 180 && top[2] < 60, "{top:?}");
}

#[test]
fn a_truncated_file_is_still_reported() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), 1);
    let bytes = std::fs::read(&path).unwrap();
    std::fs::write(&path, &bytes[..bytes.len() / 2]).unwrap();

    let result = SystemJpegFormat.decode_scaled(&path, screen(100, 100), &false.into());

    assert!(result.is_err(), "not drawn in part");
}

#[test]
fn data_after_the_picture_is_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), 1);
    let mut bytes = std::fs::read(&path).unwrap();
    // As a motion photo appends a film, longer than the part searched.
    bytes.extend(std::iter::repeat_n(0u8, 100_000));
    std::fs::write(&path, bytes).unwrap();

    let frame = SystemJpegFormat
        .decode_scaled(&path, screen(100, 100), &false.into())
        .unwrap();

    assert_eq!(frame.logical_dimensions(), (400, 200));
}

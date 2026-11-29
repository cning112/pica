//! HEIC decoding against small committed fixtures: 320×240 quadrants (red,
//! green over blue, white), the same marked "rotate 90° clockwise", and a
//! Display P3 swatch.

#![cfg(target_os = "macos")]

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use pica_apple::ImageIoFormat;
use pica_core::export::export;
use pica_core::formats::FormatDecoder;
use pica_core::metadata::read_exif_payload;
use pica_core::{DecodeTarget, DecodedFrame, DecoderRegistry, EditStack, PicaError};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn idle() -> AtomicBool {
    AtomicBool::new(false)
}

/// Whether the pixel at the given fractions is within lossy-codec distance.
#[track_caller]
fn assert_colour(frame: &DecodedFrame, x: f32, y: f32, expected: [u8; 3]) {
    let column = (frame.width as f32 * x) as usize;
    let row = (frame.height as f32 * y) as usize;
    let at = (row * frame.width as usize + column) * 4;
    let actual = &frame.pixels_rgba8[at..at + 4];
    for channel in 0..3 {
        assert!(
            actual[channel].abs_diff(expected[channel]) <= 12,
            "at {x},{y}: {actual:?}, expected {expected:?}"
        );
    }
    assert_eq!(actual[3], 255);
}

const RED: [u8; 3] = [220, 20, 20];
const GREEN: [u8; 3] = [20, 200, 20];
const BLUE: [u8; 3] = [20, 20, 220];
const WHITE: [u8; 3] = [240, 240, 240];

#[test]
fn a_full_decode_has_every_pixel_the_right_way_up() {
    let frame = ImageIoFormat
        .decode_full(&fixture("quadrants.heic"), &idle())
        .unwrap();
    assert_eq!((frame.width, frame.height), (320, 240));
    assert_eq!(frame.logical_dimensions(), (320, 240));
    assert_eq!(frame.pixels_rgba8.len(), 320 * 240 * 4);
    assert_colour(&frame, 0.25, 0.25, RED);
    assert_colour(&frame, 0.75, 0.25, GREEN);
    assert_colour(&frame, 0.25, 0.75, BLUE);
    assert_colour(&frame, 0.75, 0.75, WHITE);
}

#[test]
fn orientation_is_applied_once() {
    let frame = ImageIoFormat
        .decode_full(&fixture("rotated.heic"), &idle())
        .unwrap();
    assert_eq!((frame.width, frame.height), (240, 320));
    assert_eq!(frame.logical_dimensions(), (240, 320));
    // Turned clockwise: the bottom-left quadrant is now top-left.
    assert_colour(&frame, 0.25, 0.25, BLUE);
    assert_colour(&frame, 0.75, 0.25, RED);
    assert_colour(&frame, 0.75, 0.75, GREEN);
}

#[test]
fn a_scaled_decode_is_small_and_remembers_the_real_size() {
    let frame = ImageIoFormat
        .decode_scaled(
            &fixture("quadrants.heic"),
            DecodeTarget::LongEdge(160),
            &idle(),
        )
        .unwrap();
    assert_eq!((frame.width, frame.height), (160, 120));
    assert_eq!(frame.logical_dimensions(), (320, 240));
    assert_colour(&frame, 0.25, 0.25, RED);
}

#[test]
fn display_p3_is_converted_to_srgb() {
    let frame = ImageIoFormat
        .decode_full(&fixture("p3.heic"), &idle())
        .unwrap();
    // P3 (200, 100, 50) is a more saturated colour than sRGB (200, 100, 50).
    assert_colour(&frame, 0.5, 0.5, [215, 96, 38]);
}

#[test]
fn probe_reports_the_stored_size() {
    let probe = ImageIoFormat.probe(&fixture("quadrants.heic")).unwrap();
    assert_eq!((probe.width, probe.height), (320, 240));
}

#[test]
fn broken_and_missing_files_are_errors() {
    let dir = tempfile::tempdir().unwrap();
    let broken = dir.path().join("broken.heic");
    std::fs::write(&broken, b"not an image").unwrap();
    let error = ImageIoFormat.decode_full(&broken, &idle()).unwrap_err();
    assert!(matches!(error, PicaError::Decode { .. }), "{error}");

    let error = ImageIoFormat
        .decode_full(&dir.path().join("gone.heic"), &idle())
        .unwrap_err();
    assert_eq!(error.reason(), "the file no longer exists");
}

#[test]
fn a_cancelled_decode_stops() {
    let error = ImageIoFormat
        .decode_full(&fixture("quadrants.heic"), &AtomicBool::new(true))
        .unwrap_err();
    assert!(error.is_cancelled());
}

#[test]
fn an_exported_heic_is_an_upright_jpeg_with_its_exif() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("holiday.heic");
    std::fs::copy(fixture("rotated.heic"), &source).unwrap();
    let mut registry = DecoderRegistry::new_default();
    registry.register(Box::new(ImageIoFormat));

    let out = export(&registry, &source, &EditStack::default(), &idle()).unwrap();

    assert_eq!(out, dir.path().join("holiday-edited.jpg"));
    let jpeg = registry
        .decoder_for(&out)
        .unwrap()
        .decode_full(&out, &idle())
        .unwrap();
    assert_eq!((jpeg.width, jpeg.height, jpeg.orientation), (240, 320, 1));
    assert_colour(&jpeg, 0.25, 0.25, BLUE);
    let exif = read_exif_payload(&out).unwrap().expect("EXIF carried over");
    assert!(exif.windows(7).any(|window| window == b"PicaCam"));
}

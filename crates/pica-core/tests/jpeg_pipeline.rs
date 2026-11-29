//! End-to-end tests for the JPEG path: EXIF orientation, DCT-scaled decode,
//! EXIF thumbnail preview, and cancellation.

use std::io::Cursor;
use std::path::PathBuf;

use image::{ImageFormat, RgbImage};
use pica_core::formats::{DecodedFrame, FormatDecoder, JpegFormat};
use pica_core::metadata::{build_app1_segment, build_tiff, read_exif};
use pica_core::{CropRect, DecodeTarget, EditStack, FitSpec};

fn encode_jpeg(width: u32, height: u32, pixels: &[[u8; 3]]) -> Vec<u8> {
    let mut img = RgbImage::new(width, height);
    for (i, px) in pixels.iter().enumerate() {
        img.put_pixel((i as u32) % width, (i as u32) / width, image::Rgb(*px));
    }
    let mut out = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut out, ImageFormat::Jpeg)
        .unwrap();
    out.into_inner()
}

fn splice_app1(jpeg: &[u8], tiff: &[u8]) -> Vec<u8> {
    assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
    let mut out = Vec::with_capacity(jpeg.len() + tiff.len() + 16);
    out.extend_from_slice(&jpeg[..2]);
    out.extend_from_slice(&build_app1_segment(tiff));
    out.extend_from_slice(&jpeg[2..]);
    out
}

struct Fixture {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

/// 4x2 image with strongly distinguishable colours.
fn colour_grid() -> Vec<[u8; 3]> {
    vec![
        [240, 0, 0],
        [0, 220, 0],
        [0, 0, 240],
        [245, 245, 245],
        [0, 0, 0],
        [128, 128, 128],
        [240, 240, 0],
        [0, 240, 240],
    ]
}

fn write_fixture(name: &str, bytes: &[u8]) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    Fixture { _dir: dir, path }
}

fn dominant(px: &[u8]) -> &'static str {
    let (r, g, b) = (i32::from(px[0]), i32::from(px[1]), i32::from(px[2]));
    if r > g + 40 && r > b + 40 {
        "red"
    } else if g > r + 40 && g > b + 40 {
        "green"
    } else if b > r + 40 && b > g + 40 {
        "blue"
    } else if r > 180 && g > 180 && b > 180 {
        "white"
    } else if r < 60 && g < 60 && b < 60 {
        "black"
    } else if r > 120 && g > 120 && b < 90 {
        "yellow"
    } else if r < 90 && g > 120 && b > 120 {
        "cyan"
    } else {
        "other"
    }
}

fn pixel(frame: &DecodedFrame, x: u32, y: u32) -> &[u8] {
    let offset = ((y * frame.width + x) * 4) as usize;
    &frame.pixels_rgba8[offset..offset + 4]
}

#[test]
fn full_decode_applies_exif_orientation_6() {
    let jpeg = encode_jpeg(4, 2, &colour_grid());
    let fixture = write_fixture("rotated.jpg", &splice_app1(&jpeg, &build_tiff(6, None)));

    let exif = read_exif(&fixture.path).unwrap();
    assert_eq!(exif.orientation, 6);

    let frame = JpegFormat
        .decode_full(&fixture.path, &false.into())
        .unwrap();
    assert_eq!((frame.width, frame.height), (2, 4));
    assert_eq!(frame.orientation, 6);
    assert!(!frame.is_preview);

    // Source row 0 = red, green, blue, white; row 1 = black, grey, yellow, cyan.
    assert_eq!(dominant(pixel(&frame, 0, 0)), "black");
    assert_eq!(dominant(pixel(&frame, 1, 0)), "red");
    assert_eq!(dominant(pixel(&frame, 0, 1)), "other"); // grey
    assert_eq!(dominant(pixel(&frame, 1, 1)), "green");
    assert_eq!(dominant(pixel(&frame, 0, 2)), "yellow");
    assert_eq!(dominant(pixel(&frame, 1, 2)), "blue");
    assert_eq!(dominant(pixel(&frame, 0, 3)), "cyan");
    assert_eq!(dominant(pixel(&frame, 1, 3)), "white");
}

#[test]
fn probe_reports_orientation_and_dimensions_without_decoding() {
    let jpeg = encode_jpeg(4, 2, &colour_grid());
    let fixture = write_fixture("probe.jpg", &splice_app1(&jpeg, &build_tiff(6, None)));
    let probe = JpegFormat.probe(&fixture.path).unwrap();
    assert_eq!(probe.format, "JPEG");
    assert_eq!((probe.width, probe.height), (4, 2));
    assert_eq!(probe.orientation, 6);
    assert!(!probe.has_embedded_thumbnail);
}

#[test]
fn scaled_decode_uses_dct_shrink_and_respects_limit() {
    let jpeg = encode_jpeg(8, 4, &[[200, 100, 50]; 32]);
    let fixture = write_fixture("scaled.jpg", &jpeg);
    let frame = JpegFormat
        .decode_scaled(&fixture.path, DecodeTarget::LongEdge(2), &false.into())
        .unwrap();
    assert!(frame.width <= 2 && frame.height <= 2);
    assert_eq!((frame.width, frame.height), (2, 1));
    // The frame is small, but geometry must use the full source dimensions.
    assert_eq!((frame.source_width, frame.source_height), (8, 4));
    assert_eq!(frame.logical_dimensions(), (8, 4));
}

/// A flat 800×400 JPEG stored sideways (EXIF orientation 6), so it displays as
/// 400×800.
fn portrait_fixture() -> Fixture {
    let jpeg = encode_jpeg(800, 400, &vec![[90, 160, 210]; 800 * 400]);
    write_fixture("portrait.jpg", &splice_app1(&jpeg, &build_tiff(6, None)))
}

fn decoded_size(fixture: &Fixture, viewport: (u32, u32), edits: &EditStack) -> (u32, u32) {
    let target = DecodeTarget::Fit(FitSpec::new(viewport.0, viewport.1, edits));
    let frame = JpegFormat
        .decode_scaled(&fixture.path, target, &false.into())
        .unwrap();
    assert_eq!(frame.logical_dimensions(), (400, 800));
    (frame.width, frame.height)
}

#[test]
fn fit_decode_picks_the_dct_scale_for_the_displayed_orientation() {
    // Upright, a 400×800 view fits at 200 px tall: a quarter decode is enough.
    let fixture = portrait_fixture();
    let size = decoded_size(&fixture, (400, 200), &EditStack::default());
    assert_eq!(size, (100, 200));
}

#[test]
fn fit_decode_grows_when_the_image_is_rotated_to_fill_the_viewport() {
    let fixture = portrait_fixture();
    let edits = EditStack {
        rotation_quarters: 1,
        ..Default::default()
    };
    assert_eq!(decoded_size(&fixture, (400, 200), &edits), (200, 400));
}

#[test]
fn fit_decode_grows_when_the_image_is_cropped() {
    let fixture = portrait_fixture();
    let edits = EditStack {
        crop: CropRect {
            x: 0.25,
            y: 0.25,
            width: 0.25,
            height: 0.25,
        },
        ..Default::default()
    };
    // Only a quarter of each axis is visible, so the whole image is needed.
    assert_eq!(decoded_size(&fixture, (400, 200), &edits), (400, 800));
}

/// A small JPEG whose frame header claims to be `width` × `height`.
fn lying_jpeg(width: u16, height: u16) -> Fixture {
    let mut jpeg = encode_jpeg(8, 8, &[[90, 160, 210]; 64]);
    let sof = jpeg
        .windows(2)
        .position(|w| w == [0xFF, 0xC0])
        .expect("baseline frame header");
    // marker (2), length (2), precision (1), height (2), width (2)
    jpeg[sof + 5..sof + 7].copy_from_slice(&height.to_be_bytes());
    jpeg[sof + 7..sof + 9].copy_from_slice(&width.to_be_bytes());
    write_fixture("huge.jpg", &jpeg)
}

#[test]
fn absurd_stored_dimensions_are_refused_even_for_a_tiny_target() {
    let fixture = lying_jpeg(20_000, 20_000);
    let error = JpegFormat
        .decode_scaled(&fixture.path, DecodeTarget::LongEdge(320), &false.into())
        .unwrap_err()
        .to_string();
    assert!(error.contains("refusing"), "{error}");
}

#[test]
fn truncated_files_never_panic() {
    let whole = encode_jpeg(64, 48, &vec![[90, 160, 210]; 64 * 48]);
    for length in (0..whole.len()).step_by(7) {
        let fixture = write_fixture("cut.jpg", &whole[..length]);
        // Either outcome is fine; returning at all is the assertion.
        let _ = JpegFormat.decode_full(&fixture.path, &false.into());
        let _ = JpegFormat.decode_fast_preview(&fixture.path, &false.into());
        let _ = JpegFormat.probe(&fixture.path);
    }
}

#[test]
fn fast_preview_uses_exif_thumbnail_when_orientation_matches() {
    // 3x1 thumbnail: red, green, blue.
    let thumb = encode_jpeg(3, 1, &[[240, 0, 0], [0, 220, 0], [0, 0, 240]]);
    let main = encode_jpeg(8, 8, &[[128, 128, 128]; 64]);
    let tiff = build_tiff(6, Some(&thumb));
    let fixture = write_fixture("thumb.jpg", &splice_app1(&main, &tiff));

    let frame = JpegFormat
        .decode_fast_preview(&fixture.path, &false.into())
        .unwrap()
        .expect("preview should be available");
    assert!(frame.is_preview);
    assert_eq!((frame.width, frame.height), (1, 3));
    // A 3x1 thumbnail of an 8x8 (orientation 6) image: logical dims are 8x8.
    assert_eq!((frame.source_width, frame.source_height), (8, 8));
    assert_eq!(frame.logical_dimensions(), (8, 8));
    assert_eq!(dominant(pixel(&frame, 0, 0)), "red");
    assert_eq!(dominant(pixel(&frame, 0, 1)), "green");
    assert_eq!(dominant(pixel(&frame, 0, 2)), "blue");
}

#[test]
fn fast_preview_falls_back_to_scaled_decode_without_thumbnail() {
    let main = encode_jpeg(8, 8, &[[90, 160, 210]; 64]);
    let fixture = write_fixture("no_thumb.jpg", &main);
    let frame = JpegFormat
        .decode_fast_preview(&fixture.path, &false.into())
        .unwrap()
        .expect("fallback preview should exist");
    assert!(frame.is_preview);
    assert!(frame.width <= 320 && frame.height <= 320);
}

#[test]
fn cancellation_before_decode_is_reported() {
    let jpeg = encode_jpeg(4, 2, &colour_grid());
    let fixture = write_fixture("cancelled.jpg", &jpeg);
    let cancel = std::sync::atomic::AtomicBool::new(true);
    let error = JpegFormat.decode_full(&fixture.path, &cancel).unwrap_err();
    assert!(error.is_cancelled(), "unexpected error: {error}");
}

#[test]
fn non_jpeg_data_is_an_error_not_a_panic() {
    let fixture = write_fixture("broken.jpg", b"definitely not a jpeg");
    assert!(JpegFormat
        .decode_full(&fixture.path, &false.into())
        .is_err());
}

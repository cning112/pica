//! PNG, GIF, WebP, BMP and TIFF: sizes, alpha, orientation and bad input.

use std::io::Cursor;
use std::path::PathBuf;

use image::{ImageFormat, Rgba, RgbaImage};
use pica_core::{DecodeTarget, DecoderRegistry};

struct Fixture {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

fn fixture(name: &str, bytes: &[u8]) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    Fixture { _dir: dir, path }
}

fn encode(image: RgbaImage, format: ImageFormat) -> Vec<u8> {
    let image = image::DynamicImage::ImageRgba8(image);
    // BMP and TIFF round-trip alpha less uniformly; drop it for them.
    let image = match format {
        ImageFormat::Bmp => image::DynamicImage::ImageRgb8(image.to_rgb8()),
        _ => image,
    };
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, format).unwrap();
    out.into_inner()
}

fn solid(width: u32, height: u32, colour: [u8; 4]) -> RgbaImage {
    RgbaImage::from_pixel(width, height, Rgba(colour))
}

fn decode(f: &Fixture, target: DecodeTarget) -> pica_core::Result<pica_core::DecodedFrame> {
    DecoderRegistry::new_default()
        .decoder_for(&f.path)
        .expect("format is registered")
        .decode_scaled(&f.path, target, &false.into())
}

#[test]
fn every_raster_format_decodes_at_full_size() {
    for (name, format) in [
        ("a.png", ImageFormat::Png),
        ("a.gif", ImageFormat::Gif),
        ("a.webp", ImageFormat::WebP),
        ("a.bmp", ImageFormat::Bmp),
        ("a.tif", ImageFormat::Tiff),
        ("a.TIFF", ImageFormat::Tiff),
    ] {
        let file = fixture(name, &encode(solid(30, 20, [200, 40, 40, 255]), format));
        let frame = decode(&file, DecodeTarget::Full).unwrap();
        assert_eq!((frame.width, frame.height), (30, 20), "{name}");
        assert_eq!(frame.logical_dimensions(), (30, 20), "{name}");
        assert_eq!(&frame.pixels_rgba8[..4], &[200, 40, 40, 255], "{name}");
    }
}

#[test]
fn smaller_targets_average_down_by_powers_of_two() {
    // Alternating black and white columns average to grey; picking pixels
    // instead would give pure black or white.
    let stripes = RgbaImage::from_fn(801, 400, |x, _| {
        let v = if x % 2 == 0 { 0 } else { 255 };
        Rgba([v, v, v, 255])
    });
    let file = fixture("stripes.png", &encode(stripes, ImageFormat::Png));
    let frame = decode(&file, DecodeTarget::LongEdge(150)).unwrap();
    // 801 / 4 rounds up to 201, the smallest step reaching 150.
    assert_eq!((frame.width, frame.height), (201, 100));
    assert_eq!(frame.logical_dimensions(), (801, 400));
    assert!((126..=129).contains(&frame.pixels_rgba8[0]));
}

#[test]
fn transparency_survives_and_does_not_bleed_hidden_colour() {
    // Opaque red beside fully transparent green.
    let image = RgbaImage::from_fn(4, 4, |x, _| {
        if x % 2 == 0 {
            Rgba([255, 0, 0, 255])
        } else {
            Rgba([0, 255, 0, 0])
        }
    });
    let file = fixture("alpha.png", &encode(image, ImageFormat::Png));
    let whole = decode(&file, DecodeTarget::Full).unwrap();
    assert_eq!(&whole.pixels_rgba8[4..8], &[0, 255, 0, 0]);
    let half = decode(&file, DecodeTarget::LongEdge(2)).unwrap();
    assert_eq!(&half.pixels_rgba8[..4], &[255, 0, 0, 128]);
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut body = kind.to_vec();
    body.extend_from_slice(data);
    let mut chunk = (data.len() as u32).to_be_bytes().to_vec();
    chunk.extend_from_slice(&body);
    chunk.extend_from_slice(&crc32(&body).to_be_bytes());
    chunk
}

/// Signature (8 bytes) followed by the 25-byte IHDR chunk.
const AFTER_IHDR: usize = 33;

#[test]
fn exif_orientation_is_applied() {
    let mut png = encode(solid(6, 2, [9, 9, 9, 255]), ImageFormat::Png);
    let tiff = pica_core::metadata::build_tiff(6, None);
    png.splice(AFTER_IHDR..AFTER_IHDR, png_chunk(b"eXIf", &tiff));
    let file = fixture("turned.png", &png);
    let frame = decode(&file, DecodeTarget::Full).unwrap();
    assert_eq!((frame.width, frame.height), (2, 6));
    assert_eq!(frame.logical_dimensions(), (2, 6));
}

#[test]
fn oversized_images_are_refused_from_the_header() {
    let mut png = encode(solid(4, 4, [0, 0, 0, 255]), ImageFormat::Png);
    let mut ihdr = png[16..29].to_vec();
    ihdr[..4].copy_from_slice(&20_000u32.to_be_bytes());
    ihdr[4..8].copy_from_slice(&20_000u32.to_be_bytes());
    png.splice(8..AFTER_IHDR, png_chunk(b"IHDR", &ihdr));
    let file = fixture("huge.png", &png);
    let error = decode(&file, DecodeTarget::LongEdge(320))
        .unwrap_err()
        .to_string();
    assert!(error.contains("refusing"), "{error}");
}

#[test]
fn damaged_files_are_errors_not_panics() {
    for (name, format) in [
        ("a.png", ImageFormat::Png),
        ("a.gif", ImageFormat::Gif),
        ("a.webp", ImageFormat::WebP),
        ("a.bmp", ImageFormat::Bmp),
        ("a.tif", ImageFormat::Tiff),
    ] {
        let whole = encode(solid(30, 20, [1, 2, 3, 255]), format);
        for length in (0..whole.len()).step_by(11) {
            let file = fixture(name, &whole[..length]);
            let _ = decode(&file, DecodeTarget::Full);
        }
        let file = fixture(name, b"not an image at all");
        assert!(decode(&file, DecodeTarget::Full).is_err(), "{name}");
    }
}

#[test]
fn raster_formats_offer_no_quick_preview() {
    let file = fixture("a.png", &encode(solid(8, 8, [0; 4]), ImageFormat::Png));
    let preview = DecoderRegistry::new_default()
        .decoder_for(&file.path)
        .unwrap()
        .decode_fast_preview(&file.path, &false.into())
        .unwrap();
    assert!(preview.is_none());
}

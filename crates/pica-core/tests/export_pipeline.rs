//! Exporting edited copies: naming, safety, metadata and transparency.

use std::io::Cursor;

use image::{ImageFormat, Rgb, RgbImage, Rgba, RgbaImage};
use pica_core::export::export;
use pica_core::metadata::{build_app1_segment, build_tiff, read_exif};
use pica_core::{CropRect, DecoderRegistry, EditStack};

fn jpeg(width: u32, height: u32, colour: [u8; 3]) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(RgbImage::from_pixel(width, height, Rgb(colour)))
        .write_to(&mut out, ImageFormat::Jpeg)
        .unwrap();
    out.into_inner()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn exports_a_numbered_copy_and_leaves_the_original_alone() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("IMG_1.jpg");
    let bytes = jpeg(40, 20, [90, 160, 210]);
    std::fs::write(&source, &bytes).unwrap();
    let registry = DecoderRegistry::new_default();
    let edits = EditStack {
        rotation_quarters: 1,
        exposure_ev: 0.5,
        ..Default::default()
    };

    let first = export(&registry, &source, &edits, &false.into()).unwrap();
    let second = export(&registry, &source, &edits, &false.into()).unwrap();

    assert_eq!(first, dir.path().join("IMG_1-edited.jpg"));
    assert_eq!(second, dir.path().join("IMG_1-edited-2.jpg"));
    assert_eq!(std::fs::read(&source).unwrap(), bytes);
    let out = image::open(&first).unwrap().to_rgb8();
    assert_eq!(out.dimensions(), (20, 40));
    assert!(out.get_pixel(10, 20)[0] > 90, "brighter than the source");
    // No temporary files left behind.
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 3);
}

#[test]
fn exif_is_kept_upright_without_the_old_thumbnail() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("turned.jpg");
    let thumbnail = jpeg(6, 4, [250, 0, 0]);
    let mut bytes = jpeg(40, 20, [90, 160, 210]);
    let tiff = build_tiff(6, Some(&thumbnail));
    bytes.splice(2..2, build_app1_segment(&tiff));
    std::fs::write(&source, &bytes).unwrap();

    let out = export(
        &DecoderRegistry::new_default(),
        &source,
        &EditStack::default(),
        &false.into(),
    )
    .unwrap();

    let exif = read_exif(&out).unwrap();
    assert_eq!(exif.orientation, 1);
    assert!(exif.thumbnail.is_none());
    let written = std::fs::read(&out).unwrap();
    assert!(contains(&written, b"Exif\0\0"));
    // Not merely unlinked: the old picture must not be recoverable.
    assert!(!contains(&written, &thumbnail[20..]));
    // Orientation 6 was applied to the pixels.
    assert_eq!(image::open(&out).unwrap().to_rgb8().dimensions(), (20, 40));
}

#[test]
fn transparency_survives_a_png_export() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("logo.png");
    RgbaImage::from_pixel(8, 8, Rgba([10, 20, 30, 128]))
        .save(&source)
        .unwrap();
    let edits = EditStack {
        crop: CropRect {
            x: 0.0,
            y: 0.0,
            width: 0.5,
            height: 0.5,
        },
        ..Default::default()
    };

    let out = export(
        &DecoderRegistry::new_default(),
        &source,
        &edits,
        &false.into(),
    )
    .unwrap();

    assert_eq!(out, dir.path().join("logo-edited.png"));
    let image = image::open(&out).unwrap().to_rgba8();
    assert_eq!(image.dimensions(), (4, 4));
    assert_eq!(image.get_pixel(0, 0), &Rgba([10, 20, 30, 128]));
}

#[test]
fn a_damaged_source_creates_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("broken.jpg");
    std::fs::write(&source, b"nope").unwrap();
    assert!(export(
        &DecoderRegistry::new_default(),
        &source,
        &EditStack::default(),
        &false.into()
    )
    .is_err());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn captions_travel_with_the_copy() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("captioned.jpg");
    let mut bytes = jpeg(40, 20, [90, 160, 210]);
    let payload = b"http://ns.adobe.com/xap/1.0/\0<dc:title>Lighthouse</dc:title>";
    let mut segment = vec![0xFF, 0xE1];
    segment.extend_from_slice(&(payload.len() as u16 + 2).to_be_bytes());
    segment.extend_from_slice(payload);
    bytes.splice(2..2, segment);
    std::fs::write(&source, &bytes).unwrap();

    let out = export(
        &DecoderRegistry::new_default(),
        &source,
        &EditStack::default(),
        &false.into(),
    )
    .unwrap();

    let written = std::fs::read(&out).unwrap();
    assert!(contains(&written, b"<dc:title>Lighthouse</dc:title>"));
    image::open(&out).expect("still a readable JPEG");
}

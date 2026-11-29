//! End-to-end ICC colour-management test using a real macOS Display P3 profile
//! when available. The JPEG is encoded as sRGB but tagged P3, so a correct
//! pipeline must visibly change saturated pixels when converting to sRGB.

use std::io::Cursor;
use std::path::Path;

use image::{ImageFormat, RgbImage};
use pica_core::formats::FormatDecoder;

fn encode(w: u32, h: u32) -> Vec<u8> {
    let mut img = RgbImage::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let r = (x * 255 / w.max(1)) as u8;
            let g = (y * 255 / h.max(1)) as u8;
            let b = ((x + y) % 256) as u8;
            img.put_pixel(x, y, image::Rgb([r, g, b]));
        }
    }
    let mut out = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut out, ImageFormat::Jpeg)
        .unwrap();
    out.into_inner()
}

/// Inserts an ICC profile into a JPEG as APP2 `ICC_PROFILE` chunks.
fn tag_icc(jpeg: &[u8], profile: &[u8]) -> Vec<u8> {
    const CHUNK: usize = 65_000;
    let chunks: Vec<&[u8]> = profile.chunks(CHUNK).collect();
    let count = u8::try_from(chunks.len()).expect("profile fits in 255 chunks");

    let mut out = Vec::with_capacity(jpeg.len() + profile.len() + chunks.len() * 20);
    out.extend_from_slice(&jpeg[..2]); // SOI
    for (index, chunk) in chunks.iter().enumerate() {
        out.extend_from_slice(&[0xFF, 0xE2]);
        let payload_len = 12 + 2 + chunk.len();
        out.extend_from_slice(&((payload_len + 2) as u16).to_be_bytes());
        out.extend_from_slice(b"ICC_PROFILE\0");
        out.push((index + 1) as u8);
        out.push(count);
        out.extend_from_slice(chunk);
    }
    out.extend_from_slice(&jpeg[2..]);
    out
}

fn max_diff(a: &[u8], b: &[u8]) -> u8 {
    a.iter()
        .zip(b.iter())
        .map(|(x, y)| x.abs_diff(*y))
        .max()
        .unwrap_or(0)
}

#[test]
fn embedded_display_p3_profile_is_transformed_to_srgb() {
    let profile_path = Path::new("/System/Library/ColorSync/Profiles/Display P3.icc");
    if !profile_path.exists() {
        eprintln!("skipping: no Display P3 profile on this system");
        return;
    }
    let profile = std::fs::read(profile_path).unwrap();
    assert!(profile.len() > 128);

    let plain = encode(64, 64);
    let tagged = tag_icc(&plain, &profile);

    let dir = tempfile::tempdir().unwrap();
    let plain_path = dir.path().join("plain.jpg");
    let tagged_path = dir.path().join("p3.jpg");
    std::fs::write(&plain_path, &plain).unwrap();
    std::fs::write(&tagged_path, &tagged).unwrap();

    let cancel = std::sync::atomic::AtomicBool::new(false);
    let decoder = pica_core::formats::JpegFormat;

    let probe = decoder.probe(&tagged_path).unwrap();
    assert!(probe.has_icc_profile, "probe should see the ICC profile");

    let plain_frame = decoder.decode_full(&plain_path, &cancel).unwrap();
    let tagged_frame = decoder.decode_full(&tagged_path, &cancel).unwrap();
    assert!(!plain_frame.icc_applied);
    assert!(tagged_frame.icc_applied, "P3 profile must be applied");
    assert_eq!(plain_frame.width, tagged_frame.width);

    let diff = max_diff(&plain_frame.pixels_rgba8, &tagged_frame.pixels_rgba8);
    assert!(
        diff >= 5,
        "expected a visible P3→sRGB shift, max channel diff was {diff}"
    );

    // The transform must not produce garbage: the mean should stay in a sane
    // range and alpha must remain opaque.
    let mean = tagged_frame
        .pixels_rgba8
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| (u16::from(p[0]) + u16::from(p[1]) + u16::from(p[2])) as f64 / 3.0)
        .sum::<f64>()
        / (tagged_frame.width * tagged_frame.height) as f64;
    assert!((5.0..250.0).contains(&mean), "mean {mean} looks wrong");
    assert!(tagged_frame
        .pixels_rgba8
        .as_chunks::<4>()
        .0
        .iter()
        .all(|p| p[3] == 255));
}

#[test]
fn a_large_image_is_converted_the_same_everywhere() {
    let profile_path = Path::new("/System/Library/ColorSync/Profiles/Display P3.icc");
    if !profile_path.exists() {
        return;
    }
    let profile = std::fs::read(profile_path).unwrap();
    // One flat colour over many chunks: any chunk skipped or converted twice
    // shows up as a second colour.
    let (w, h) = (1024u32, 777u32);
    let flat = [200u8, 60, 40, 255].repeat((w * h) as usize);
    let mut image = pica_core::ImageBuf::from_rgba8(w, h, flat).unwrap();
    assert!(
        pica_core::color::normalize_to_srgb(&mut image, Some(&profile), &false.into()).unwrap()
    );
    let pixels = image.rgba8().as_chunks::<4>().0;
    assert_ne!(pixels[0], [200, 60, 40, 255]);
    assert!(pixels.iter().all(|p| *p == pixels[0]));
}

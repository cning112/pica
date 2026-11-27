//! Generates the sample images used for manual checks and the GPU self-test.
//! Run with: `cargo run -p pica-core --example make_samples`

use std::fs::{self, File};
use std::path::Path;

use image::{Rgb, RgbImage};
use pica_core::metadata::{build_app1_segment, build_tiff};

fn main() -> anyhow::Result<()> {
    fs::create_dir_all("samples")?;

    let width = 2400u32;
    let height = 1600u32;
    let mut img = RgbImage::new(width, height);

    for y in 0..height {
        for x in 0..width {
            let u = x as f32 / width as f32;
            let v = y as f32 / height as f32;
            let mut r = 0.15 + 0.85 * u;
            let mut g = 0.10 + 0.55 * v + 0.25 * (u * std::f32::consts::PI).sin();
            let mut b = 0.35 + 0.55 * (1.0 - v);

            // Warm sun and glow.
            let dx = x as f32 - 1780.0;
            let dy = y as f32 - 360.0;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist < 520.0 {
                let glow = (1.0 - dist / 520.0).powf(2.0) * 0.9;
                r = r * (1.0 - glow) + 1.0 * glow;
                g = g * (1.0 - glow) + 0.82 * glow;
                b = b * (1.0 - glow) + 0.42 * glow;
            }
            if dist < 65.0 {
                r = 1.0;
                g = 0.94;
                b = 0.72;
            }

            // HSV colour wheel.
            let wx = x as f32 - 620.0;
            let wy = y as f32 - 820.0;
            let wr = (wx * wx + wy * wy).sqrt();
            if wr < 430.0 {
                let hue = wx.atan2(-wy) / (2.0 * std::f32::consts::PI) + 0.5;
                let sat = (wr / 430.0).clamp(0.0, 1.0) * 0.85;
                let (cr, cg, cb) = hsv_to_rgb(hue, sat, 1.0);
                r = cr;
                g = cg;
                b = cb;
            }
            if wr < 120.0 {
                r = 0.96;
                g = 0.96;
                b = 0.96;
            }

            // Dark foreground band with warm street-light columns.
            if y > 1250 {
                r = 0.07;
                g = 0.08;
                b = 0.11;
                let lane = ((x / 240) % 2) as f32;
                if y > 1340 && lane < 0.3 {
                    r = 0.95;
                    g = 0.65;
                    b = 0.28;
                }
            }

            img.put_pixel(
                x,
                y,
                Rgb([
                    (r.clamp(0.0, 1.0) * 255.0) as u8,
                    (g.clamp(0.0, 1.0) * 255.0) as u8,
                    (b.clamp(0.0, 1.0) * 255.0) as u8,
                ]),
            );
        }
    }

    write_jpeg(Path::new("samples/gradient.jpg"), &img, 92)?;

    // A landscape JPEG whose EXIF says "rotate 90° CW" — verifies orientation.
    let resized = image::imageops::resize(&img, 1200, 800, image::imageops::FilterType::Lanczos3);
    write_jpeg_with_exif(Path::new("samples/oriented-90cw.jpg"), &resized, 6)?;

    // A second image so keyboard navigation can be exercised.
    let mut pattern = RgbImage::new(1600, 1200);
    for y in 0..1200 {
        for x in 0..1600 {
            let checker = ((x / 80) + (y / 80)) % 2;
            let base = if checker == 0 { 18 } else { 28 };
            let diag = ((x + y) / 40) % 5 == 0;
            pattern.put_pixel(
                x,
                y,
                Rgb(if diag {
                    [200, 90, 60]
                } else {
                    [base, base + 4, base + 10]
                }),
            );
        }
    }
    write_jpeg(Path::new("samples/pattern.jpg"), &pattern, 90)?;

    println!("wrote samples/gradient.jpg, samples/oriented-90cw.jpg, samples/pattern.jpg");
    Ok(())
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (f32, f32, f32) {
    let h = h.fract() * 6.0;
    let i = h.floor() as i32;
    let f = h - i as f32;
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    match i.rem_euclid(6) {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    }
}

fn write_jpeg(path: &Path, img: &RgbImage, quality: u8) -> anyhow::Result<()> {
    let file = File::create(path)?;
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(file, quality);
    encoder.encode_image(img)?;
    Ok(())
}

fn write_jpeg_with_exif(path: &Path, img: &RgbImage, orientation: u16) -> anyhow::Result<()> {
    let mut raw = Vec::new();
    {
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut raw, 90);
        encoder.encode_image(img)?;
    }
    let app1 = build_app1_segment(&build_tiff(orientation, None));
    let mut out = Vec::with_capacity(raw.len() + app1.len());
    out.extend_from_slice(&raw[..2]);
    out.extend_from_slice(&app1);
    out.extend_from_slice(&raw[2..]);
    fs::write(path, out)?;
    Ok(())
}

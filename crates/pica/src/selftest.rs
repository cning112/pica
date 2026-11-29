//! Headless GPU self-test.
//!
//! `pica --selftest photo.jpg` decodes an image, renders it through the real
//! shader into an offscreen sRGB target, verifies the result is non-empty, and
//! writes a PNG. It also renders an over-exposed variant and checks that the
//! linear-light shader actually brightens the frame. This is the CI-friendly
//! substitute for launching a window.

use std::path::Path;
use std::sync::atomic::AtomicBool;

use anyhow::{bail, Context, Result};
use pica_core::decode::DecodeLevel;
use pica_core::export::bake;
use pica_core::{CropRect, DecodeTarget, EditStack, ImageBuf};

use crate::gpu::ImageRenderer;

pub fn run(image_path: &Path, output_path: &Path) -> Result<()> {
    let registry = crate::platform::decoders();
    let decoder = registry
        .decoder_for(image_path)
        .with_context(|| format!("unsupported format: {}", image_path.display()))?;

    let cancel = AtomicBool::new(false);
    let frame = decoder
        .decode_scaled(image_path, DecodeTarget::LongEdge(1024), &cancel)
        .with_context(|| format!("could not decode {}", image_path.display()))?;
    println!(
        "decoded {}x{} (orientation {}, ICC applied: {}, preview: {})",
        frame.width, frame.height, frame.orientation, frame.icc_applied, frame.is_preview
    );

    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: false,
        apply_limit_buckets: false,
    }))
    .context("no GPU adapter available for selftest")?;
    let info = adapter.get_info();
    println!("adapter: {} ({:?})", info.name, info.backend);

    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("pica-selftest"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        experimental_features: wgpu::ExperimentalFeatures::default(),
        memory_hints: wgpu::MemoryHints::default(),
        trace: wgpu::Trace::Off,
    }))
    .context("could not create selftest device")?;

    let renderer = ImageRenderer::new(&device, wgpu::TextureFormat::Rgba8UnormSrgb);

    let (w, h) = (frame.width, frame.height);
    let identity = render_frame(
        &device,
        &queue,
        &renderer,
        &frame,
        w,
        h,
        0,
        CropRect::FULL,
        0.0,
        1.0,
    )?;
    let bright = render_frame(
        &device,
        &queue,
        &renderer,
        &frame,
        w,
        h,
        0,
        CropRect::FULL,
        1.5,
        1.0,
    )?;
    let rotated = render_frame(
        &device,
        &queue,
        &renderer,
        &frame,
        h,
        w,
        1,
        CropRect::FULL,
        0.0,
        1.0,
    )?;
    let cropped = render_frame(
        &device,
        &queue,
        &renderer,
        &frame,
        (w / 2).max(1),
        (h / 2).max(1),
        0,
        CropRect {
            x: 0.0,
            y: 0.0,
            width: 0.5,
            height: 0.5,
        },
        0.0,
        1.0,
    )?;

    let identity_mean = mean(&identity);
    let bright_mean = mean(&bright);
    println!("mean luma: identity={identity_mean:.2}, +1.5EV={bright_mean:.2}");
    if identity_mean < 1.0 {
        bail!("selftest rendered an essentially black frame");
    }
    if bright_mean <= identity_mean + 1.0 {
        bail!(
            "exposure adjustment did not brighten the frame ({identity_mean:.2} -> {bright_mean:.2})"
        );
    }

    // Rotation is a pure UV transform: rotating a 90° step must be pixel-exact
    // (within linear-sampling rounding) against the CPU-rotated coordinate map.
    // Only opaque pixels are compared: the checkerboard behind transparent ones
    // is fixed to the screen and rightly does not rotate.
    let source = &frame.pixels_rgba8;
    let rotation_diff = max_rotation_diff(source, &identity, w, h, &rotated);
    println!("rotation max channel difference: {rotation_diff}");
    if rotation_diff > 4 {
        bail!("90° rotation shader deviates from the expected mapping (max {rotation_diff})");
    }

    // A 50% crop rendered at half size is a 1:1 texel mapping.
    let crop_diff = max_crop_diff(source, &identity, w, h, &cropped);
    println!("crop max channel difference: {crop_diff}");
    if crop_diff > 4 {
        bail!("crop shader deviates from the expected mapping (max {crop_diff})");
    }

    // Every edit at once: what the shader shows must be what export writes
    // (ADR-0009). The crop covers whole texels so the mapping is 1:1.
    let (cw, ch) = ((w / 2).max(1), (h / 2).max(1));
    let edits = EditStack {
        crop: CropRect {
            x: (w / 4) as f32 / w as f32,
            y: (h / 4) as f32 / h as f32,
            width: cw as f32 / w as f32,
            height: ch as f32 / h as f32,
        },
        rotation_quarters: 1,
        exposure_ev: 0.7,
        contrast: 1.3,
        ..Default::default()
    };
    let baked = bake(
        ImageBuf::from_rgba8(w, h, frame.pixels_rgba8.clone())?,
        &edits,
    );
    let (bw, bh) = baked.dimensions();
    let shown = render_frame(
        &device,
        &queue,
        &renderer,
        &frame,
        bw,
        bh,
        edits.rotation_quarters,
        edits.crop,
        edits.exposure_ev,
        edits.contrast,
    )?;
    let export_diff = baked
        .rgba8()
        .as_chunks::<4>()
        .0
        .iter()
        .zip(shown.as_chunks::<4>().0)
        .filter(|(exported, _)| exported[3] == 255)
        .flat_map(|(exported, screen)| (0..3).map(move |c| exported[c].abs_diff(screen[c])))
        .max()
        .unwrap_or(0);
    println!("export max channel difference: {export_diff}");
    if export_diff > 4 {
        bail!("exported pixels differ from the rendered ones (max {export_diff})");
    }

    // Splitting an image into small textures must not show (ADR-0023). Crop
    // and rotation at sizes that make the sampler filter between texels; tone
    // adjustments are left out, because they magnify its rounding.
    let mut tiled_renderer = ImageRenderer::new(&device, wgpu::TextureFormat::Rgba8UnormSrgb);
    tiled_renderer.limit_tiles(97);
    let sizes = [(bw, bh), (bw * 2 / 3 + 1, bh * 2 / 3 + 1), (bw * 3, bh * 3)];
    let mut tile_diff = 0;
    for (width, height) in sizes {
        let [whole, tiled] = [&renderer, &tiled_renderer].map(|renderer| {
            render_frame(
                &device,
                &queue,
                renderer,
                &frame,
                width,
                height,
                edits.rotation_quarters,
                edits.crop,
                0.0,
                1.0,
            )
        });
        tile_diff = whole?
            .iter()
            .zip(&tiled?)
            .map(|(a, b)| a.abs_diff(*b))
            .fold(tile_diff, u8::max);
    }
    println!("tiled max channel difference: {tile_diff}");
    if tile_diff > 2 {
        bail!("an image drawn in tiles differs from a single texture (max {tile_diff})");
    }

    let image = image::RgbaImage::from_raw(frame.width, frame.height, identity)
        .context("readback buffer did not match frame dimensions")?;
    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    image
        .save_with_format(output_path, image::ImageFormat::Png)
        .with_context(|| format!("could not write {}", output_path.display()))?;
    println!("wrote {}", output_path.display());
    Ok(())
}

fn mean(rgba: &[u8]) -> f32 {
    let mut sum = 0.0f64;
    let mut count = 0u64;
    for px in rgba.as_chunks::<4>().0 {
        sum += (f64::from(px[0]) + f64::from(px[1]) + f64::from(px[2])) / 3.0;
        count += 1;
    }
    if count == 0 {
        0.0
    } else {
        (sum / count as f64) as f32
    }
}

#[allow(clippy::too_many_arguments)]
fn render_frame(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    renderer: &ImageRenderer,
    frame: &pica_core::DecodedFrame,
    target_width: u32,
    target_height: u32,
    rotation_quarters: i32,
    crop: CropRect,
    exposure_ev: f32,
    contrast: f32,
) -> Result<Vec<u8>> {
    let width = target_width.max(1);
    let height = target_height.max(1);
    let extent = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };

    let texture = renderer.upload_frame(device, queue, frame, DecodeLevel::FullRes);
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("pica-selftest-target"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());

    let bytes_per_row = aligned_row_bytes(width * 4);
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("pica-selftest-readback"),
        size: u64::from(bytes_per_row) * u64::from(height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("pica-selftest-encoder"),
    });
    renderer.render(
        queue,
        &mut encoder,
        &target_view,
        &texture,
        (width as f32, height as f32),
        [0.0, 0.0, width as f32, height as f32],
        crop,
        rotation_quarters,
        exposure_ev,
        contrast,
    );
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &target,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bytes_per_row),
                rows_per_image: Some(height),
            },
        },
        extent,
    );
    queue.submit([encoder.finish()]);

    let slice = readback.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        let _ = tx.send(result);
    });
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .map_err(|error| anyhow::anyhow!("device poll failed: {error}"))?;
    rx.recv()
        .context("readback channel closed")?
        .context("buffer mapping failed")?;

    let mapped = slice
        .get_mapped_range()
        .map_err(|error| anyhow::anyhow!("could not map readback buffer: {error}"))?;
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for row in 0..height {
        let start = (row * bytes_per_row) as usize;
        let end = start + (width * 4) as usize;
        pixels.extend_from_slice(&mapped[start..end]);
    }
    drop(mapped);
    readback.unmap();
    Ok(pixels)
}

fn max_rotation_diff(
    source: &[u8],
    identity: &[u8],
    width: u32,
    height: u32,
    rotated: &[u8],
) -> u8 {
    let mut max_diff = 0u8;
    for x in 0..height {
        for y in 0..width {
            // rotated(x, y) should equal identity(y, height - 1 - x).
            let src = ((height as usize - 1 - x as usize) * width as usize + y as usize) * 4;
            let dst = ((y as usize) * height as usize + x as usize) * 4;
            if source[src + 3] != 255 {
                continue;
            }
            for c in 0..3 {
                let diff = identity[src + c].abs_diff(rotated[dst + c]);
                max_diff = max_diff.max(diff);
            }
        }
    }
    max_diff
}

fn max_crop_diff(source: &[u8], identity: &[u8], width: u32, height: u32, cropped: &[u8]) -> u8 {
    let half_w = (width / 2).max(1);
    let half_h = (height / 2).max(1);
    let mut max_diff = 0u8;
    for y in 0..half_h {
        for x in 0..half_w {
            let src = ((y as usize) * width as usize + x as usize) * 4;
            let dst = ((y as usize) * half_w as usize + x as usize) * 4;
            if source[src + 3] != 255 {
                continue;
            }
            for c in 0..3 {
                let diff = identity[src + c].abs_diff(cropped[dst + c]);
                max_diff = max_diff.max(diff);
            }
        }
    }
    max_diff
}

fn aligned_row_bytes(row_bytes: u32) -> u32 {
    // wgpu requires copy rows to be a multiple of 256 bytes.
    row_bytes.div_ceil(256) * 256
}

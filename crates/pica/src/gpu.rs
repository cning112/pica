//! GPU resources: surface/device setup, the image pipeline, texture cache.

use std::borrow::Cow;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{Context, Result};
use bytemuck::{Pod, Zeroable};
use lru::LruCache;
use pica_core::{CropRect, DecodeLevel, DecodedFrame};
use winit::window::Window;

use crate::prefetch::CachedCopy;

use wgpu::util::DeviceExt;

/// Dark, slightly blue backdrop for the borderless window.
pub const BACKDROP: wgpu::Color = wgpu::Color {
    r: 0.012,
    g: 0.012,
    b: 0.016,
    a: 1.0,
};

/// Trouble the graphics system reports on its own time.
pub enum Trouble {
    /// The device is gone, with everything made from it (ADR-0024).
    Lost(String),
    /// There was not enough graphics memory for something.
    Full,
    /// Something it was asked to do failed.
    Error(String),
}

/// Everything needed to present frames to one window.
pub struct Gpu {
    pub _instance: wgpu::Instance,
    pub _adapter: wgpu::Adapter,
    pub surface: wgpu::Surface<'static>,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub config: wgpu::SurfaceConfiguration,
    pub format: wgpu::TextureFormat,
    /// Set as soon as the device reports itself lost.
    lost: Arc<AtomicBool>,
}

impl Gpu {
    /// `report` is called, possibly from another thread, when the device is
    /// lost or an operation on it fails.
    pub fn new(
        window: Arc<Window>,
        report: impl Fn(Trouble) + Send + Sync + 'static,
    ) -> Result<Self> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let surface = instance
            .create_surface(window.clone())
            .context("could not create a wgpu surface for the window")?;

        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .context("no compatible GPU adapter found")?;

        let info = adapter.get_info();
        tracing::info!(name = %info.name, backend = ?info.backend, "GPU adapter selected");

        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("pica"),
            required_features: wgpu::Features::empty(),
            // The adapter's own texture limit keeps tiling rare (ADR-0023).
            required_limits: wgpu::Limits {
                max_texture_dimension_2d: adapter.limits().max_texture_dimension_2d,
                ..wgpu::Limits::default()
            },
            experimental_features: wgpu::ExperimentalFeatures::default(),
            memory_hints: wgpu::MemoryHints::default(),
            trace: wgpu::Trace::Off,
        }))
        .context("could not create a wgpu device")?;

        let report = Arc::new(report);
        let lost = Arc::new(AtomicBool::new(false));
        let (flag, tell) = (lost.clone(), report.clone());
        device.set_device_lost_callback(move |reason, message| {
            flag.store(true, Ordering::Release);
            tell(Trouble::Lost(format!("{reason:?}: {message}")));
        });
        // The default handler ends the process.
        device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
            report(match error {
                wgpu::Error::OutOfMemory { .. } => Trouble::Full,
                other => Trouble::Error(other.to_string()),
            });
        }));

        let size = window.inner_size();
        let caps = surface.get_capabilities(&adapter);
        // Prefer a linear (non-sRGB) swapchain: egui writes gamma-encoded UI
        // colours directly, while the image shader encodes sRGB explicitly.
        // This keeps both pipelines correct without a double gamma transform.
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| matches!(f, wgpu::TextureFormat::Bgra8Unorm))
            .or_else(|| {
                caps.formats
                    .iter()
                    .copied()
                    .find(|f| matches!(f, wgpu::TextureFormat::Rgba8Unorm))
            })
            .or_else(|| caps.formats.iter().copied().find(|f| !f.is_srgb()))
            .or_else(|| caps.formats.first().copied())
            .context("surface reports no supported formats")?;

        let mut usage = wgpu::TextureUsages::RENDER_ATTACHMENT;
        if caps.usages.contains(wgpu::TextureUsages::COPY_SRC) {
            usage |= wgpu::TextureUsages::COPY_SRC;
        }
        let config = wgpu::SurfaceConfiguration {
            usage,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 2,
            alpha_mode: caps
                .alpha_modes
                .first()
                .copied()
                .unwrap_or(wgpu::CompositeAlphaMode::Opaque),
            view_formats: Vec::new(),
        };
        surface.configure(&device, &config);

        Ok(Self {
            _instance: instance,
            _adapter: adapter,
            surface,
            device,
            queue,
            config,
            format,
            lost,
        })
    }

    /// Whether the device has gone. Asking lets it report a loss that is
    /// pending; `wait` allows it the time to.
    pub fn is_lost(&self, wait: bool) -> bool {
        let poll = if wait {
            wgpu::PollType::wait_indefinitely()
        } else {
            wgpu::PollType::Poll
        };
        // The answer arrives through the callback, not the result.
        let _ = self.device.poll(poll);
        self.lost.load(Ordering::Acquire)
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        if width == self.config.width && height == self.config.height {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.device, &self.config);
    }

    pub fn reconfigure(&self) {
        self.surface.configure(&self.device, &self.config);
    }

    pub fn screen_size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
struct ImageUniforms {
    /// Physical viewport size in pixels.
    screen: [f32; 4],
    /// Image rectangle: x, y, width, height in physical pixels.
    rect: [f32; 4],
    /// Normalized crop: x, y, width, height.
    crop: [f32; 4],
    /// cos/sin of the *negative* display rotation.
    rot: [f32; 4],
    /// exposure_ev, contrast, unused, unused.
    params: [f32; 4],
}

/// Which part of the whole image one texture holds and draws.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Debug)]
struct TileUniforms {
    /// Image coordinates this tile draws: min x, min y, max x, max y.
    owned: [f32; 4],
    /// Image coordinates of the texture's origin, and the scale to its own.
    place: [f32; 4],
}

/// How one side of an image is split between textures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
    /// First texel drawn from this texture, and one past the last.
    drawn: (u32, u32),
    /// First texel stored and how many: those drawn and a border of one.
    start: u32,
    length: u32,
}

/// Splits `size` texels into spans no longer than `max`, which is at least 3.
fn spans(size: u32, max: u32) -> Vec<Span> {
    if size <= max {
        return vec![Span {
            drawn: (0, size),
            start: 0,
            length: size,
        }];
    }
    let step = max - 2;
    (0..size.div_ceil(step))
        .map(|index| {
            let from = index * step;
            let to = (from + step).min(size);
            let start = from.saturating_sub(1);
            Span {
                drawn: (from, to),
                start,
                length: (to + 1).min(size) - start,
            }
        })
        .collect()
}

/// The drawn range of a span in image coordinates. The outer tiles also take
/// the image's edges, however they round.
fn drawn_range(span: Span, size: u32) -> (f32, f32) {
    let (from, to) = span.drawn;
    let at = |texel: u32| texel as f32 / size as f32;
    (
        if from == 0 { -1.0 } else { at(from) },
        if to == size { 2.0 } else { at(to) },
    )
}

/// A decoded frame uploaded to the GPU, as one texture or several.
pub struct CachedTexture {
    /// A bind group for each tile; it keeps its texture alive.
    tiles: Vec<wgpu::BindGroup>,
    /// Dimensions of the uploaded frame.
    pub width: u32,
    pub height: u32,
    /// Dimensions of the decoded frame, for view geometry.
    pub image_width: u32,
    pub image_height: u32,
    pub level: DecodeLevel,
    pub bytes: u64,
}

/// Uploads frames and draws them in linear light.
pub struct ImageRenderer {
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniforms: wgpu::Buffer,
    /// True when the target is a linear format and the shader must encode sRGB.
    encode_output: bool,
    /// Longest side of one texture.
    max_tile: u32,
}

impl ImageRenderer {
    pub fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pica-image-shader"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(include_str!("shaders/image.wgsl"))),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pica-image-bind-group-layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });

        let uniforms = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("pica-image-uniforms"),
            contents: bytemuck::bytes_of(&ImageUniforms::default()),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("pica-image-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            lod_min_clamp: 0.0,
            lod_max_clamp: 0.0,
            compare: None,
            anisotropy_clamp: 1,
            border_color: None,
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pica-image-pipeline-layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("pica-image-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });

        Self {
            pipeline,
            bind_group_layout,
            sampler,
            uniforms,
            encode_output: !target_format.is_srgb(),
            max_tile: device.limits().max_texture_dimension_2d.max(3),
        }
    }

    /// Tiles smaller than the device needs, so the self-test can try them.
    pub fn limit_tiles(&mut self, max: u32) {
        self.max_tile = max.clamp(3, self.max_tile);
    }

    /// Uploads a decoded frame as sRGB textures: one, unless it is larger
    /// than a texture can be (ADR-0023).
    pub fn upload_frame(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &DecodedFrame,
        level: DecodeLevel,
    ) -> CachedTexture {
        let columns = spans(frame.width, self.max_tile);
        let tiles = spans(frame.height, self.max_tile)
            .into_iter()
            .flat_map(|row| columns.iter().map(move |column| (*column, row)))
            .map(|(column, row)| self.upload_tile(device, queue, frame, column, row))
            .collect();

        let (logical_width, logical_height) = frame.logical_dimensions();
        CachedTexture {
            tiles,
            width: frame.width,
            height: frame.height,
            image_width: logical_width,
            image_height: logical_height,
            level,
            bytes: u64::from(frame.width) * u64::from(frame.height) * 4,
        }
    }

    fn upload_tile(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &DecodedFrame,
        column: Span,
        row: Span,
    ) -> wgpu::BindGroup {
        let size = wgpu::Extent3d {
            width: column.length,
            height: row.length,
            depth_or_array_layers: 1,
        };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pica-frame"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let first = u64::from(row.start) * u64::from(frame.width) + u64::from(column.start);
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &frame.pixels_rgba8,
            wgpu::TexelCopyBufferLayout {
                offset: first * 4,
                bytes_per_row: Some(frame.width * 4),
                rows_per_image: Some(row.length),
            },
            size,
        );

        let (left, right) = drawn_range(column, frame.width);
        let (top, bottom) = drawn_range(row, frame.height);
        let place = |span: Span, side: u32| {
            (
                span.start as f32 / side as f32,
                side as f32 / span.length as f32,
            )
        };
        let (x, x_scale) = place(column, frame.width);
        let (y, y_scale) = place(row, frame.height);
        let tile = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("pica-tile-uniforms"),
            contents: bytemuck::bytes_of(&TileUniforms {
                owned: [left, top, right, bottom],
                place: [x, y, x_scale, y_scale],
            }),
            usage: wgpu::BufferUsages::UNIFORM,
        });

        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pica-frame-bind-group"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniforms.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: tile.as_entire_binding(),
                },
            ],
        })
    }

    /// Clears the target to the backdrop colour.
    pub fn clear(&self, encoder: &mut wgpu::CommandEncoder, target: &wgpu::TextureView) {
        let attachments = [Some(wgpu::RenderPassColorAttachment {
            view: target,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(BACKDROP),
                store: wgpu::StoreOp::Store,
            },
        })];
        let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("pica-clear-pass"),
            color_attachments: &attachments,
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }

    /// Draws one image. The fragment shader applies exposure and contrast in
    /// linear light, then the sRGB target encodes for the display.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        texture: &CachedTexture,
        screen: (f32, f32),
        rect: [f32; 4],
        crop: CropRect,
        rotation_quarters: i32,
        exposure_ev: f32,
        contrast: f32,
    ) {
        let angle = -(rotation_quarters as f32) * std::f32::consts::FRAC_PI_2;
        let (sin, cos) = angle.sin_cos();
        let uniforms = ImageUniforms {
            screen: [screen.0, screen.1, 0.0, 0.0],
            rect,
            crop: [crop.x, crop.y, crop.width, crop.height],
            rot: [cos, sin, 0.0, 0.0],
            params: [
                exposure_ev,
                contrast,
                if self.encode_output { 1.0 } else { 0.0 },
                0.0,
            ],
        };
        queue.write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&uniforms));

        let attachments = [Some(wgpu::RenderPassColorAttachment {
            view: target,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(BACKDROP),
                store: wgpu::StoreOp::Store,
            },
        })];
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("pica-image-pass"),
            color_attachments: &attachments,
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipeline);
        for tile in &texture.tiles {
            pass.set_bind_group(0, tile, &[]);
            pass.draw(0..6, 0..1);
        }
    }
}

/// LRU cache of uploaded textures with both entry-count and byte budgets.
pub struct TextureCache {
    cache: LruCache<u64, CachedTexture>,
    bytes: u64,
    max_bytes: u64,
    max_entries: usize,
}

impl TextureCache {
    pub fn new(max_bytes: u64, max_entries: usize) -> Self {
        Self {
            cache: LruCache::new(NonZeroUsize::new(max_entries.max(1)).expect("max_entries >= 1")),
            bytes: 0,
            max_bytes,
            max_entries: max_entries.max(1),
        }
    }

    pub fn with_default_budget() -> Self {
        // Roughly five 24 MP full-resolution frames, or hundreds of previews.
        Self::new(256 * 1024 * 1024, 5)
    }

    pub fn len(&self) -> usize {
        self.cache.len()
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    pub fn get(&mut self, id: &u64) -> Option<&CachedTexture> {
        self.cache.get(id)
    }

    /// Quality of the uploaded texture, for resize-aware re-decoding.
    pub fn cached_copy(&self, id: &u64) -> Option<CachedCopy> {
        self.cache.peek(id).map(|texture| CachedCopy {
            level: texture.level,
            long_edge: texture.width.max(texture.height),
            source: (texture.image_width, texture.image_height),
        })
    }

    /// Logical (full-resolution, oriented) image dimensions for view sizing.
    pub fn logical_dimensions(&self, id: &u64) -> Option<(u32, u32)> {
        self.cache
            .peek(id)
            .map(|texture| (texture.image_width, texture.image_height))
    }

    /// Inserts a texture, protecting `protect` (normally the current image)
    /// from eviction unless it is the only entry left.
    pub fn insert(&mut self, id: u64, texture: CachedTexture, protect: Option<u64>) {
        let size = texture.bytes;
        if let Some(protect) = protect {
            // Make the protected entry most-recently-used before eviction runs.
            let _ = self.cache.get(&protect);
        }
        if let Some((_, old)) = self.cache.push(id, texture) {
            self.bytes = self.bytes.saturating_sub(old.bytes);
        }
        self.bytes = self.bytes.saturating_add(size);

        while self.cache.len() > 1
            && (self.cache.len() > self.max_entries || self.bytes > self.max_bytes)
        {
            if let Some((_, old)) = self.cache.pop_lru() {
                self.bytes = self.bytes.saturating_sub(old.bytes);
            } else {
                break;
            }
        }
    }

    pub fn clear(&mut self) {
        self.cache.clear();
        self.bytes = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_draw_every_texel_once_within_the_limit() {
        for (size, max) in [(1, 3), (8, 8), (9, 8), (100, 7), (16_385, 16_384)] {
            let spans = spans(size, max);
            let mut next = 0;
            for span in &spans {
                assert_eq!(span.drawn.0, next, "{size}/{max}");
                next = span.drawn.1;
                assert!(span.length <= max, "{size}/{max}: {span:?}");
                // A border on every side that has a neighbour.
                assert_eq!(span.start, span.drawn.0.saturating_sub(1));
                assert_eq!(span.start + span.length, (span.drawn.1 + 1).min(size));
            }
            assert_eq!(next, size);
        }
    }
}

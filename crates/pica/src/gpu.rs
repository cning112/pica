//! GPU resources: surface/device setup, the image pipeline, texture cache.

use std::borrow::Cow;
use std::num::NonZeroUsize;
use std::sync::Arc;

use anyhow::{Context, Result};
use bytemuck::{Pod, Zeroable};
use lru::LruCache;
use pica_core::{CropRect, DecodeLevel, DecodedFrame, ImageBuf};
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

/// Everything needed to present frames to one window.
pub struct Gpu {
    pub _instance: wgpu::Instance,
    pub _adapter: wgpu::Adapter,
    pub surface: wgpu::Surface<'static>,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub config: wgpu::SurfaceConfiguration,
    pub format: wgpu::TextureFormat,
}

impl Gpu {
    pub fn new(window: Arc<Window>) -> Result<Self> {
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
            required_limits: wgpu::Limits::default(),
            experimental_features: wgpu::ExperimentalFeatures::default(),
            memory_hints: wgpu::MemoryHints::default(),
            trace: wgpu::Trace::Off,
        }))
        .context("could not create a wgpu device")?;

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
        })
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

/// A decoded frame uploaded to the GPU, plus the bind group that samples it.
pub struct CachedTexture {
    /// Kept alive alongside the view/bind group.
    #[allow(dead_code)]
    pub texture: wgpu::Texture,
    #[allow(dead_code)]
    pub view: wgpu::TextureView,
    pub bind_group: wgpu::BindGroup,
    /// Texture dimensions (may be capped by the device limit).
    #[allow(dead_code)]
    pub width: u32,
    #[allow(dead_code)]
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
        }
    }

    /// Uploads a decoded frame as an sRGB texture. Oversized images are first
    /// downscaled to the device's maximum texture dimension.
    pub fn upload_frame(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &DecodedFrame,
        level: DecodeLevel,
    ) -> CachedTexture {
        let max_dim = device.limits().max_texture_dimension_2d.max(1);
        let mut width = frame.width;
        let mut height = frame.height;
        let mut pixels: Cow<'_, [u8]> = Cow::Borrowed(&frame.pixels_rgba8);

        if width > max_dim || height > max_dim {
            let image = ImageBuf::from_rgba8(frame.width, frame.height, frame.pixels_rgba8.clone())
                .expect("decoded frame has a consistent RGBA buffer")
                .downscaled_to_fit(max_dim);
            width = image.width();
            height = image.height();
            pixels = Cow::Owned(image.into_rgba8());
        }

        let size = wgpu::Extent3d {
            width,
            height,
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
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            size,
        );

        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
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
            ],
        });

        let (logical_width, logical_height) = frame.logical_dimensions();
        CachedTexture {
            texture,
            view,
            bind_group,
            width,
            height,
            image_width: logical_width,
            image_height: logical_height,
            level,
            bytes: u64::from(width) * u64::from(height) * 4,
        }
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
        pass.set_bind_group(0, &texture.bind_group, &[]);
        pass.draw(0..6, 0..1);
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

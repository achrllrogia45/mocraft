//! Offscreen wgpu compositor: one full-screen render pass per visible layer.
//! No window or surface is needed; the result is copied back into a [`Surface`].

use std::borrow::Cow;
use std::sync::{Arc, Mutex};

use mocraft_core::{BlendMode, Document};
use mocraft_raster::Surface;

use crate::{Compositor, LayerPixels, RenderError};

const SHADER: &str = include_str!("composite.wgsl");
const TEXTURE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const ROW_ALIGN: u32 = 256;
const LAYER_PARAMS_BYTES: u64 = 64 * 16 + 16;
// shortcut: fixed 256 MiB working-set cap on top of the adapter buffer limit;
// raise or make configurable when large multi-layer documents need GPU compositing.
const MAX_GPU_BYTES: u64 = 256 * 1024 * 1024;

/// Working-set budget derived from device limits. Compositing fails with
/// [`RenderError::OverBudget`] when a document dimension exceeds `max_dimension`
/// or when the two ping-pong targets, every visible layer surface, and the
/// readback buffer together exceed `max_bytes`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GpuBudget {
    max_dimension: u32,
    max_bytes: u64,
}

impl GpuBudget {
    fn from_limits(limits: &wgpu::Limits) -> Self {
        Self {
            max_dimension: limits.max_texture_dimension_2d,
            max_bytes: limits.max_buffer_size.min(MAX_GPU_BYTES),
        }
    }
}

/// wgpu-backed compositor. `compose` renders into offscreen textures and reads
/// the result back as straight-alpha RGBA8, matching [`crate::compose`] byte for byte.
/// Clones share one device and serialize GPU submissions.
#[derive(Clone)]
pub struct GpuCompositor {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    budget: GpuBudget,
    lost: Arc<Mutex<Option<String>>>,
    guard: Arc<Mutex<()>>,
}

impl GpuCompositor {
    /// Create a compositor on the best available adapter.
    ///
    /// # Errors
    ///
    /// Returns [`RenderError::NoAdapter`] when no adapter is enumerated and
    /// [`RenderError::Backend`] when the device or pipeline cannot be created.
    pub fn new() -> Result<Self, RenderError> {
        Self::with_backends(wgpu::Backends::all())
    }

    fn with_backends(backends: wgpu::Backends) -> Result<Self, RenderError> {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = backends;
        let instance = wgpu::Instance::new(descriptor);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::None,
            force_fallback_adapter: false,
            compatible_surface: None,
            apply_limit_buckets: false,
        }))
        .map_err(|_| RenderError::NoAdapter)?;

        let limits = adapter.limits();
        let budget = GpuBudget::from_limits(&limits);
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("mocraft-gpu"),
            required_features: wgpu::Features::empty(),
            required_limits: limits,
            ..Default::default()
        }))
        .map_err(|error| RenderError::Backend(format!("cannot create GPU device: {error}")))?;

        let lost: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        {
            let lost = Arc::clone(&lost);
            device.set_device_lost_callback(move |reason, message| {
                record_failure(&lost, format!("{reason:?}: {message}"));
            });
        }
        {
            let lost = Arc::clone(&lost);
            device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
                record_failure(&lost, error.to_string());
            }));
        }

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("mocraft-composite"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(SHADER)),
        });
        let compilation = pollster::block_on(shader.get_compilation_info());
        if let Some(message) = compilation
            .messages
            .iter()
            .find(|message| message.message_type == wgpu::CompilationMessageType::Error)
        {
            let line = message.location.map_or(0, |location| location.line_number);
            return Err(RenderError::Backend(format!(
                "shader line {line}: {}",
                message.message
            )));
        }
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("mocraft-composite-layout"),
            entries: &[
                texture_entry(0),
                texture_entry(1),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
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
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("mocraft-composite-pipeline-layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("mocraft-composite-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: TEXTURE_FORMAT,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        if let Some(reason) = lost.lock().ok().and_then(|slot| slot.clone()) {
            return Err(RenderError::Backend(reason));
        }

        Ok(Self {
            device,
            queue,
            pipeline,
            bind_group_layout,
            budget,
            lost,
            guard: Arc::new(Mutex::new(())),
        })
    }

    fn create_texture(&self, width: u32, height: u32, usage: wgpu::TextureUsages) -> wgpu::Texture {
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("mocraft-composite-texture"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: TEXTURE_FORMAT,
            usage,
            view_formats: &[],
            texture_binding_view_dimension: None,
        })
    }

    fn check_lost(&self) -> Result<(), RenderError> {
        check_lost_slot(&self.lost)
    }
}

fn check_lost_slot(slot: &Mutex<Option<String>>) -> Result<(), RenderError> {
    let reason = slot.lock().ok().and_then(|entry| entry.clone());
    match reason {
        Some(reason) => Err(RenderError::DeviceLost(reason)),
        None => Ok(()),
    }
}

impl Compositor for GpuCompositor {
    fn compose(&self, document: &Document, pixels: &LayerPixels) -> Result<Surface, RenderError> {
        let _guard = self
            .guard
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.check_lost()?;
        let size = document.size();
        if size.width == 0 || size.height == 0 {
            return Ok(Surface::new(size.width, size.height));
        }

        let mut layers = Vec::new();
        for layer in document.layers() {
            if !layer.visible() {
                continue;
            }
            let Some(source) = pixels.get(layer.id()) else {
                continue;
            };
            if source.width() == 0 || source.height() == 0 {
                continue;
            }
            layers.push((layer.blend_mode(), layer.opacity(), source));
        }

        let layer_sizes: Vec<(u32, u32)> = layers
            .iter()
            .map(|(_, _, source)| (source.width(), source.height()))
            .collect();
        validate_budget(&self.budget, (size.width, size.height), &layer_sizes)?;

        let padded_row = (size.width * 4).div_ceil(ROW_ALIGN) * ROW_ALIGN;
        let target_usage = wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC;
        let first = self.create_texture(size.width, size.height, target_usage);
        let second = self.create_texture(size.width, size.height, target_usage);
        let first_view = first.create_view(&Default::default());
        let second_view = second.create_view(&Default::default());
        let mut current = (&first, &first_view);
        let mut other = (&second, &second_view);

        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("mocraft-readback"),
            size: u64::from(padded_row) * u64::from(size.height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("mocraft-composite"),
            });
        {
            let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("mocraft-clear"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: current.1,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
        }

        // shortcut: fresh upload textures and a uniform buffer per layer per compose;
        // add caching when interactive frame rate becomes the bottleneck.
        let mut keep_resources = Vec::with_capacity(layers.len());
        for (mode, opacity, source) in &layers {
            let width = source.width().min(size.width);
            let height = source.height().min(size.height);
            let source_texture = self.create_texture(
                width,
                height,
                wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            );
            let source_view = source_texture.create_view(&Default::default());
            let rgba = source.to_rgba();
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &source_texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &rgba,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(source.width() * 4),
                    rows_per_image: Some(height),
                },
                wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
            );
            let params = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("mocraft-layer-params"),
                size: LAYER_PARAMS_BYTES,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.queue
                .write_buffer(&params, 0, &layer_params(*mode, *opacity));
            let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("mocraft-composite-bind-group"),
                layout: &self.bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(current.1),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&source_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: params.as_entire_binding(),
                    },
                ],
            });
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("mocraft-layer-pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: other.1,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &bind_group, &[]);
                pass.draw(0..3, 0..1);
            }
            // Keep every recorded resource alive until the submission completes.
            keep_resources.push((source_texture, source_view, params, bind_group));
            std::mem::swap(&mut current, &mut other);
        }

        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: current.0,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row),
                    rows_per_image: Some(size.height),
                },
            },
            wgpu::Extent3d {
                width: size.width,
                height: size.height,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit(Some(encoder.finish()));

        let slice = readback.slice(..);
        let mapped: Arc<Mutex<Option<Result<(), wgpu::BufferAsyncError>>>> =
            Arc::new(Mutex::new(None));
        {
            let mapped = Arc::clone(&mapped);
            slice.map_async(wgpu::MapMode::Read, move |result| {
                if let Ok(mut slot) = mapped.lock() {
                    *slot = Some(result);
                }
            });
        }
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|error| RenderError::DeviceLost(format!("GPU poll failed: {error}")))?;
        self.check_lost()?;
        let map_result = mapped.lock().ok().and_then(|mut slot| slot.take());
        match map_result {
            Some(Ok(())) => {}
            Some(Err(error)) => {
                return Err(RenderError::DeviceLost(format!("readback failed: {error}")));
            }
            None => {
                return Err(RenderError::DeviceLost(
                    "readback did not complete".to_owned(),
                ));
            }
        }
        let row_bytes = (size.width * 4) as usize;
        let padded = padded_row as usize;
        let mut out = Vec::with_capacity(row_bytes * size.height as usize);
        {
            let data = slice.get_mapped_range().map_err(|error| {
                RenderError::Backend(format!("mapped readback unavailable: {error}"))
            })?;
            for row in data.chunks_exact(padded).take(size.height as usize) {
                out.extend_from_slice(&row[..row_bytes]);
            }
        }
        readback.unmap();
        Surface::from_rgba(size.width, size.height, &out)
            .ok_or_else(|| RenderError::Backend("readback size mismatch".to_owned()))
    }
}

fn texture_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn record_failure(slot: &Mutex<Option<String>>, reason: String) {
    if let Ok(mut entry) = slot.lock()
        && entry.is_none()
    {
        *entry = Some(reason);
    }
}

fn validate_budget(
    budget: &GpuBudget,
    document: (u32, u32),
    layers: &[(u32, u32)],
) -> Result<(), RenderError> {
    let (width, height) = document;
    if width > budget.max_dimension || height > budget.max_dimension {
        return Err(RenderError::OverBudget(format!(
            "document {width}x{height} exceeds max texture dimension {}",
            budget.max_dimension
        )));
    }
    let doc_bytes = u64::from(width) * u64::from(height) * 4;
    let layer_bytes: u64 = layers
        .iter()
        .map(|&(w, h)| u64::from(w) * u64::from(h) * 4)
        .sum();
    let padded_row = (u64::from(width) * 4).div_ceil(u64::from(ROW_ALIGN)) * u64::from(ROW_ALIGN);
    let readback_bytes = padded_row * u64::from(height);
    let total = doc_bytes * 2 + layer_bytes + readback_bytes;
    if total > budget.max_bytes {
        return Err(RenderError::OverBudget(format!(
            "compositing needs {total} bytes, budget is {} bytes",
            budget.max_bytes
        )));
    }
    Ok(())
}

fn mode_code(mode: BlendMode) -> u32 {
    match mode {
        BlendMode::Normal => 0,
        BlendMode::Multiply => 1,
        BlendMode::Screen => 2,
        BlendMode::Erase => 3,
    }
}

fn alpha_table(opacity: f32) -> [u32; 256] {
    let opacity = opacity.clamp(0.0, 1.0);
    let mut table = [0u32; 256];
    for (alpha, slot) in table.iter_mut().enumerate() {
        *slot = (alpha as f32 * opacity).round().clamp(0.0, 255.0) as u32;
    }
    table
}

fn layer_params(mode: BlendMode, opacity: f32) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(LAYER_PARAMS_BYTES as usize);
    for value in alpha_table(opacity) {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes.extend_from_slice(&mode_code(mode).to_le_bytes());
    bytes.extend_from_slice(&[0u8; 12]);
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compose;
    use mocraft_core::{Color, Size};
    use std::sync::OnceLock;

    fn gpu_or_skip() -> Option<GpuCompositor> {
        static GPU: OnceLock<Result<GpuCompositor, RenderError>> = OnceLock::new();
        match GPU.get_or_init(GpuCompositor::new) {
            Ok(gpu) => Some(gpu.clone()),
            Err(RenderError::NoAdapter) => {
                assert!(
                    std::env::var_os("MOCRAFT_REQUIRE_GPU").is_none(),
                    "MOCRAFT_REQUIRE_GPU is set but no GPU adapter was found"
                );
                eprintln!("skipping GPU test: no adapter");
                None
            }
            Err(error) => panic!("unexpected GPU init failure: {error}"),
        }
    }

    fn pattern(seed: u32, x: u32, y: u32) -> Color {
        Color::rgba(
            ((x * 37 + y * 11 + seed * 53) % 256) as u8,
            ((x * 13 + y * 53 + seed * 29) % 256) as u8,
            ((x * 29 + y * 7 + seed * 17) % 256) as u8,
            ((x * 17 + y * 23 + seed * 41) % 256) as u8,
        )
    }

    fn filled(width: u32, height: u32, seed: u32) -> Surface {
        let mut surface = Surface::new(width, height);
        for y in 0..height {
            for x in 0..width {
                surface.set(x as i32, y as i32, pattern(seed, x, y));
            }
        }
        surface
    }

    #[test]
    fn gpu_matches_software_on_synthetic_scene() {
        let Some(gpu) = gpu_or_skip() else { return };
        let (width, height) = (24, 16);
        let mut document = Document::new("scene", Size::new(width, height));
        let base = document.active_layer_id().unwrap();
        let multiply = document.add_layer("multiply").unwrap();
        let screen = document.add_layer("screen").unwrap();
        let erase = document.add_layer("erase").unwrap();
        let normal = document.add_layer("normal").unwrap();
        let hidden = document.add_layer("hidden").unwrap();
        let _empty = document.add_layer("empty").unwrap();
        document
            .set_blend_mode(multiply, BlendMode::Multiply)
            .unwrap();
        document.set_layer_opacity(multiply, 0.85).unwrap();
        document.set_blend_mode(screen, BlendMode::Screen).unwrap();
        document.set_layer_opacity(screen, 0.6).unwrap();
        document.set_blend_mode(erase, BlendMode::Erase).unwrap();
        document.set_layer_opacity(erase, 0.5).unwrap();
        document.set_layer_opacity(normal, 0.7).unwrap();
        document.set_layer_visible(hidden, false).unwrap();

        let mut pixels = LayerPixels::new();
        pixels.set(base, filled(width, height, 1));
        pixels.set(multiply, filled(width, height, 2));
        pixels.set(screen, filled(width, height, 3));
        pixels.set(erase, filled(width, height, 4));
        pixels.set(normal, filled(width, height, 5));
        pixels.set(hidden, filled(width, height, 6));

        let expected = compose(&document, &pixels);
        let actual = gpu.compose(&document, &pixels).expect("gpu compose");
        assert_eq!((actual.width(), actual.height()), (width, height));
        for y in 0..height as i32 {
            for x in 0..width as i32 {
                assert_eq!(actual.get(x, y), expected.get(x, y), "pixel ({x}, {y})");
            }
        }
    }

    #[test]
    fn gpu_empty_document_is_transparent() {
        let Some(gpu) = gpu_or_skip() else { return };
        let document = Document::new("empty", Size::new(3, 2));
        let actual = gpu
            .compose(&document, &LayerPixels::new())
            .expect("gpu compose");
        assert_eq!(actual, compose(&document, &LayerPixels::new()));
    }

    #[test]
    fn empty_backend_set_reports_no_adapter() {
        let result = GpuCompositor::with_backends(wgpu::Backends::empty());
        assert_eq!(result.err(), Some(RenderError::NoAdapter));
    }

    #[test]
    fn budget_rejects_oversized_dimension() {
        let budget = GpuBudget {
            max_dimension: 4,
            max_bytes: 1 << 20,
        };
        let error = validate_budget(&budget, (5, 4), &[]).unwrap_err();
        assert!(matches!(error, RenderError::OverBudget(_)));
        assert!(validate_budget(&budget, (4, 4), &[]).is_ok());
    }

    #[test]
    fn budget_rejects_excess_bytes_and_counts_layers() {
        let doc_bytes: u64 = 2 * 2 * 4;
        let readback: u64 = u64::from(ROW_ALIGN) * 2;
        let exact = doc_bytes * 2 + readback;
        let budget = GpuBudget {
            max_dimension: 100,
            max_bytes: exact,
        };
        assert!(validate_budget(&budget, (2, 2), &[]).is_ok());
        let error = validate_budget(&budget, (2, 2), &[(2, 2)]).unwrap_err();
        assert!(matches!(error, RenderError::OverBudget(_)));
    }

    #[test]
    fn gpu_rejects_document_over_budget() {
        let Some(gpu) = gpu_or_skip() else { return };
        let width = gpu.budget.max_dimension.saturating_add(1);
        let document = Document::new("huge", Size::new(width, 1));
        let mut pixels = LayerPixels::new();
        pixels.set(document.active_layer_id().unwrap(), Surface::new(width, 1));
        let error = gpu.compose(&document, &pixels).unwrap_err();
        assert!(matches!(error, RenderError::OverBudget(_)), "got {error:?}");
    }

    #[test]
    fn recorded_device_loss_surfaces_as_typed_error() {
        let slot = Mutex::new(None);
        record_failure(&slot, "adapter removed".to_owned());
        let error = check_lost_slot(&slot).unwrap_err();
        assert!(
            matches!(error, RenderError::DeviceLost(ref reason) if reason.contains("adapter removed")),
            "got {error:?}"
        );
    }
}

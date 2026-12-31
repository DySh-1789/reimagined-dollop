use crate::context::{GpuContext, RenderError};
use crate::effects::LayerUniform;
use crate::readback::YuvReadback;
use crate::upload::{FrameUploader, UploadedFrame};
use crate::wgpu;
use kadr_core::{
    BlendMode, ClipEffectsParams, ColorRange, ColorSpace, PixelFormat, Transform, TransitionKind,
    VideoFrame,
};
use std::collections::HashMap;

const TRANSITION_IDLE_FRAMES_RELEASE: u32 = 120;

const ADDITIVE_BLEND: wgpu::BlendState = wgpu::BlendState {
    color: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    },
    alpha: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    },
};

const BLEND_MODE_COUNT: usize = 7;

fn uses_shader_blend(mode: BlendMode) -> bool {
    matches!(
        mode,
        BlendMode::Overlay | BlendMode::Darken | BlendMode::Lighten
    )
}

fn blend_state_for_mode(mode: BlendMode) -> wgpu::BlendState {
    let alpha_over = wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    };
    match mode {
        BlendMode::Normal => wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
        // Note: exact W3C premultiplied Multiply is `src*dst + src*(1-dst.a) + dst*(1-src.a)`.
        // Fixed-function blending only supports two terms; this preserves `dst*(1-src.a)` and
        // multiplies `src*dst`. Exact `src*(1-dst.a)` over transparent destinations requires
        // shader-level blending.
        BlendMode::Multiply => wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::Dst,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: alpha_over,
        },
        BlendMode::Screen => wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::OneMinusDst,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: alpha_over,
        },
        BlendMode::Add => wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: alpha_over,
        },
        // Overlay, Darken, and Lighten are composited via `blend_mode.wgsl` with exact W3C
        // premultiplied math; these fixed-function entries are never dispatched directly.
        BlendMode::Overlay | BlendMode::Darken | BlendMode::Lighten => {
            wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING
        }
    }
}

fn create_blend_pipelines(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    target_format: wgpu::TextureFormat,
) -> [wgpu::RenderPipeline; BLEND_MODE_COUNT] {
    let modes = [
        (BlendMode::Normal, "comp_pipe_normal"),
        (BlendMode::Multiply, "comp_pipe_multiply"),
        (BlendMode::Screen, "comp_pipe_screen"),
        (BlendMode::Overlay, "comp_pipe_overlay"),
        (BlendMode::Add, "comp_pipe_add"),
        (BlendMode::Darken, "comp_pipe_darken"),
        (BlendMode::Lighten, "comp_pipe_lighten"),
    ];
    modes.map(|(mode, label)| {
        debug_assert_eq!(mode.to_u32() as usize, {
            match mode {
                BlendMode::Normal => 0,
                BlendMode::Multiply => 1,
                BlendMode::Screen => 2,
                BlendMode::Overlay => 3,
                BlendMode::Add => 4,
                BlendMode::Darken => 5,
                BlendMode::Lighten => 6,
            }
        });
        create_fullscreen_pipeline(
            device,
            label,
            layout,
            shader,
            target_format,
            blend_state_for_mode(mode),
        )
    })
}

#[derive(Clone, Debug)]
pub struct LayerClipInput<'a> {
    pub frame: &'a VideoFrame,
    pub transform: Transform,
    pub base_rotation_deg: i32,
    pub opacity: f32,
    pub color_adjust: (f32, f32, f32),
    pub effects: ClipEffectsParams,
}

#[derive(Clone, Debug)]
pub enum RenderLayer<'a> {
    Single(LayerClipInput<'a>),
    Transition {
        left: LayerClipInput<'a>,
        right: LayerClipInput<'a>,
        progress: f32,
        kind: TransitionKind,
    },
}

/// Returns `true` when `clip` has default effects (`BlendMode::Normal`, no crop, flip, blur,
/// sharpen, chroma key, lift/gamma/gain, hue shift, white balance, or vignette) and neutral
/// color adjustments (`brightness == 0`, `contrast == 1`, `saturation == 1`).
#[inline]
pub fn clip_uses_fast_path(clip: &LayerClipInput<'_>) -> bool {
    let (brightness, contrast, saturation) = clip.color_adjust;
    clip.effects.is_default()
        && brightness.abs() <= 1e-5
        && (contrast - 1.0).abs() <= 1e-5
        && (saturation - 1.0).abs() <= 1e-5
}

/// Returns `true` when `layer` can be rendered with the lightweight fast-path pipeline
/// (single clip with default effects, neutral color adjustments, and no active GPU transition).
#[inline]
pub fn layer_uses_fast_path(layer: &RenderLayer<'_>) -> bool {
    match layer {
        RenderLayer::Single(clip) => clip_uses_fast_path(clip),
        RenderLayer::Transition { .. } => false,
    }
}

struct RenderTarget {
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

impl RenderTarget {
    fn new(
        device: &wgpu::Device,
        label: &str,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
        usage: wgpu::TextureUsages,
    ) -> Self {
        Self::new_with_view_formats(device, label, width, height, format, usage, &[])
    }

    fn new_with_view_formats(
        device: &wgpu::Device,
        label: &str,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
        usage: wgpu::TextureUsages,
        view_formats: &[wgpu::TextureFormat],
    ) -> Self {
        let width = width.max(1);
        let height = height.max(1);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats,
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            width,
            height,
            format,
            texture,
            view,
        }
    }

    fn ensure_size(
        &mut self,
        device: &wgpu::Device,
        label: &str,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
        usage: wgpu::TextureUsages,
    ) -> bool {
        self.ensure_size_with_view_formats(device, label, width, height, format, usage, &[])
    }

    #[allow(clippy::too_many_arguments)]
    fn ensure_size_with_view_formats(
        &mut self,
        device: &wgpu::Device,
        label: &str,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
        usage: wgpu::TextureUsages,
        view_formats: &[wgpu::TextureFormat],
    ) -> bool {
        if self.width != width || self.height != height || self.format != format {
            *self = Self::new_with_view_formats(
                device,
                label,
                width,
                height,
                format,
                usage,
                view_formats,
            );
            true
        } else {
            false
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum CompositorPrecision {
    #[default]
    Linear16Float,
    /// 8-bit sRGB linear-hardware-converted render targets (`Rgba8UnormSrgb`): half the VRAM of
    /// `Rgba16Float` for low-VRAM iGPUs (2 GB or less) and fallback adapters without float16 filtering.
    Compact8Unorm,
}

impl CompositorPrecision {
    pub fn texture_format(self) -> wgpu::TextureFormat {
        match self {
            Self::Linear16Float => wgpu::TextureFormat::Rgba16Float,
            Self::Compact8Unorm => wgpu::TextureFormat::Rgba8UnormSrgb,
        }
    }
}

fn create_canvas_target(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    precision: CompositorPrecision,
    supports_view_formats: bool,
) -> (RenderTarget, Option<wgpu::TextureView>) {
    let fmt = precision.texture_format();
    match precision {
        CompositorPrecision::Linear16Float => {
            let usage = wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC;
            let rt = RenderTarget::new(device, "kadr_canvas", width, height, fmt, usage);
            (rt, None)
        }
        CompositorPrecision::Compact8Unorm => {
            let usage = wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC;
            if supports_view_formats {
                let rt = RenderTarget::new_with_view_formats(
                    device,
                    "kadr_canvas",
                    width,
                    height,
                    fmt,
                    usage,
                    &[wgpu::TextureFormat::Rgba8Unorm],
                );
                let unorm_view = rt.texture.create_view(&wgpu::TextureViewDescriptor {
                    label: Some("kadr_canvas_unorm_view"),
                    format: Some(wgpu::TextureFormat::Rgba8Unorm),
                    ..Default::default()
                });
                (rt, Some(unorm_view))
            } else {
                let rt = RenderTarget::new(device, "kadr_canvas", width, height, fmt, usage);
                (rt, None)
            }
        }
    }
}

enum CanvasDraw {
    Comp {
        bg: wgpu::BindGroup,
        blend: BlendMode,
        fast_path: bool,
    },
    BlitTrA(wgpu::BindGroup),
}

pub struct Compositor {
    ctx: GpuContext,
    uploader: FrameUploader,
    sampler: wgpu::Sampler,
    precision: CompositorPrecision,

    comp_shader: wgpu::ShaderModule,
    comp_fast_shader: wgpu::ShaderModule,
    blit_shader: wgpu::ShaderModule,
    comp_bgl: wgpu::BindGroupLayout,
    comp_pl: wgpu::PipelineLayout,
    /// Lightweight single-tap pipeline for neutral `BlendMode::Normal` layers without effects.
    fast_pipeline: wgpu::RenderPipeline,
    /// Per-`BlendMode` composite pipelines indexed by `BlendMode::to_u32()` (`0..=6`).
    comp_blend_pipes: [wgpu::RenderPipeline; BLEND_MODE_COUNT],
    /// Additive premultiplied composite pipeline used for 1-target CrossDissolve/ZoomIn (`A*(1-t) + B*t`).
    comp_add_pipe: wgpu::RenderPipeline,

    present_bgl: wgpu::BindGroupLayout,
    present_pl: wgpu::PipelineLayout,
    blit_pipe: wgpu::RenderPipeline,
    present_pipe: wgpu::RenderPipeline,
    present_bg: wgpu::BindGroup,

    /// Shader-level W3C premultiplied blending (`Overlay`, `Darken`, `Lighten`).
    blend_shader: wgpu::ShaderModule,
    blend_bgl: wgpu::BindGroupLayout,
    blend_pl: wgpu::PipelineLayout,
    blend_overlay_pipe: wgpu::RenderPipeline,
    blend_darken_pipe: wgpu::RenderPipeline,
    blend_lighten_pipe: wgpu::RenderPipeline,
    /// Lazy snapshot of `canvas` used only when `Overlay`/`Darken`/`Lighten` is active.
    blend_dst: Option<RenderTarget>,
    blend_bg: Option<wgpu::BindGroup>,

    canvas: RenderTarget,
    /// Direct `Rgba8Unorm` view over `canvas` in `Compact8Unorm` mode when `VIEW_FORMATS` is supported.
    canvas_unorm_view: Option<wgpu::TextureView>,
    /// Lazily allocated only when a separate `Rgba8Unorm` preview target is required (headless export allocates 0 preview VRAM).
    preview: Option<RenderTarget>,
    /// Single scratch target lazily allocated only when a `RenderLayer::Transition` or shader blend is active, and freed after idle frames.
    tr_a: Option<RenderTarget>,
    tr_a_bg: Option<wgpu::BindGroup>,
    frames_without_transition: u32,

    comp_ubufs: Vec<wgpu::Buffer>,
    comp_u_cursor: usize,
    /// Cached composite `wgpu::BindGroup`s keyed by `(frame_id, ubuf_slot)`, pruned whenever
    /// `FrameUploader` evicts a frame so we avoid calling `create_bind_group` every frame.
    comp_bg_cache: HashMap<(u64, usize), wgpu::BindGroup>,
    last_uploader_eviction_gen: u64,
    comp_bg_hits: u64,
    comp_bg_creates: u64,
    fast_path_draws: u64,
    full_path_draws: u64,
}

impl Compositor {
    pub fn clear_caches(&mut self) {
        self.comp_bg_cache.clear();
        self.comp_ubufs.clear();
        self.comp_u_cursor = 0;
        self.uploader.clear_caches();
        self.tr_a = None;
        self.tr_a_bg = None;
        self.blend_dst = None;
        self.blend_bg = None;
        self.frames_without_transition = 0;
        self.last_uploader_eviction_gen = self.uploader.eviction_gen();
    }

    pub fn new(ctx: GpuContext, width: u32, height: u32) -> Self {
        let precision = if ctx.supports_rgba16float {
            CompositorPrecision::Linear16Float
        } else {
            CompositorPrecision::Compact8Unorm
        };
        Self::new_with_precision(ctx, width, height, precision)
    }

    pub fn new_with_precision(
        ctx: GpuContext,
        width: u32,
        height: u32,
        requested: CompositorPrecision,
    ) -> Self {
        let precision =
            if requested == CompositorPrecision::Linear16Float && !ctx.supports_rgba16float {
                CompositorPrecision::Compact8Unorm
            } else {
                requested
            };
        let target_format = precision.texture_format();

        let device = &ctx.device;
        let uploader = FrameUploader::new(device, &ctx.queue);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("kadr_linear_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let comp_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("composite_shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/composite.wgsl").into()),
        });
        let comp_fast_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("composite_fast_shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/composite_fast.wgsl").into()),
        });
        let blit_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("blit_shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/dissolve.wgsl").into()),
        });
        let present_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("present_shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/present.wgsl").into()),
        });
        let blend_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("blend_mode_shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/blend_mode.wgsl").into()),
        });

        // 1. Direct YUV/NV12/RGBA -> linear/sRGB composite (no intermediate decoded target)
        let comp_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("comp_bgl"),
            entries: &[
                uniform_bgl_entry(0),
                tex_bgl_entry(1),
                tex_bgl_entry(2),
                tex_bgl_entry(3),
                sampler_bgl_entry(4),
            ],
        });
        let comp_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("comp_pl"),
            bind_group_layouts: &[Some(&comp_bgl)],
            immediate_size: 0,
        });
        let fast_pipeline = create_fullscreen_pipeline(
            device,
            "comp_fast_pipe",
            &comp_pl,
            &comp_fast_shader,
            target_format,
            wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
        );
        let comp_blend_pipes =
            create_blend_pipelines(device, &comp_pl, &comp_shader, target_format);
        let comp_add_pipe = create_fullscreen_pipeline(
            device,
            "comp_add_pipe",
            &comp_pl,
            &comp_shader,
            target_format,
            ADDITIVE_BLEND,
        );

        // 2. 1-texture fullscreen layout shared by linear blit (tr_a -> canvas) and present (canvas -> preview)
        let present_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("present_bgl"),
            entries: &[tex_bgl_entry(0), sampler_bgl_entry(1)],
        });
        let present_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("present_pl"),
            bind_group_layouts: &[Some(&present_bgl)],
            immediate_size: 0,
        });
        let blit_pipe = create_fullscreen_pipeline(
            device,
            "blit_pipe",
            &present_pl,
            &blit_shader,
            target_format,
            wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
        );
        let present_pipe = create_fullscreen_pipeline(
            device,
            "present_pipe",
            &present_pl,
            &present_shader,
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::BlendState::REPLACE,
        );

        // 3. Exact W3C premultiplied shader-level blending (Overlay, Darken, Lighten)
        let blend_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("blend_mode_bgl"),
            entries: &[tex_nonfilter_bgl_entry(0), tex_nonfilter_bgl_entry(1)],
        });
        let blend_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("blend_mode_pl"),
            bind_group_layouts: &[Some(&blend_bgl)],
            immediate_size: 0,
        });
        let blend_overlay_pipe = create_blend_mode_pipeline(
            device,
            "blend_overlay_pipe",
            &blend_pl,
            &blend_shader,
            "fs_overlay",
            target_format,
        );
        let blend_darken_pipe = create_blend_mode_pipeline(
            device,
            "blend_darken_pipe",
            &blend_pl,
            &blend_shader,
            "fs_darken",
            target_format,
        );
        let blend_lighten_pipe = create_blend_mode_pipeline(
            device,
            "blend_lighten_pipe",
            &blend_pl,
            &blend_shader,
            "fs_lighten",
            target_format,
        );

        let w = width.max(1);
        let h = height.max(1);
        let (canvas, canvas_unorm_view) =
            create_canvas_target(device, w, h, precision, ctx.supports_view_formats);
        let present_bg = create_present_bg(device, &present_bgl, &canvas.view, &sampler);

        Self {
            ctx,
            uploader,
            sampler,
            precision,
            comp_shader,
            comp_fast_shader,
            blit_shader,
            comp_bgl,
            comp_pl,
            fast_pipeline,
            comp_blend_pipes,
            comp_add_pipe,
            present_bgl,
            present_pl,
            blit_pipe,
            present_pipe,
            present_bg,
            blend_shader,
            blend_bgl,
            blend_pl,
            blend_overlay_pipe,
            blend_darken_pipe,
            blend_lighten_pipe,
            blend_dst: None,
            blend_bg: None,
            canvas,
            canvas_unorm_view,
            preview: None,
            tr_a: None,
            tr_a_bg: None,
            frames_without_transition: 0,
            comp_ubufs: Vec::new(),
            comp_u_cursor: 0,
            comp_bg_cache: HashMap::new(),
            last_uploader_eviction_gen: 0,
            comp_bg_hits: 0,
            comp_bg_creates: 0,
            fast_path_draws: 0,
            full_path_draws: 0,
        }
    }

    pub fn precision(&self) -> CompositorPrecision {
        self.precision
    }

    pub fn uploader(&self) -> &FrameUploader {
        &self.uploader
    }

    pub fn bind_group_cache_hits(&self) -> u64 {
        self.comp_bg_hits
    }

    pub fn bind_group_creates(&self) -> u64 {
        self.comp_bg_creates
    }

    pub fn bind_group_cache_len(&self) -> usize {
        self.comp_bg_cache.len()
    }

    pub fn fast_path_draws(&self) -> u64 {
        self.fast_path_draws
    }

    pub fn full_path_draws(&self) -> u64 {
        self.full_path_draws
    }

    pub fn set_precision(&mut self, requested: CompositorPrecision) {
        let effective =
            if requested == CompositorPrecision::Linear16Float && !self.ctx.supports_rgba16float {
                CompositorPrecision::Compact8Unorm
            } else {
                requested
            };
        if effective == self.precision {
            return;
        }
        self.precision = effective;
        let target_format = effective.texture_format();
        let device = &self.ctx.device;
        self.fast_pipeline = create_fullscreen_pipeline(
            device,
            "comp_fast_pipe",
            &self.comp_pl,
            &self.comp_fast_shader,
            target_format,
            wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
        );
        self.comp_blend_pipes =
            create_blend_pipelines(device, &self.comp_pl, &self.comp_shader, target_format);
        self.comp_add_pipe = create_fullscreen_pipeline(
            device,
            "comp_add_pipe",
            &self.comp_pl,
            &self.comp_shader,
            target_format,
            ADDITIVE_BLEND,
        );
        self.blit_pipe = create_fullscreen_pipeline(
            device,
            "blit_pipe",
            &self.present_pl,
            &self.blit_shader,
            target_format,
            wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
        );
        self.blend_overlay_pipe = create_blend_mode_pipeline(
            device,
            "blend_overlay_pipe",
            &self.blend_pl,
            &self.blend_shader,
            "fs_overlay",
            target_format,
        );
        self.blend_darken_pipe = create_blend_mode_pipeline(
            device,
            "blend_darken_pipe",
            &self.blend_pl,
            &self.blend_shader,
            "fs_darken",
            target_format,
        );
        self.blend_lighten_pipe = create_blend_mode_pipeline(
            device,
            "blend_lighten_pipe",
            &self.blend_pl,
            &self.blend_shader,
            "fs_lighten",
            target_format,
        );
        let (canvas, unorm_view) = create_canvas_target(
            device,
            self.canvas.width,
            self.canvas.height,
            effective,
            self.ctx.supports_view_formats,
        );
        self.canvas = canvas;
        self.canvas_unorm_view = unorm_view;
        self.present_bg =
            create_present_bg(device, &self.present_bgl, &self.canvas.view, &self.sampler);
        // Keep `preview` lazy: release it in Compact8Unorm when direct unorm view is available,
        // and defer allocation in Linear16Float until `render_to_preview` / `preview_view`.
        if self.canvas_unorm_view.is_some() {
            self.preview = None;
        }
        self.tr_a = None;
        self.tr_a_bg = None;
        self.blend_dst = None;
        self.blend_bg = None;
    }

    pub fn context(&self) -> &GpuContext {
        &self.ctx
    }

    pub fn has_transition_targets(&self) -> bool {
        self.tr_a.is_some()
    }

    pub fn has_preview_target(&self) -> bool {
        self.preview.is_some()
    }

    /// Returns an `Rgba8Unorm` texture view suitable for display/egui presentation, lazily
    /// allocating or resizing the `Rgba8Unorm` preview target if needed (never returning `Rgba16Float`).
    pub fn preview_view(&mut self) -> &wgpu::TextureView {
        if self.canvas_unorm_view.is_none() {
            let (w, h) = (self.canvas.width, self.canvas.height);
            self.ensure_preview_target(w, h);
        }
        if let Some(v) = &self.canvas_unorm_view {
            return v;
        }
        self.preview.as_ref().map_or(&self.canvas.view, |p| &p.view)
    }

    /// Returns an `Rgba8Unorm` (or `Rgba8UnormSrgb` in compact mode) texture suitable for readback
    /// or presentation, lazily allocating or resizing the preview target if needed.
    pub fn preview_texture(&mut self) -> &wgpu::Texture {
        if self.canvas_unorm_view.is_some() {
            return &self.canvas.texture;
        }
        let (w, h) = (self.canvas.width, self.canvas.height);
        self.ensure_preview_target(w, h);
        self.preview
            .as_ref()
            .map_or(&self.canvas.texture, |p| &p.texture)
    }

    pub fn linear_view(&self) -> &wgpu::TextureView {
        &self.canvas.view
    }

    fn ensure_canvas_size(&mut self, width: u32, height: u32) -> bool {
        let w = width.max(1);
        let h = height.max(1);
        let device = &self.ctx.device;
        let canvas_resized = if self.canvas.width != w || self.canvas.height != h {
            let (canvas, unorm_view) =
                create_canvas_target(device, w, h, self.precision, self.ctx.supports_view_formats);
            self.canvas = canvas;
            self.canvas_unorm_view = unorm_view;
            true
        } else {
            false
        };
        if canvas_resized {
            self.present_bg =
                create_present_bg(device, &self.present_bgl, &self.canvas.view, &self.sampler);
            // Drop stale preview and idle scratch transition/blend targets on resize; reallocate lazily only if needed.
            self.preview = None;
            self.tr_a = None;
            self.tr_a_bg = None;
            self.blend_dst = None;
            self.blend_bg = None;
        }
        canvas_resized
    }

    fn ensure_preview_target(&mut self, width: u32, height: u32) -> bool {
        let w = width.max(1);
        let h = height.max(1);
        let preview_usage = wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC;
        let device = &self.ctx.device;
        match &mut self.preview {
            Some(p) => p.ensure_size(
                device,
                "kadr_preview",
                w,
                h,
                wgpu::TextureFormat::Rgba8Unorm,
                preview_usage,
            ),
            None => {
                self.preview = Some(RenderTarget::new(
                    device,
                    "kadr_preview",
                    w,
                    h,
                    wgpu::TextureFormat::Rgba8Unorm,
                    preview_usage,
                ));
                true
            }
        }
    }

    fn ensure_transition_target(&mut self, w: u32, h: u32) {
        let fmt = self.precision.texture_format();
        let linear_usage =
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
        let device = &self.ctx.device;
        let resized = match &mut self.tr_a {
            Some(a) => a.ensure_size(device, "kadr_tr_a", w, h, fmt, linear_usage),
            None => {
                self.tr_a = Some(RenderTarget::new(
                    device,
                    "kadr_tr_a",
                    w,
                    h,
                    fmt,
                    linear_usage,
                ));
                true
            }
        };
        if (resized || self.tr_a_bg.is_none())
            && let Some(tr_a) = &self.tr_a
        {
            self.tr_a_bg = Some(create_present_bg(
                device,
                &self.present_bgl,
                &tr_a.view,
                &self.sampler,
            ));
            self.blend_bg = None;
        }
    }

    fn ensure_blend_dst_target(&mut self, w: u32, h: u32) {
        let fmt = self.precision.texture_format();
        let dst_usage = wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING;
        let device = &self.ctx.device;
        let resized = match &mut self.blend_dst {
            Some(d) => d.ensure_size(device, "kadr_blend_dst", w, h, fmt, dst_usage),
            None => {
                self.blend_dst = Some(RenderTarget::new(
                    device,
                    "kadr_blend_dst",
                    w,
                    h,
                    fmt,
                    dst_usage,
                ));
                true
            }
        };
        if (resized || self.blend_bg.is_none())
            && let (Some(dst), Some(src)) = (&self.blend_dst, &self.tr_a)
        {
            self.blend_bg = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("blend_mode_bg"),
                layout: &self.blend_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&dst.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&src.view),
                    },
                ],
            }));
        }
    }

    pub fn resize_targets(&mut self, width: u32, height: u32) -> bool {
        let c = self.ensure_canvas_size(width, height);
        let p = if self.preview.is_some() {
            self.ensure_preview_target(width, height)
        } else {
            false
        };
        c || p
    }

    fn begin_frame(&mut self, needs_scratch: bool) {
        self.uploader.begin_frame();
        self.prune_evicted_bind_groups();
        self.comp_u_cursor = 0;
        if needs_scratch {
            self.frames_without_transition = 0;
        } else {
            self.frames_without_transition = self.frames_without_transition.saturating_add(1);
            if self.frames_without_transition >= TRANSITION_IDLE_FRAMES_RELEASE {
                self.tr_a = None;
                self.tr_a_bg = None;
                self.blend_dst = None;
                self.blend_bg = None;
            }
        }
    }

    fn prune_evicted_bind_groups(&mut self) {
        let ev_gen = self.uploader.eviction_gen();
        if ev_gen != self.last_uploader_eviction_gen {
            self.last_uploader_eviction_gen = ev_gen;
            self.comp_bg_cache
                .retain(|&(fid, _), _| self.uploader.has_cached_frame(fid));
        }
    }

    fn pipeline_for_blend(&self, blend: BlendMode) -> &wgpu::RenderPipeline {
        let idx = match blend {
            BlendMode::Normal => 0,
            BlendMode::Multiply => 1,
            BlendMode::Screen => 2,
            BlendMode::Overlay => 3,
            BlendMode::Add => 4,
            BlendMode::Darken => 5,
            BlendMode::Lighten => 6,
        };
        &self.comp_blend_pipes[idx]
    }

    fn flush_canvas_draws(
        &self,
        enc: &mut wgpu::CommandEncoder,
        draws: &mut Vec<CanvasDraw>,
        canvas_cleared: &mut bool,
    ) {
        let load = if *canvas_cleared {
            wgpu::LoadOp::Load
        } else {
            *canvas_cleared = true;
            wgpu::LoadOp::Clear(wgpu::Color::BLACK)
        };
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("canvas_composite_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.canvas.view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            occlusion_query_set: None,
            timestamp_writes: None,
            multiview_mask: None,
        });
        for draw in draws.drain(..) {
            match draw {
                CanvasDraw::Comp {
                    bg,
                    blend,
                    fast_path,
                } => {
                    let pipe = if fast_path {
                        &self.fast_pipeline
                    } else {
                        self.pipeline_for_blend(blend)
                    };
                    pass.set_pipeline(pipe);
                    pass.set_bind_group(0, &bg, &[]);
                    pass.draw(0..6, 0..1);
                }
                CanvasDraw::BlitTrA(bg) => {
                    pass.set_pipeline(&self.blit_pipe);
                    pass.set_bind_group(0, &bg, &[]);
                    pass.draw(0..3, 0..1);
                }
            }
        }
    }

    fn encode_linear(
        &mut self,
        enc: &mut wgpu::CommandEncoder,
        w: u32,
        h: u32,
        layers: &[RenderLayer<'_>],
    ) {
        // CPU occlusion culling: skip layers completely covered by a later opaque fullscreen layer
        // before FrameUploader::upload() and draw encoding.
        let cull_start = layers
            .iter()
            .rposition(|l| layer_fully_occludes_canvas(l, w, h))
            .unwrap_or(0);
        let visible_layers = &layers[cull_start..];

        let needs_scratch = visible_layers.iter().any(|l| match l {
            RenderLayer::Transition { .. } => true,
            RenderLayer::Single(clip) => uses_shader_blend(clip.effects.blend_mode),
        });
        self.begin_frame(needs_scratch);

        let mut canvas_cleared = false;
        let mut pending_draws: Vec<CanvasDraw> = Vec::with_capacity(visible_layers.len());
        let mut tr_a_in_pending = false;

        for layer in visible_layers {
            match layer {
                RenderLayer::Single(clip) => {
                    let fast_path = layer_uses_fast_path(layer);
                    if fast_path {
                        self.fast_path_draws = self.fast_path_draws.saturating_add(1);
                    } else {
                        self.full_path_draws = self.full_path_draws.saturating_add(1);
                    }
                    let bg = self.prepare_clip_bind_group(w, h, clip, 1.0);
                    let blend = clip.effects.blend_mode;
                    if uses_shader_blend(blend) {
                        self.flush_canvas_draws(enc, &mut pending_draws, &mut canvas_cleared);
                        tr_a_in_pending = false;
                        self.ensure_transition_target(w, h);
                        self.ensure_blend_dst_target(w, h);
                        self.encode_shader_blend_pass(enc, w, h, &bg, blend);
                    } else {
                        pending_draws.push(CanvasDraw::Comp {
                            bg,
                            blend,
                            fast_path,
                        });
                    }
                }
                RenderLayer::Transition {
                    left,
                    right,
                    progress,
                    kind,
                } => {
                    self.full_path_draws = self.full_path_draws.saturating_add(1);
                    // If an earlier transition in this same frame already queued a blit from tr_a,
                    // flush the canvas pass first so tr_a can be safely reused.
                    if tr_a_in_pending {
                        self.flush_canvas_draws(enc, &mut pending_draws, &mut canvas_cleared);
                        tr_a_in_pending = false;
                    }

                    let t = finite_clamp(*progress, 0.0, 1.0, 0.0);
                    self.ensure_transition_target(w, h);

                    match *kind {
                        TransitionKind::CrossDissolve => {
                            let left_bg = self.prepare_clip_bind_group(w, h, left, 1.0 - t);
                            let right_bg = self.prepare_clip_bind_group(w, h, right, t);
                            self.encode_transition_pass(
                                enc,
                                wgpu::Color::TRANSPARENT,
                                Some(&left_bg),
                                Some((&right_bg, true)),
                            );
                        }
                        TransitionKind::DipToBlack => {
                            let active_bg = if t < 0.5 {
                                self.prepare_clip_bind_group(w, h, left, 1.0 - 2.0 * t)
                            } else {
                                self.prepare_clip_bind_group(w, h, right, 2.0 * t - 1.0)
                            };
                            self.encode_transition_pass(
                                enc,
                                wgpu::Color::BLACK,
                                Some(&active_bg),
                                None,
                            );
                        }
                        TransitionKind::DipToWhite => {
                            let boost = 1.0 - (2.0 * t - 1.0).abs();
                            let mut active = if t < 0.5 { left.clone() } else { right.clone() };
                            let base_brightness =
                                finite_clamp(active.color_adjust.0, -1.0, 1.0, 0.0);
                            let base_contrast = finite_clamp(active.color_adjust.1, 0.0, 3.0, 1.0);
                            let base_vignette =
                                finite_clamp(active.effects.vignette, 0.0, 1.0, 0.0);
                            // Push brightness toward +1.0 and neutralize contrast/vignette at midpoint
                            // so they cannot darken the dip away from pure white.
                            active.color_adjust.0 = base_brightness * (1.0 - boost) + boost;
                            active.color_adjust.1 = base_contrast * (1.0 - boost) + boost;
                            active.effects.vignette = base_vignette * (1.0 - boost);
                            let active_bg = (boost < 0.999)
                                .then(|| self.prepare_clip_bind_group(w, h, &active, 1.0));
                            let bg_rgb = srgb_to_linear_ch_f32(boost) as f64;
                            self.encode_transition_pass(
                                enc,
                                wgpu::Color {
                                    r: bg_rgb,
                                    g: bg_rgb,
                                    b: bg_rgb,
                                    a: 1.0,
                                },
                                active_bg.as_ref(),
                                None,
                            );
                        }
                        TransitionKind::WipeLeft
                        | TransitionKind::WipeRight
                        | TransitionKind::WipeUp
                        | TransitionKind::WipeDown => {
                            let left_bg = self.prepare_clip_bind_group(w, h, left, 1.0);
                            let mut right_wiped = right.clone();
                            right_wiped.effects.crop_left =
                                finite_clamp(right_wiped.effects.crop_left, 0.0, 1.0, 0.0);
                            right_wiped.effects.crop_right =
                                finite_clamp(right_wiped.effects.crop_right, 0.0, 1.0, 0.0);
                            right_wiped.effects.crop_top =
                                finite_clamp(right_wiped.effects.crop_top, 0.0, 1.0, 0.0);
                            right_wiped.effects.crop_bottom =
                                finite_clamp(right_wiped.effects.crop_bottom, 0.0, 1.0, 0.0);
                            let reveal_crop = 1.0 - t;
                            match *kind {
                                TransitionKind::WipeLeft => {
                                    right_wiped.effects.crop_right =
                                        right_wiped.effects.crop_right.max(reveal_crop);
                                }
                                TransitionKind::WipeRight => {
                                    right_wiped.effects.crop_left =
                                        right_wiped.effects.crop_left.max(reveal_crop);
                                }
                                TransitionKind::WipeUp => {
                                    right_wiped.effects.crop_bottom =
                                        right_wiped.effects.crop_bottom.max(reveal_crop);
                                }
                                TransitionKind::WipeDown => {
                                    right_wiped.effects.crop_top =
                                        right_wiped.effects.crop_top.max(reveal_crop);
                                }
                                _ => {}
                            }
                            let right_visible = right_wiped.effects.crop_left
                                + right_wiped.effects.crop_right
                                < 1.0
                                && right_wiped.effects.crop_top + right_wiped.effects.crop_bottom
                                    < 1.0;
                            let right_bg = right_visible
                                .then(|| self.prepare_clip_bind_group(w, h, &right_wiped, 1.0));
                            self.encode_transition_pass(
                                enc,
                                wgpu::Color::TRANSPARENT,
                                Some(&left_bg),
                                right_bg.as_ref().map(|bg| (bg, false)),
                            );
                        }
                        TransitionKind::ZoomIn => {
                            let left_bg = self.prepare_clip_bind_group(w, h, left, 1.0 - t);
                            let mut right_zoomed = right.clone();
                            let scale_mul = 0.65 + 0.35 * t;
                            right_zoomed.transform.scale_x *= scale_mul;
                            right_zoomed.transform.scale_y *= scale_mul;
                            let right_bg = self.prepare_clip_bind_group(w, h, &right_zoomed, t);
                            self.encode_transition_pass(
                                enc,
                                wgpu::Color::TRANSPARENT,
                                Some(&left_bg),
                                Some((&right_bg, true)),
                            );
                        }
                    }

                    if let Some(tr_a_bg) = &self.tr_a_bg {
                        pending_draws.push(CanvasDraw::BlitTrA(tr_a_bg.clone()));
                        tr_a_in_pending = true;
                    }
                }
            }
        }

        if !pending_draws.is_empty() || !canvas_cleared {
            self.flush_canvas_draws(enc, &mut pending_draws, &mut canvas_cleared);
        }
    }

    fn encode_transition_pass(
        &self,
        enc: &mut wgpu::CommandEncoder,
        clear_color: wgpu::Color,
        first_bg: Option<&wgpu::BindGroup>,
        second_bg: Option<(&wgpu::BindGroup, bool)>,
    ) {
        let Some(tr_a) = &self.tr_a else {
            return;
        };
        let normal_pipe = self.pipeline_for_blend(BlendMode::Normal);
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("transition_scratch_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &tr_a.view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(clear_color),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            occlusion_query_set: None,
            timestamp_writes: None,
            multiview_mask: None,
        });
        if let Some(bg) = first_bg {
            pass.set_pipeline(normal_pipe);
            pass.set_bind_group(0, bg, &[]);
            pass.draw(0..6, 0..1);
        }
        if let Some((bg, additive)) = second_bg {
            pass.set_pipeline(if additive {
                &self.comp_add_pipe
            } else {
                normal_pipe
            });
            pass.set_bind_group(0, bg, &[]);
            pass.draw(0..6, 0..1);
        }
    }

    fn encode_shader_blend_pass(
        &self,
        enc: &mut wgpu::CommandEncoder,
        w: u32,
        h: u32,
        src_bg: &wgpu::BindGroup,
        blend: BlendMode,
    ) {
        let (Some(blend_dst), Some(blend_bg)) = (&self.blend_dst, &self.blend_bg) else {
            return;
        };
        // Snapshot current canvas into blend_dst before writing the blended result back to canvas.
        enc.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.canvas.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyTextureInfo {
                texture: &blend_dst.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        // Render premultiplied source layer cleanly into tr_a.
        self.encode_transition_pass(enc, wgpu::Color::TRANSPARENT, Some(src_bg), None);
        let pipe = match blend {
            BlendMode::Overlay => &self.blend_overlay_pipe,
            BlendMode::Darken => &self.blend_darken_pipe,
            BlendMode::Lighten => &self.blend_lighten_pipe,
            _ => return,
        };
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("shader_blend_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.canvas.view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            occlusion_query_set: None,
            timestamp_writes: None,
            multiview_mask: None,
        });
        pass.set_pipeline(pipe);
        pass.set_bind_group(0, blend_bg, &[]);
        pass.draw(0..3, 0..1);
    }

    /// Renders `layers` into the canvas texture and returns its view.
    pub fn render_linear(
        &mut self,
        width: u32,
        height: u32,
        layers: &[RenderLayer<'_>],
    ) -> &wgpu::TextureView {
        self.ensure_canvas_size(width, height);
        let w = width.max(1);
        let h = height.max(1);

        let mut enc = self
            .ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kadr_compositor_enc"),
            });
        self.encode_linear(&mut enc, w, h, layers);
        self.ctx.queue.submit([enc.finish()]);
        &self.canvas.view
    }

    /// Renders `layers` AND encodes GPU RGB->YUV420p compute readback into a single `queue.submit`.
    /// In `Compact8Unorm` mode, reads the already hardware-sRGB-encoded `Rgba8Unorm` view and
    /// skips software `linear_to_srgb` inside the compute shader.
    pub fn render_and_enqueue_yuv(
        &mut self,
        yuv_rb: &mut YuvReadback,
        width: u32,
        height: u32,
        layers: &[RenderLayer<'_>],
        frame_idx: i64,
    ) -> Result<(), RenderError> {
        if self.ensure_canvas_size(width, height) {
            yuv_rb.clear_cached_bg();
        }
        let w = width.max(1);
        let h = height.max(1);

        let mut enc = self
            .ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kadr_export_frame_enc"),
            });
        self.encode_linear(&mut enc, w, h, layers);

        let (src_view, skip_srgb) = match &self.canvas_unorm_view {
            Some(v) => (v, true),
            None => (&self.canvas.view, false),
        };
        let job = yuv_rb.encode_convert(&mut enc, &self.ctx, src_view, w, h, skip_srgb)?;
        self.ctx.queue.submit([enc.finish()]);
        yuv_rb.finish_enqueue(job, frame_idx);
        Ok(())
    }

    /// Renders `layers` into both linear canvas and gamma-encoded `Rgba8Unorm` preview texture in a single submit.
    /// In `Compact8Unorm` mode, `canvas` (`Rgba8UnormSrgb`) is already hardware sRGB-encoded, so the
    /// extra `present_pass` and duplicate `preview` texture are skipped entirely.
    pub fn render_to_preview(
        &mut self,
        width: u32,
        height: u32,
        layers: &[RenderLayer<'_>],
    ) -> (&wgpu::Texture, &wgpu::TextureView) {
        self.ensure_canvas_size(width, height);
        let w = width.max(1);
        let h = height.max(1);

        if self.precision == CompositorPrecision::Compact8Unorm && self.canvas_unorm_view.is_some()
        {
            let mut enc = self
                .ctx
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kadr_preview_compact_enc"),
                });
            self.encode_linear(&mut enc, w, h, layers);
            self.ctx.queue.submit([enc.finish()]);
            return (
                &self.canvas.texture,
                self.canvas_unorm_view.as_ref().unwrap_or(&self.canvas.view),
            );
        }

        self.ensure_preview_target(width, height);
        let mut enc = self
            .ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kadr_preview_enc"),
            });
        self.encode_linear(&mut enc, w, h, layers);
        if let Some(preview) = &self.preview {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("present_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &preview.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                occlusion_query_set: None,
                timestamp_writes: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.present_pipe);
            pass.set_bind_group(0, &self.present_bg, &[]);
            pass.draw(0..3, 0..1);
        }
        self.ctx.queue.submit([enc.finish()]);
        match &self.preview {
            Some(preview) => (&preview.texture, &preview.view),
            None => (&self.canvas.texture, &self.canvas.view),
        }
    }

    fn prepare_clip_bind_group(
        &mut self,
        canvas_w: u32,
        canvas_h: u32,
        clip: &LayerClipInput<'_>,
        opacity_mul: f32,
    ) -> wgpu::BindGroup {
        let uploaded: UploadedFrame =
            self.uploader
                .upload(&self.ctx.device, &self.ctx.queue, clip.frame);
        self.prune_evicted_bind_groups();
        if !uploaded.cache_hit && clip.frame.frame_id != 0 {
            let stale_fid = clip.frame.frame_id;
            self.comp_bg_cache
                .retain(|&(k_fid, _), _| k_fid != stale_fid);
        }
        let (brightness, contrast, saturation) = clip.color_adjust;
        let flip_flags =
            (u32::from(clip.effects.flip_h) | (u32::from(clip.effects.flip_v) << 1)) as f32;
        let u = LayerUniform {
            canvas_size: [canvas_w as f32, canvas_h as f32],
            source_size: [uploaded.width as f32, uploaded.height as f32],
            offset: [
                finite_or(clip.transform.x, 0.0),
                finite_or(clip.transform.y, 0.0),
            ],
            scale: [
                finite_or(clip.transform.scale_x, 1.0),
                finite_or(clip.transform.scale_y, 1.0),
            ],
            rotation_rad: finite_or(clip.transform.rotation_deg, 0.0).to_radians(),
            opacity: (finite_clamp(clip.opacity, 0.0, 1.0, 1.0)
                * finite_clamp(opacity_mul, 0.0, 1.0, 1.0))
            .clamp(0.0, 1.0),
            brightness: finite_clamp(brightness, -1.0, 1.0, 0.0),
            contrast: finite_clamp(contrast, 0.0, 3.0, 1.0),
            saturation: finite_clamp(saturation, 0.0, 3.0, 1.0),
            base_rotation_rad: (clip.base_rotation_deg as f32).to_radians(),
            format_kind: match uploaded.format {
                PixelFormat::Yuv420p => 0,
                PixelFormat::Nv12 => 1,
                PixelFormat::Rgba8 => 2,
            },
            color_space: match uploaded.color.space {
                ColorSpace::Bt601 => 0,
                ColorSpace::Bt709 => 1,
            },
            color_range: match uploaded.color.range {
                ColorRange::Limited => 0,
                ColorRange::Full => 1,
            },
            vignette: finite_clamp(clip.effects.vignette, 0.0, 1.0, 0.0),
            temperature: finite_clamp(clip.effects.temperature, -1.0, 1.0, 0.0),
            tint: finite_clamp(clip.effects.tint, -1.0, 1.0, 0.0),
            chroma_key_rgb_sim: [
                finite_clamp(clip.effects.chroma_key_rgb[0], 0.0, 1.0, 0.0),
                finite_clamp(clip.effects.chroma_key_rgb[1], 0.0, 1.0, 1.0),
                finite_clamp(clip.effects.chroma_key_rgb[2], 0.0, 1.0, 0.0),
                finite_clamp(clip.effects.chroma_key_similarity, 0.0, 1.0, 0.25),
            ],
            chroma_key_smooth_en: [
                finite_clamp(clip.effects.chroma_key_smoothness, 0.0, 1.0, 0.10),
                if clip.effects.chroma_key_enabled {
                    1.0
                } else {
                    0.0
                },
                0.0,
                0.0,
            ],
            crop: [
                finite_clamp(clip.effects.crop_left, 0.0, 1.0, 0.0),
                finite_clamp(clip.effects.crop_right, 0.0, 1.0, 0.0),
                finite_clamp(clip.effects.crop_top, 0.0, 1.0, 0.0),
                finite_clamp(clip.effects.crop_bottom, 0.0, 1.0, 0.0),
            ],
            grade_misc: [
                finite_clamp(clip.effects.hue_shift_deg, -360.0, 360.0, 0.0).to_radians(),
                finite_clamp(clip.effects.blur_radius, 0.0, 4.0, 0.0),
                finite_clamp(clip.effects.sharpen_amount, 0.0, 4.0, 0.0),
                0.0,
            ],
            lift_flip: [
                finite_clamp(clip.effects.lift[0], -1.0, 1.0, 0.0),
                finite_clamp(clip.effects.lift[1], -1.0, 1.0, 0.0),
                finite_clamp(clip.effects.lift[2], -1.0, 1.0, 0.0),
                flip_flags,
            ],
            gamma_pad: [
                finite_clamp(clip.effects.gamma[0], 0.2, 3.0, 1.0),
                finite_clamp(clip.effects.gamma[1], 0.2, 3.0, 1.0),
                finite_clamp(clip.effects.gamma[2], 0.2, 3.0, 1.0),
                0.0,
            ],
            gain_pad: [
                finite_clamp(clip.effects.gain[0], 0.0, 4.0, 1.0),
                finite_clamp(clip.effects.gain[1], 0.0, 4.0, 1.0),
                finite_clamp(clip.effects.gain[2], 0.0, 4.0, 1.0),
                0.0,
            ],
        };
        let ubuf_slot = self.comp_u_cursor;
        let ubuf = acquire_uniform_buf(
            &mut self.comp_ubufs,
            &mut self.comp_u_cursor,
            &self.ctx.device,
            &self.ctx.queue,
            "comp_u",
            bytemuck::bytes_of(&u),
        );
        let fid = clip.frame.frame_id;
        if fid != 0
            && uploaded.cache_hit
            && let Some(cached_bg) = self.comp_bg_cache.get(&(fid, ubuf_slot))
        {
            self.comp_bg_hits = self.comp_bg_hits.saturating_add(1);
            return cached_bg.clone();
        }
        let bg = self
            .ctx
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("comp_bg"),
                layout: &self.comp_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: ubuf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&uploaded.p0),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&uploaded.p1),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(&uploaded.p2),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                ],
            });
        self.comp_bg_creates = self.comp_bg_creates.saturating_add(1);
        if fid != 0 && self.uploader.has_cached_frame(fid) {
            self.comp_bg_cache.insert((fid, ubuf_slot), bg.clone());
        }
        bg
    }
}

/// Returns `true` when `layer` is an opaque, uncropped, non-rotated, non-RGBA8,
/// `BlendMode::Normal` single clip covering the entire `canvas_w x canvas_h` viewport.
fn layer_fully_occludes_canvas(layer: &RenderLayer<'_>, canvas_w: u32, canvas_h: u32) -> bool {
    let RenderLayer::Single(clip) = layer else {
        return false;
    };
    if clip.frame.format == PixelFormat::Rgba8
        || clip.effects.blend_mode != BlendMode::Normal
        || clip.effects.chroma_key_enabled
        || finite_clamp(clip.opacity, 0.0, 1.0, 1.0) < 0.999
    {
        return false;
    }
    if finite_clamp(clip.effects.crop_left, 0.0, 1.0, 0.0) > 1e-4
        || finite_clamp(clip.effects.crop_right, 0.0, 1.0, 0.0) > 1e-4
        || finite_clamp(clip.effects.crop_top, 0.0, 1.0, 0.0) > 1e-4
        || finite_clamp(clip.effects.crop_bottom, 0.0, 1.0, 0.0) > 1e-4
    {
        return false;
    }
    if finite_or(clip.transform.rotation_deg, 0.0).abs() > 1e-4
        || clip.base_rotation_deg.rem_euclid(90) != 0
    {
        return false;
    }
    let src_w = clip.frame.width as f32;
    let src_h = clip.frame.height as f32;
    let cw = canvas_w as f32;
    let ch = canvas_h as f32;
    if src_w < 1.0 || src_h < 1.0 || cw < 1.0 || ch < 1.0 {
        return false;
    }
    let base_rad = (clip.base_rotation_deg as f32).to_radians();
    let cos_b = base_rad.cos().abs();
    let sin_b = base_rad.sin().abs();
    let base_w = src_w * cos_b + src_h * sin_b;
    let base_h = src_w * sin_b + src_h * cos_b;
    let fit = (cw / base_w.max(1.0)).min(ch / base_h.max(1.0));
    let scale_x = finite_or(clip.transform.scale_x, 1.0).abs();
    let scale_y = finite_or(clip.transform.scale_y, 1.0).abs();
    let ndc_half_x = (base_w * fit * scale_x) / cw;
    let ndc_half_y = (base_h * fit * scale_y) / ch;
    let ox = finite_or(clip.transform.x, 0.0);
    let oy = finite_or(clip.transform.y, 0.0);
    const EPS: f32 = 1e-4;
    ox - ndc_half_x <= -1.0 + EPS
        && ox + ndc_half_x >= 1.0 - EPS
        && oy - ndc_half_y <= -1.0 + EPS
        && oy + ndc_half_y >= 1.0 - EPS
}

#[inline]
fn finite_or(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v } else { fallback }
}

#[inline]
fn finite_clamp(v: f32, lo: f32, hi: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(lo, hi)
    } else {
        fallback
    }
}

#[inline]
fn srgb_to_linear_ch_f32(x: f32) -> f32 {
    let c = if x.is_finite() {
        x.clamp(0.0, 1.0)
    } else {
        0.0
    };
    c * (c * (c * 0.305_306_02 + 0.682_171_1) + 0.012_522_878)
}

fn create_present_bg(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    canvas_view: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("present_bg"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(canvas_view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    })
}

fn acquire_uniform_buf(
    pool: &mut Vec<wgpu::Buffer>,
    cursor: &mut usize,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    data: &[u8],
) -> wgpu::Buffer {
    if *cursor == pool.len() {
        pool.push(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: data.len() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
    }
    let buf = pool[*cursor].clone();
    *cursor += 1;
    queue.write_buffer(&buf, 0, data);
    buf
}

fn uniform_bgl_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn tex_bgl_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn tex_nonfilter_bgl_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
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

fn sampler_bgl_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
        count: None,
    }
}

fn create_blend_mode_pipeline(
    device: &wgpu::Device,
    label: &str,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    fragment_entry: &str,
    target_format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(fragment_entry),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: target_format,
                blend: Some(wgpu::BlendState::REPLACE),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

fn create_fullscreen_pipeline(
    device: &wgpu::Device,
    label: &str,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    target_format: wgpu::TextureFormat,
    blend: wgpu::BlendState,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: target_format,
                blend: Some(blend),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kadr_core::{ColorInfo, Time};

    fn dummy_frame() -> VideoFrame {
        VideoFrame {
            frame_id: 1,
            width: 16,
            height: 16,
            pts: Time::ZERO,
            format: PixelFormat::Rgba8,
            color: ColorInfo::default(),
            planes: Vec::new(),
        }
    }

    fn neutral_clip(frame: &VideoFrame) -> LayerClipInput<'_> {
        LayerClipInput {
            frame,
            transform: Transform::default(),
            base_rotation_deg: 0,
            opacity: 1.0,
            color_adjust: (0.0, 1.0, 1.0),
            effects: ClipEffectsParams::default(),
        }
    }

    #[test]
    fn fast_path_true_for_default_and_transform_opacity_only_layers() {
        let frame = dummy_frame();
        let mut clip = neutral_clip(&frame);
        assert!(clip_uses_fast_path(&clip));
        assert!(layer_uses_fast_path(&RenderLayer::Single(clip.clone())));

        // Transform, base rotation, opacity, and tiny float epsilon stay on the fast path.
        clip.transform = Transform {
            x: 0.25,
            y: -0.1,
            scale_x: 1.5,
            scale_y: 0.75,
            rotation_deg: 30.0,
        };
        clip.base_rotation_deg = 90;
        clip.opacity = 0.5;
        clip.color_adjust = (1e-6, 1.0 - 1e-6, 1.0 + 1e-6);
        assert!(clip_uses_fast_path(&clip));
        assert!(layer_uses_fast_path(&RenderLayer::Single(clip)));
    }

    #[test]
    fn fast_path_false_for_color_adjustments() {
        let frame = dummy_frame();
        for color_adjust in [
            (0.05, 1.0, 1.0),
            (-0.05, 1.0, 1.0),
            (0.0, 1.2, 1.0),
            (0.0, 0.8, 1.0),
            (0.0, 1.0, 1.3),
            (0.0, 1.0, 0.0),
            (f32::NAN, 1.0, 1.0),
            (0.0, f32::NAN, 1.0),
            (0.0, 1.0, f32::INFINITY),
        ] {
            let mut clip = neutral_clip(&frame);
            clip.color_adjust = color_adjust;
            assert!(
                !layer_uses_fast_path(&RenderLayer::Single(clip)),
                "expected full path for color_adjust={color_adjust:?}"
            );
        }
    }

    #[test]
    fn fast_path_false_for_any_active_effect() {
        let frame = dummy_frame();
        let effect_cases: [(&str, ClipEffectsParams); 16] = [
            (
                "blur",
                ClipEffectsParams {
                    blur_radius: 0.5,
                    ..Default::default()
                },
            ),
            (
                "sharpen",
                ClipEffectsParams {
                    sharpen_amount: 0.5,
                    ..Default::default()
                },
            ),
            (
                "crop_left",
                ClipEffectsParams {
                    crop_left: 0.1,
                    ..Default::default()
                },
            ),
            (
                "crop_right",
                ClipEffectsParams {
                    crop_right: 0.1,
                    ..Default::default()
                },
            ),
            (
                "crop_top",
                ClipEffectsParams {
                    crop_top: 0.1,
                    ..Default::default()
                },
            ),
            (
                "crop_bottom",
                ClipEffectsParams {
                    crop_bottom: 0.1,
                    ..Default::default()
                },
            ),
            (
                "flip_h",
                ClipEffectsParams {
                    flip_h: true,
                    ..Default::default()
                },
            ),
            (
                "flip_v",
                ClipEffectsParams {
                    flip_v: true,
                    ..Default::default()
                },
            ),
            (
                "chroma_key",
                ClipEffectsParams {
                    chroma_key_enabled: true,
                    ..Default::default()
                },
            ),
            (
                "vignette",
                ClipEffectsParams {
                    vignette: 0.2,
                    ..Default::default()
                },
            ),
            (
                "temperature",
                ClipEffectsParams {
                    temperature: 0.1,
                    ..Default::default()
                },
            ),
            (
                "tint",
                ClipEffectsParams {
                    tint: -0.1,
                    ..Default::default()
                },
            ),
            (
                "hue_shift",
                ClipEffectsParams {
                    hue_shift_deg: 15.0,
                    ..Default::default()
                },
            ),
            (
                "lift",
                ClipEffectsParams {
                    lift: [0.05, 0.0, 0.0],
                    ..Default::default()
                },
            ),
            (
                "gamma",
                ClipEffectsParams {
                    gamma: [1.0, 1.1, 1.0],
                    ..Default::default()
                },
            ),
            (
                "gain",
                ClipEffectsParams {
                    gain: [1.0, 1.0, 0.9],
                    ..Default::default()
                },
            ),
        ];

        for (name, effects) in effect_cases {
            let mut clip = neutral_clip(&frame);
            clip.effects = effects;
            assert!(
                !layer_uses_fast_path(&RenderLayer::Single(clip)),
                "expected full path for effect `{name}`"
            );
        }
    }

    #[test]
    fn fast_path_false_for_non_normal_blend_modes_and_transitions() {
        let frame = dummy_frame();
        for mode in [
            BlendMode::Multiply,
            BlendMode::Screen,
            BlendMode::Overlay,
            BlendMode::Add,
            BlendMode::Darken,
            BlendMode::Lighten,
        ] {
            let mut clip = neutral_clip(&frame);
            clip.effects.blend_mode = mode;
            assert!(
                !layer_uses_fast_path(&RenderLayer::Single(clip)),
                "expected full path for blend mode {mode:?}"
            );
        }

        for kind in TransitionKind::ALL {
            let layer = RenderLayer::Transition {
                left: neutral_clip(&frame),
                right: neutral_clip(&frame),
                progress: 0.5,
                kind,
            };
            assert!(
                !layer_uses_fast_path(&layer),
                "expected full path for transition {kind:?}"
            );
        }
    }
}

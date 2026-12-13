use crate::context::GpuContext;
use crate::effects::{DissolveUniform, LayerUniform};
use crate::upload::{FrameUploader, UploadedFrame};
use crate::wgpu;
use kadr_core::{ColorRange, ColorSpace, PixelFormat, Transform, TransitionKind, VideoFrame};

const TRANSITION_IDLE_FRAMES_RELEASE: u32 = 120;

#[derive(Clone, Debug)]
pub struct LayerClipInput<'a> {
    pub frame: &'a VideoFrame,
    pub transform: Transform,
    pub base_rotation_deg: i32,
    pub opacity: f32,
    pub color_adjust: (f32, f32, f32),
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

struct RenderTarget {
    width: u32,
    height: u32,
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
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: width.max(1),
                height: height.max(1),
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
        if self.width != width || self.height != height {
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
) -> (RenderTarget, Option<wgpu::TextureView>) {
    let fmt = precision.texture_format();
    match precision {
        CompositorPrecision::Linear16Float => {
            let usage =
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
            let rt = RenderTarget::new(device, "kadr_canvas", width, height, fmt, usage);
            (rt, None)
        }
        CompositorPrecision::Compact8Unorm => {
            let usage = wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC;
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
        }
    }
}

pub struct Compositor {
    ctx: GpuContext,
    uploader: FrameUploader,
    sampler: wgpu::Sampler,
    precision: CompositorPrecision,

    comp_shader: wgpu::ShaderModule,
    dissolve_shader: wgpu::ShaderModule,
    comp_bgl: wgpu::BindGroupLayout,
    comp_pl: wgpu::PipelineLayout,
    comp_pipe: wgpu::RenderPipeline,

    dissolve_bgl: wgpu::BindGroupLayout,
    dissolve_pl: wgpu::PipelineLayout,
    dissolve_pipe: wgpu::RenderPipeline,

    present_bgl: wgpu::BindGroupLayout,
    present_pipe: wgpu::RenderPipeline,
    present_bg: wgpu::BindGroup,

    canvas: RenderTarget,
    /// Direct `Rgba8Unorm` view over `canvas` in `Compact8Unorm` mode (avoids duplicate preview texture and present pass).
    canvas_unorm_view: Option<wgpu::TextureView>,
    /// Lazily allocated only by `render_to_preview` in `Linear16Float` mode (headless export and `Compact8Unorm` allocate 0 preview VRAM).
    preview: Option<RenderTarget>,
    /// Lazily allocated only when a `RenderLayer::Transition` is active, and freed after idle frames.
    tr_a: Option<RenderTarget>,
    tr_b: Option<RenderTarget>,
    frames_without_transition: u32,

    comp_ubufs: Vec<wgpu::Buffer>,
    comp_u_cursor: usize,
    dissolve_ubufs: Vec<wgpu::Buffer>,
    dissolve_u_cursor: usize,
}

impl Compositor {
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
        let dissolve_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("dissolve_shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/dissolve.wgsl").into()),
        });
        let present_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("present_shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/present.wgsl").into()),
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
        let comp_pipe = create_fullscreen_pipeline(
            device,
            "comp_pipe",
            &comp_pl,
            &comp_shader,
            target_format,
            wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
        );

        // 2. Dissolve blend onto canvas target
        let dissolve_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("dissolve_bgl"),
            entries: &[
                uniform_bgl_entry(0),
                tex_bgl_entry(1),
                tex_bgl_entry(2),
                sampler_bgl_entry(3),
            ],
        });
        let dissolve_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("dissolve_pl"),
            bind_group_layouts: &[Some(&dissolve_bgl)],
            immediate_size: 0,
        });
        let dissolve_pipe = create_fullscreen_pipeline(
            device,
            "dissolve_pipe",
            &dissolve_pl,
            &dissolve_shader,
            target_format,
            wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
        );

        // 3. Present linear canvas -> gamma Rgba8Unorm (for egui.wgsl / RGBA readback)
        let present_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("present_bgl"),
            entries: &[tex_bgl_entry(0), sampler_bgl_entry(1)],
        });
        let present_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("present_pl"),
            bind_group_layouts: &[Some(&present_bgl)],
            immediate_size: 0,
        });
        let present_pipe = create_fullscreen_pipeline(
            device,
            "present_pipe",
            &present_pl,
            &present_shader,
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::BlendState::REPLACE,
        );

        let w = width.max(1);
        let h = height.max(1);
        let (canvas, canvas_unorm_view) = create_canvas_target(device, w, h, precision);
        let present_bg = create_present_bg(device, &present_bgl, &canvas.view, &sampler);

        Self {
            ctx,
            uploader,
            sampler,
            precision,
            comp_shader,
            dissolve_shader,
            comp_bgl,
            comp_pl,
            comp_pipe,
            dissolve_bgl,
            dissolve_pl,
            dissolve_pipe,
            present_bgl,
            present_pipe,
            present_bg,
            canvas,
            canvas_unorm_view,
            preview: None,
            tr_a: None,
            tr_b: None,
            frames_without_transition: 0,
            comp_ubufs: Vec::new(),
            comp_u_cursor: 0,
            dissolve_ubufs: Vec::new(),
            dissolve_u_cursor: 0,
        }
    }

    pub fn precision(&self) -> CompositorPrecision {
        self.precision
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
        self.comp_pipe = create_fullscreen_pipeline(
            device,
            "comp_pipe",
            &self.comp_pl,
            &self.comp_shader,
            target_format,
            wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
        );
        self.dissolve_pipe = create_fullscreen_pipeline(
            device,
            "dissolve_pipe",
            &self.dissolve_pl,
            &self.dissolve_shader,
            target_format,
            wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
        );
        let (canvas, unorm_view) =
            create_canvas_target(device, self.canvas.width, self.canvas.height, effective);
        self.canvas = canvas;
        self.canvas_unorm_view = unorm_view;
        self.present_bg =
            create_present_bg(device, &self.present_bgl, &self.canvas.view, &self.sampler);
        if effective == CompositorPrecision::Compact8Unorm {
            self.preview = None;
        }
        self.tr_a = None;
        self.tr_b = None;
    }

    pub fn context(&self) -> &GpuContext {
        &self.ctx
    }

    pub fn has_transition_targets(&self) -> bool {
        self.tr_a.is_some() && self.tr_b.is_some()
    }

    pub fn has_preview_target(&self) -> bool {
        self.preview.is_some()
    }

    pub fn preview_view(&self) -> &wgpu::TextureView {
        if let Some(v) = &self.canvas_unorm_view {
            return v;
        }
        &self
            .preview
            .as_ref()
            .expect("call render_to_preview before preview_view")
            .view
    }

    pub fn preview_texture(&self) -> &wgpu::Texture {
        if self.precision == CompositorPrecision::Compact8Unorm {
            return &self.canvas.texture;
        }
        &self
            .preview
            .as_ref()
            .expect("call render_to_preview before preview_texture")
            .texture
    }

    pub fn linear_view(&self) -> &wgpu::TextureView {
        &self.canvas.view
    }

    fn ensure_canvas_size(&mut self, width: u32, height: u32) -> bool {
        let w = width.max(1);
        let h = height.max(1);
        let fmt = self.precision.texture_format();
        let linear_usage =
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
        let device = &self.ctx.device;
        let canvas_resized = if self.canvas.width != w || self.canvas.height != h {
            let (canvas, unorm_view) = create_canvas_target(device, w, h, self.precision);
            self.canvas = canvas;
            self.canvas_unorm_view = unorm_view;
            true
        } else {
            false
        };
        if canvas_resized {
            self.present_bg =
                create_present_bg(device, &self.present_bgl, &self.canvas.view, &self.sampler);
            // Resize transition scratch targets only if currently allocated.
            if let Some(a) = &mut self.tr_a {
                a.ensure_size(device, "kadr_tr_a", w, h, fmt, linear_usage);
            }
            if let Some(b) = &mut self.tr_b {
                b.ensure_size(device, "kadr_tr_b", w, h, fmt, linear_usage);
            }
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

    fn ensure_transition_targets(&mut self, w: u32, h: u32) {
        let fmt = self.precision.texture_format();
        let linear_usage =
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
        let device = &self.ctx.device;
        match &mut self.tr_a {
            Some(a) => {
                a.ensure_size(device, "kadr_tr_a", w, h, fmt, linear_usage);
            }
            None => {
                self.tr_a = Some(RenderTarget::new(
                    device,
                    "kadr_tr_a",
                    w,
                    h,
                    fmt,
                    linear_usage,
                ));
            }
        }
        match &mut self.tr_b {
            Some(b) => {
                b.ensure_size(device, "kadr_tr_b", w, h, fmt, linear_usage);
            }
            None => {
                self.tr_b = Some(RenderTarget::new(
                    device,
                    "kadr_tr_b",
                    w,
                    h,
                    fmt,
                    linear_usage,
                ));
            }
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

    fn begin_frame(&mut self, has_transition: bool) {
        self.uploader.begin_frame();
        self.comp_u_cursor = 0;
        self.dissolve_u_cursor = 0;
        if has_transition {
            self.frames_without_transition = 0;
        } else {
            self.frames_without_transition = self.frames_without_transition.saturating_add(1);
            if self.frames_without_transition >= TRANSITION_IDLE_FRAMES_RELEASE {
                self.tr_a = None;
                self.tr_b = None;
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
        let has_transition = layers
            .iter()
            .any(|l| matches!(l, RenderLayer::Transition { .. }));
        self.begin_frame(has_transition);

        // Clear main canvas to opaque black
        clear_target(enc, &self.canvas.view, wgpu::Color::BLACK);

        for layer in layers {
            match layer {
                RenderLayer::Single(clip) => {
                    let canvas_view = self.canvas.view.clone();
                    self.draw_transformed(enc, &canvas_view, w, h, clip);
                }
                RenderLayer::Transition {
                    left,
                    right,
                    progress,
                    kind: TransitionKind::CrossDissolve,
                } => {
                    self.ensure_transition_targets(w, h);
                    let tr_a_view = self.tr_a.as_ref().unwrap().view.clone();
                    let tr_b_view = self.tr_b.as_ref().unwrap().view.clone();

                    clear_target(enc, &tr_a_view, wgpu::Color::TRANSPARENT);
                    clear_target(enc, &tr_b_view, wgpu::Color::TRANSPARENT);

                    self.draw_transformed(enc, &tr_a_view, w, h, left);
                    self.draw_transformed(enc, &tr_b_view, w, h, right);

                    self.draw_dissolve(enc, &tr_a_view, &tr_b_view, *progress);
                }
            }
        }
    }

    /// Renders `layers` into the linear `Rgba16Float` canvas texture and returns its view.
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

        if self.precision == CompositorPrecision::Compact8Unorm {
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
                self.canvas_unorm_view
                    .as_ref()
                    .expect("Compact8Unorm canvas_unorm_view initialized"),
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
        {
            let preview_view = &self.preview.as_ref().unwrap().view;
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("present_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: preview_view,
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
        let preview = self.preview.as_ref().unwrap();
        (&preview.texture, &preview.view)
    }

    fn draw_transformed(
        &mut self,
        enc: &mut wgpu::CommandEncoder,
        dst_view: &wgpu::TextureView,
        canvas_w: u32,
        canvas_h: u32,
        clip: &LayerClipInput<'_>,
    ) {
        let uploaded: UploadedFrame =
            self.uploader
                .upload(&self.ctx.device, &self.ctx.queue, clip.frame);
        let (brightness, contrast, saturation) = clip.color_adjust;
        let u = LayerUniform {
            canvas_size: [canvas_w as f32, canvas_h as f32],
            source_size: [uploaded.width as f32, uploaded.height as f32],
            offset: [clip.transform.x, clip.transform.y],
            scale: [clip.transform.scale_x, clip.transform.scale_y],
            rotation_rad: clip.transform.rotation_deg.to_radians(),
            opacity: clip.opacity.clamp(0.0, 1.0),
            brightness,
            contrast,
            saturation,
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
            _pad0: 0,
            _pad1: 0,
            _pad2: 0,
        };
        let ubuf = acquire_uniform_buf(
            &mut self.comp_ubufs,
            &mut self.comp_u_cursor,
            &self.ctx.device,
            &self.ctx.queue,
            "comp_u",
            bytemuck::bytes_of(&u),
        );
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

        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("composite_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: dst_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            occlusion_query_set: None,
            timestamp_writes: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.comp_pipe);
        pass.set_bind_group(0, &bg, &[]);
        pass.draw(0..6, 0..1);
    }

    fn draw_dissolve(
        &mut self,
        enc: &mut wgpu::CommandEncoder,
        tr_a_view: &wgpu::TextureView,
        tr_b_view: &wgpu::TextureView,
        progress: f32,
    ) {
        let u = DissolveUniform {
            progress: progress.clamp(0.0, 1.0),
            _pad0: 0.0,
            _pad1: 0.0,
            _pad2: 0.0,
        };
        let ubuf = acquire_uniform_buf(
            &mut self.dissolve_ubufs,
            &mut self.dissolve_u_cursor,
            &self.ctx.device,
            &self.ctx.queue,
            "dissolve_u",
            bytemuck::bytes_of(&u),
        );
        let bg = self
            .ctx
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("dissolve_bg"),
                layout: &self.dissolve_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: ubuf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(tr_a_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(tr_b_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                ],
            });

        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("dissolve_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.canvas.view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            occlusion_query_set: None,
            timestamp_writes: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.dissolve_pipe);
        pass.set_bind_group(0, &bg, &[]);
        pass.draw(0..3, 0..1);
    }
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

fn clear_target(enc: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, color: wgpu::Color) {
    let _pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("clear_target"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(color),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        occlusion_query_set: None,
        timestamp_writes: None,
        multiview_mask: None,
    });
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

fn sampler_bgl_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
        count: None,
    }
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

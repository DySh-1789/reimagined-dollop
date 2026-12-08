use crate::context::GpuContext;
use crate::effects::{DissolveUniform, LayerUniform, YuvUniform};
use crate::upload::{FrameUploader, UploadedFrame};
use crate::wgpu;
use kadr_core::{ColorRange, ColorSpace, PixelFormat, Transform, TransitionKind, VideoFrame};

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
            view_formats: &[],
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
        if self.width != width || self.height != height {
            *self = Self::new(device, label, width, height, format, usage);
            true
        } else {
            false
        }
    }
}

pub struct Compositor {
    ctx: GpuContext,
    uploader: FrameUploader,
    sampler: wgpu::Sampler,

    yuv_bgl: wgpu::BindGroupLayout,
    yuv_pipe: wgpu::RenderPipeline,

    comp_bgl: wgpu::BindGroupLayout,
    comp_pipe: wgpu::RenderPipeline,

    dissolve_bgl: wgpu::BindGroupLayout,
    dissolve_pipe: wgpu::RenderPipeline,

    present_bgl: wgpu::BindGroupLayout,
    present_pipe: wgpu::RenderPipeline,

    canvas: RenderTarget,
    preview: RenderTarget,
    tr_a: RenderTarget,
    tr_b: RenderTarget,
}

impl Compositor {
    pub fn new(ctx: GpuContext, width: u32, height: u32) -> Self {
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

        let yuv_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("yuv_to_rgb_shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/yuv_to_rgb.wgsl").into()),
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

        // 1. YUV -> linear Rgba16Float
        let yuv_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("yuv_bgl"),
            entries: &[
                uniform_bgl_entry(0),
                tex_bgl_entry(1),
                tex_bgl_entry(2),
                tex_bgl_entry(3),
                sampler_bgl_entry(4),
            ],
        });
        let yuv_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("yuv_pl"),
            bind_group_layouts: &[Some(&yuv_bgl)],
            immediate_size: 0,
        });
        let yuv_pipe = create_fullscreen_pipeline(
            device,
            "yuv_pipe",
            &yuv_pl,
            &yuv_shader,
            wgpu::TextureFormat::Rgba16Float,
            wgpu::BlendState::REPLACE,
        );

        // 2. Composite quad onto linear Rgba16Float
        let comp_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("comp_bgl"),
            entries: &[uniform_bgl_entry(0), tex_bgl_entry(1), sampler_bgl_entry(2)],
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
            wgpu::TextureFormat::Rgba16Float,
            wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
        );

        // 3. Dissolve blend onto linear Rgba16Float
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
            wgpu::TextureFormat::Rgba16Float,
            wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
        );

        // 4. Present linear Rgba16Float -> gamma Rgba8Unorm (for egui.wgsl / RGBA readback)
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
        let linear_usage =
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
        let preview_usage = wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC;

        let canvas = RenderTarget::new(
            device,
            "kadr_canvas",
            w,
            h,
            wgpu::TextureFormat::Rgba16Float,
            linear_usage,
        );
        let preview = RenderTarget::new(
            device,
            "kadr_preview",
            w,
            h,
            wgpu::TextureFormat::Rgba8Unorm,
            preview_usage,
        );
        let tr_a = RenderTarget::new(
            device,
            "kadr_tr_a",
            w,
            h,
            wgpu::TextureFormat::Rgba16Float,
            linear_usage,
        );
        let tr_b = RenderTarget::new(
            device,
            "kadr_tr_b",
            w,
            h,
            wgpu::TextureFormat::Rgba16Float,
            linear_usage,
        );

        Self {
            ctx,
            uploader,
            sampler,
            yuv_bgl,
            yuv_pipe,
            comp_bgl,
            comp_pipe,
            dissolve_bgl,
            dissolve_pipe,
            present_bgl,
            present_pipe,
            canvas,
            preview,
            tr_a,
            tr_b,
        }
    }

    pub fn context(&self) -> &GpuContext {
        &self.ctx
    }

    pub fn preview_view(&self) -> &wgpu::TextureView {
        &self.preview.view
    }

    pub fn preview_texture(&self) -> &wgpu::Texture {
        &self.preview.texture
    }

    pub fn linear_view(&self) -> &wgpu::TextureView {
        &self.canvas.view
    }

    pub fn resize_targets(&mut self, width: u32, height: u32) -> bool {
        let w = width.max(1);
        let h = height.max(1);
        let linear_usage =
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
        let preview_usage = wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC;
        let device = &self.ctx.device;
        self.canvas.ensure_size(
            device,
            "kadr_canvas",
            w,
            h,
            wgpu::TextureFormat::Rgba16Float,
            linear_usage,
        );
        self.tr_a.ensure_size(
            device,
            "kadr_tr_a",
            w,
            h,
            wgpu::TextureFormat::Rgba16Float,
            linear_usage,
        );
        self.tr_b.ensure_size(
            device,
            "kadr_tr_b",
            w,
            h,
            wgpu::TextureFormat::Rgba16Float,
            linear_usage,
        );
        self.preview.ensure_size(
            device,
            "kadr_preview",
            w,
            h,
            wgpu::TextureFormat::Rgba8Unorm,
            preview_usage,
        )
    }

    /// Renders `layers` into the linear `Rgba16Float` canvas texture and returns its view.
    pub fn render_linear(
        &mut self,
        width: u32,
        height: u32,
        layers: &[RenderLayer<'_>],
    ) -> &wgpu::TextureView {
        self.resize_targets(width, height);
        let w = width.max(1);
        let h = height.max(1);

        let mut enc = self
            .ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kadr_compositor_enc"),
            });

        // Clear main canvas to opaque black
        {
            let _pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("clear_canvas"),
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
        }

        for layer in layers {
            match layer {
                RenderLayer::Single(clip) => {
                    let linear_src = self.decode_to_linear(&mut enc, clip.frame);
                    self.draw_transformed(
                        &mut enc,
                        &linear_src.view,
                        &self.canvas.view,
                        w,
                        h,
                        clip,
                    );
                }
                RenderLayer::Transition {
                    left,
                    right,
                    progress,
                    kind: TransitionKind::CrossDissolve,
                } => {
                    // Clear scratch targets to transparent black
                    clear_target(&mut enc, &self.tr_a.view, wgpu::Color::TRANSPARENT);
                    clear_target(&mut enc, &self.tr_b.view, wgpu::Color::TRANSPARENT);

                    let lin_a = self.decode_to_linear(&mut enc, left.frame);
                    self.draw_transformed(&mut enc, &lin_a.view, &self.tr_a.view, w, h, left);

                    let lin_b = self.decode_to_linear(&mut enc, right.frame);
                    self.draw_transformed(&mut enc, &lin_b.view, &self.tr_b.view, w, h, right);

                    self.draw_dissolve(&mut enc, *progress);
                }
            }
        }

        self.ctx.queue.submit([enc.finish()]);
        &self.canvas.view
    }

    /// Renders `layers` into both linear canvas and gamma-encoded `Rgba8Unorm` preview texture.
    pub fn render_to_preview(
        &mut self,
        width: u32,
        height: u32,
        layers: &[RenderLayer<'_>],
    ) -> (&wgpu::Texture, &wgpu::TextureView) {
        self.render_linear(width, height, layers);
        let mut enc = self
            .ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kadr_present_enc"),
            });
        let bg = self
            .ctx
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("present_bg"),
                layout: &self.present_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&self.canvas.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                ],
            });
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("present_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.preview.view,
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
            pass.set_bind_group(0, &bg, &[]);
            pass.draw(0..3, 0..1);
        }
        self.ctx.queue.submit([enc.finish()]);
        (&self.preview.texture, &self.preview.view)
    }

    fn decode_to_linear(&self, enc: &mut wgpu::CommandEncoder, frame: &VideoFrame) -> RenderTarget {
        let uploaded: UploadedFrame =
            self.uploader
                .upload(&self.ctx.device, &self.ctx.queue, frame);
        let out = RenderTarget::new(
            &self.ctx.device,
            "decoded_linear",
            uploaded.width,
            uploaded.height,
            wgpu::TextureFormat::Rgba16Float,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        );

        let u = YuvUniform {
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
            _pad: 0,
        };
        let ubuf = create_uniform_buf(&self.ctx.device, "yuv_u", bytemuck::bytes_of(&u));
        let bg = self
            .ctx
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("yuv_bg"),
                layout: &self.yuv_bgl,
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
            label: Some("yuv_to_rgb_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &out.view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            occlusion_query_set: None,
            timestamp_writes: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.yuv_pipe);
        pass.set_bind_group(0, &bg, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);
        out
    }

    fn draw_transformed(
        &self,
        enc: &mut wgpu::CommandEncoder,
        src_view: &wgpu::TextureView,
        dst_view: &wgpu::TextureView,
        canvas_w: u32,
        canvas_h: u32,
        clip: &LayerClipInput<'_>,
    ) {
        let total_deg = clip.transform.rotation_deg + clip.base_rotation_deg as f32;
        let (brightness, contrast, saturation) = clip.color_adjust;
        let u = LayerUniform {
            canvas_size: [canvas_w as f32, canvas_h as f32],
            source_size: [
                clip.frame.width.max(1) as f32,
                clip.frame.height.max(1) as f32,
            ],
            offset: [clip.transform.x, clip.transform.y],
            scale: [clip.transform.scale_x, clip.transform.scale_y],
            rotation_rad: total_deg.to_radians(),
            opacity: clip.opacity.clamp(0.0, 1.0),
            brightness,
            contrast,
            saturation,
            _pad0: 0.0,
            _pad1: 0.0,
            _pad2: 0.0,
        };
        let ubuf = create_uniform_buf(&self.ctx.device, "comp_u", bytemuck::bytes_of(&u));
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
                        resource: wgpu::BindingResource::TextureView(src_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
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

    fn draw_dissolve(&self, enc: &mut wgpu::CommandEncoder, progress: f32) {
        let u = DissolveUniform {
            progress: progress.clamp(0.0, 1.0),
            _pad0: 0.0,
            _pad1: 0.0,
            _pad2: 0.0,
        };
        let ubuf = create_uniform_buf(&self.ctx.device, "dissolve_u", bytemuck::bytes_of(&u));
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
                        resource: wgpu::BindingResource::TextureView(&self.tr_a.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&self.tr_b.view),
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

fn create_uniform_buf(device: &wgpu::Device, label: &str, data: &[u8]) -> wgpu::Buffer {
    use wgpu::util::DeviceExt;
    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(label),
        contents: data,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
    })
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

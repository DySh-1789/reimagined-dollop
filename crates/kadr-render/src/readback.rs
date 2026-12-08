use crate::context::{GpuContext, RenderError};
use crate::effects::RgbToYuvUniform;
use crate::wgpu;
use std::sync::mpsc;

pub fn align_bytes_per_row(unaligned: u32) -> u32 {
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    unaligned.div_ceil(align) * align
}

#[derive(Clone, Debug)]
pub struct Yuv420pPlanes {
    pub width: u32,
    pub height: u32,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
}

struct StagingSlot {
    y_buf: wgpu::Buffer,
    u_buf: wgpu::Buffer,
    v_buf: wgpu::Buffer,
    y_size: u64,
    uv_size: u64,
}

impl StagingSlot {
    fn new(device: &wgpu::Device, y_size: u64, uv_size: u64) -> Self {
        let make = |label, size: u64| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: size.max(256),
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        Self {
            y_buf: make("staging_y", y_size),
            u_buf: make("staging_u", uv_size),
            v_buf: make("staging_v", uv_size),
            y_size,
            uv_size,
        }
    }

    fn ensure_size(&mut self, device: &wgpu::Device, y_size: u64, uv_size: u64) {
        if self.y_size < y_size || self.uv_size < uv_size {
            *self = Self::new(device, y_size, uv_size);
        }
    }
}

/// 3-slot staging buffer pool for 256-byte row-aligned GPU-to-CPU readbacks.
pub struct StagingPool {
    slots: Vec<StagingSlot>,
    cursor: usize,
}

impl StagingPool {
    pub fn new(device: &wgpu::Device, slot_count: usize) -> Self {
        let slots = (0..slot_count.max(1))
            .map(|_| StagingSlot::new(device, 256, 256))
            .collect();
        Self { slots, cursor: 0 }
    }

    fn next_slot(&mut self, device: &wgpu::Device, y_size: u64, uv_size: u64) -> &StagingSlot {
        let idx = self.cursor;
        self.cursor = (self.cursor + 1) % self.slots.len();
        self.slots[idx].ensure_size(device, y_size, uv_size);
        &self.slots[idx]
    }
}

pub struct YuvReadback {
    bgl: wgpu::BindGroupLayout,
    y_pipeline: wgpu::ComputePipeline,
    uv_pipeline: wgpu::ComputePipeline,
    uniform_buf: wgpu::Buffer,
    gpu_y: wgpu::Buffer,
    gpu_u: wgpu::Buffer,
    gpu_v: wgpu::Buffer,
    gpu_y_size: u64,
    gpu_uv_size: u64,
    staging: StagingPool,
}

impl YuvReadback {
    pub fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("rgb_to_yuv_shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/rgb_to_yuv.wgsl").into()),
        });

        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rgb_to_yuv_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });

        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("rgb_to_yuv_pl"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });

        let y_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("rgb_to_yuv_y_pipe"),
            layout: Some(&pl),
            module: &shader,
            entry_point: Some("cs_y"),
            compilation_options: Default::default(),
            cache: None,
        });

        let uv_pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("rgb_to_yuv_uv_pipe"),
            layout: Some(&pl),
            module: &shader,
            entry_point: Some("cs_uv"),
            compilation_options: Default::default(),
            cache: None,
        });

        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rgb_to_yuv_uniform"),
            size: std::mem::size_of::<RgbToYuvUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let (gpu_y, gpu_u, gpu_v) = alloc_gpu_storage(device, 256, 256);

        Self {
            bgl,
            y_pipeline,
            uv_pipeline,
            uniform_buf,
            gpu_y,
            gpu_u,
            gpu_v,
            gpu_y_size: 256,
            gpu_uv_size: 256,
            staging: StagingPool::new(device, 3),
        }
    }

    pub fn convert_and_readback(
        &mut self,
        ctx: &GpuContext,
        linear_view: &wgpu::TextureView,
        width: u32,
        height: u32,
    ) -> Result<Yuv420pPlanes, RenderError> {
        if width == 0 || height == 0 {
            return Err(RenderError::InvalidDimensions(width, height));
        }
        let uv_w = width.div_ceil(2);
        let uv_h = height.div_ceil(2);
        let y_stride = align_bytes_per_row(width);
        let uv_stride = align_bytes_per_row(uv_w);
        let y_size = (y_stride as u64) * (height as u64);
        let uv_size = (uv_stride as u64) * (uv_h as u64);

        if self.gpu_y_size < y_size || self.gpu_uv_size < uv_size {
            let (gy, gu, gv) = alloc_gpu_storage(&ctx.device, y_size, uv_size);
            self.gpu_y = gy;
            self.gpu_u = gu;
            self.gpu_v = gv;
            self.gpu_y_size = y_size;
            self.gpu_uv_size = uv_size;
        }

        let uniform = RgbToYuvUniform {
            width,
            height,
            y_u32_stride: y_stride / 4,
            uv_u32_stride: uv_stride / 4,
        };
        ctx.queue
            .write_buffer(&self.uniform_buf, 0, bytemuck::bytes_of(&uniform));

        let bg = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("rgb_to_yuv_bg"),
            layout: &self.bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(linear_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: self.gpu_y.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: self.gpu_u.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: self.gpu_v.as_entire_binding(),
                },
            ],
        });

        let slot = self.staging.next_slot(&ctx.device, y_size, uv_size);
        let mut enc = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("rgb_to_yuv_enc"),
            });

        {
            let mut cpass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("rgb_to_yuv_pass"),
                timestamp_writes: None,
            });
            cpass.set_bind_group(0, &bg, &[]);

            cpass.set_pipeline(&self.y_pipeline);
            let y_u32_cols = width.div_ceil(4);
            cpass.dispatch_workgroups(y_u32_cols.div_ceil(8), height.div_ceil(8), 1);

            cpass.set_pipeline(&self.uv_pipeline);
            let uv_u32_cols = uv_w.div_ceil(4);
            cpass.dispatch_workgroups(uv_u32_cols.div_ceil(8), uv_h.div_ceil(8), 1);
        }

        enc.copy_buffer_to_buffer(&self.gpu_y, 0, &slot.y_buf, 0, y_size);
        enc.copy_buffer_to_buffer(&self.gpu_u, 0, &slot.u_buf, 0, uv_size);
        enc.copy_buffer_to_buffer(&self.gpu_v, 0, &slot.v_buf, 0, uv_size);
        ctx.queue.submit([enc.finish()]);

        let y = map_and_unpad(ctx, &slot.y_buf, y_size, width, height, y_stride)?;
        let u = map_and_unpad(ctx, &slot.u_buf, uv_size, uv_w, uv_h, uv_stride)?;
        let v = map_and_unpad(ctx, &slot.v_buf, uv_size, uv_w, uv_h, uv_stride)?;

        Ok(Yuv420pPlanes {
            width,
            height,
            y,
            u,
            v,
        })
    }
}

pub fn readback_rgba8(
    ctx: &GpuContext,
    texture: &wgpu::Texture,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, RenderError> {
    if width == 0 || height == 0 {
        return Err(RenderError::InvalidDimensions(width, height));
    }
    let row_bytes = width * 4;
    let padded_bpr = align_bytes_per_row(row_bytes);
    let total_size = (padded_bpr as u64) * (height as u64);

    let staging = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("rgba8_readback_staging"),
        size: total_size,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let mut enc = ctx
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("rgba8_readback_enc"),
        });
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &staging,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded_bpr),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    ctx.queue.submit([enc.finish()]);

    map_and_unpad(ctx, &staging, total_size, row_bytes, height, padded_bpr)
}

fn alloc_gpu_storage(
    device: &wgpu::Device,
    y_size: u64,
    uv_size: u64,
) -> (wgpu::Buffer, wgpu::Buffer, wgpu::Buffer) {
    let make = |label, size: u64| {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: size.max(256),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        })
    };
    (
        make("gpu_y_storage", y_size),
        make("gpu_u_storage", uv_size),
        make("gpu_v_storage", uv_size),
    )
}

fn map_and_unpad(
    ctx: &GpuContext,
    buf: &wgpu::Buffer,
    size: u64,
    row_bytes: u32,
    rows: u32,
    padded_stride: u32,
) -> Result<Vec<u8>, RenderError> {
    let slice = buf.slice(0..size);
    let (tx, rx) = mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    ctx.device.poll(wgpu::PollType::wait_indefinitely())?;
    rx.recv().map_err(|_| wgpu::BufferAsyncError)??;

    let mut tight = Vec::with_capacity((row_bytes as usize) * (rows as usize));
    {
        let mapped = slice
            .get_mapped_range()
            .map_err(|_| wgpu::BufferAsyncError)?;
        let stride = padded_stride as usize;
        let rb = row_bytes as usize;
        for r in 0..rows as usize {
            let start = r * stride;
            tight.extend_from_slice(&mapped[start..start + rb]);
        }
    }
    buf.unmap();
    Ok(tight)
}

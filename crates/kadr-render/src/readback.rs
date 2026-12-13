use crate::context::{GpuContext, RenderError};
use crate::effects::RgbToYuvUniform;
use crate::wgpu;
use std::collections::VecDeque;
use std::sync::mpsc;

pub fn align_bytes_per_row(unaligned: u32) -> u32 {
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    unaligned.div_ceil(align) * align
}

#[derive(Clone, Debug, Default)]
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

    fn acquire_slot_idx(&mut self, device: &wgpu::Device, y_size: u64, uv_size: u64) -> usize {
        let idx = self.cursor;
        self.cursor = (self.cursor + 1) % self.slots.len();
        self.slots[idx].ensure_size(device, y_size, uv_size);
        idx
    }
}

struct PendingReadback {
    slot_idx: usize,
    frame_idx: i64,
    width: u32,
    height: u32,
    uv_w: u32,
    uv_h: u32,
    y_stride: u32,
    uv_stride: u32,
    y_size: u64,
    uv_size: u64,
    rx_y: mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>,
    rx_u: mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>,
    rx_v: mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>,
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
    pending: VecDeque<PendingReadback>,
}

pub fn supports_compute_yuv_readback(device: &wgpu::Device) -> bool {
    let limits = device.limits();
    limits.max_storage_buffers_per_shader_stage >= 3
        && limits.max_compute_workgroups_per_dimension > 0
        && limits.max_compute_invocations_per_workgroup >= 64
}

impl YuvReadback {
    pub fn try_new(device: &wgpu::Device) -> Option<Self> {
        if !supports_compute_yuv_readback(device) {
            return None;
        }
        Some(Self::new_unchecked(device))
    }

    pub fn new(device: &wgpu::Device) -> Self {
        Self::try_new(device)
            .expect("GPU device does not meet compute storage buffer limits for YuvReadback")
    }

    fn new_unchecked(device: &wgpu::Device) -> Self {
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
            pending: VecDeque::with_capacity(3),
        }
    }

    pub fn capacity(&self) -> usize {
        self.staging.slots.len()
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    pub fn enqueue_convert(
        &mut self,
        ctx: &GpuContext,
        linear_view: &wgpu::TextureView,
        width: u32,
        height: u32,
        frame_idx: i64,
    ) -> Result<(), RenderError> {
        if width == 0 || height == 0 {
            return Err(RenderError::InvalidDimensions(width, height));
        }
        assert!(
            self.pending.len() < self.staging.slots.len(),
            "YUV readback staging pool is full; collect_oldest before enqueue_convert"
        );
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

        let slot_idx = self.staging.acquire_slot_idx(&ctx.device, y_size, uv_size);
        let slot = &self.staging.slots[slot_idx];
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

        let rx_y = start_map_async(&slot.y_buf, y_size);
        let rx_u = start_map_async(&slot.u_buf, uv_size);
        let rx_v = start_map_async(&slot.v_buf, uv_size);

        self.pending.push_back(PendingReadback {
            slot_idx,
            frame_idx,
            width,
            height,
            uv_w,
            uv_h,
            y_stride,
            uv_stride,
            y_size,
            uv_size,
            rx_y,
            rx_u,
            rx_v,
        });
        Ok(())
    }

    pub fn collect_oldest_into(
        &mut self,
        ctx: &GpuContext,
        dst: &mut Yuv420pPlanes,
    ) -> Result<Option<i64>, RenderError> {
        let Some(req) = self.pending.pop_front() else {
            return Ok(None);
        };
        let slot = &self.staging.slots[req.slot_idx];
        let res_y = await_map_rx(ctx, &req.rx_y);
        let res_u = await_map_rx(ctx, &req.rx_u);
        let res_v = await_map_rx(ctx, &req.rx_v);

        if res_y.is_err() || res_u.is_err() || res_v.is_err() {
            if res_y.is_ok() {
                slot.y_buf.unmap();
            }
            if res_u.is_ok() {
                slot.u_buf.unmap();
            }
            if res_v.is_ok() {
                slot.v_buf.unmap();
            }
            return Err(res_y.and(res_u).and(res_v).unwrap_err());
        }

        let ry = unpad_mapped_into(
            &slot.y_buf,
            req.y_size,
            req.width,
            req.height,
            req.y_stride,
            &mut dst.y,
        );
        let ru = unpad_mapped_into(
            &slot.u_buf,
            req.uv_size,
            req.uv_w,
            req.uv_h,
            req.uv_stride,
            &mut dst.u,
        );
        let rv = unpad_mapped_into(
            &slot.v_buf,
            req.uv_size,
            req.uv_w,
            req.uv_h,
            req.uv_stride,
            &mut dst.v,
        );

        slot.y_buf.unmap();
        slot.u_buf.unmap();
        slot.v_buf.unmap();

        ry?;
        ru?;
        rv?;
        dst.width = req.width;
        dst.height = req.height;
        Ok(Some(req.frame_idx))
    }

    pub fn collect_oldest(
        &mut self,
        ctx: &GpuContext,
    ) -> Result<Option<(i64, Yuv420pPlanes)>, RenderError> {
        let mut planes = Yuv420pPlanes::default();
        match self.collect_oldest_into(ctx, &mut planes)? {
            Some(idx) => Ok(Some((idx, planes))),
            None => Ok(None),
        }
    }

    pub fn discard_pending(&mut self, ctx: &GpuContext) {
        while let Some(req) = self.pending.pop_front() {
            let slot = &self.staging.slots[req.slot_idx];
            if await_map_rx(ctx, &req.rx_y).is_ok() {
                slot.y_buf.unmap();
            }
            if await_map_rx(ctx, &req.rx_u).is_ok() {
                slot.u_buf.unmap();
            }
            if await_map_rx(ctx, &req.rx_v).is_ok() {
                slot.v_buf.unmap();
            }
        }
    }

    pub fn convert_and_readback(
        &mut self,
        ctx: &GpuContext,
        linear_view: &wgpu::TextureView,
        width: u32,
        height: u32,
    ) -> Result<Yuv420pPlanes, RenderError> {
        self.discard_pending(ctx);
        self.enqueue_convert(ctx, linear_view, width, height, 0)?;
        let (_, planes) = self
            .collect_oldest(ctx)?
            .ok_or(RenderError::BufferAsync(wgpu::BufferAsyncError))?;
        Ok(planes)
    }
}

/// CPU fallback converting sRGB-encoded `RGBA8` pixels into limited-range BT.709 `YUV420P` planes.
pub fn rgba8_to_yuv420p_bt709(rgba: &[u8], width: u32, height: u32, dst: &mut Yuv420pPlanes) {
    let w = width as usize;
    let h = height as usize;
    let cw = width.div_ceil(2) as usize;
    let ch = height.div_ceil(2) as usize;
    dst.width = width;
    dst.height = height;
    dst.y.resize(w * h, 16);
    dst.u.resize(cw * ch, 128);
    dst.v.resize(cw * ch, 128);

    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let p = (row + x) * 4;
            if p + 2 < rgba.len() {
                let r = rgba[p] as f32 / 255.0;
                let g = rgba[p + 1] as f32 / 255.0;
                let b = rgba[p + 2] as f32 / 255.0;
                let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                dst.y[row + x] = (16.0 + 219.0 * luma).round().clamp(16.0, 235.0) as u8;
            }
        }
    }

    for cy in 0..ch {
        let y0 = (cy * 2).min(h.saturating_sub(1));
        let y1 = (cy * 2 + 1).min(h.saturating_sub(1));
        for cx in 0..cw {
            let x0 = (cx * 2).min(w.saturating_sub(1));
            let x1 = (cx * 2 + 1).min(w.saturating_sub(1));
            let mut r_sum = 0.0_f32;
            let mut g_sum = 0.0_f32;
            let mut b_sum = 0.0_f32;
            let mut count = 0.0_f32;
            for &(px, py) in &[(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
                let p = (py * w + px) * 4;
                if p + 2 < rgba.len() {
                    r_sum += rgba[p] as f32 / 255.0;
                    g_sum += rgba[p + 1] as f32 / 255.0;
                    b_sum += rgba[p + 2] as f32 / 255.0;
                    count += 1.0;
                }
            }
            if count > 0.0 {
                let r = r_sum / count;
                let g = g_sum / count;
                let b = b_sum / count;
                let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                let cb = (b - luma) / 1.8556;
                let cr = (r - luma) / 1.5748;
                dst.u[cy * cw + cx] = (128.0 + 224.0 * cb).round().clamp(16.0, 240.0) as u8;
                dst.v[cy * cw + cx] = (128.0 + 224.0 * cr).round().clamp(16.0, 240.0) as u8;
            }
        }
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

    let rx = start_map_async(&staging, total_size);
    await_map_rx(ctx, &rx)?;
    let tight = unpad_mapped_slice(&staging, total_size, row_bytes, height, padded_bpr);
    staging.unmap();
    tight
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

fn start_map_async(
    buf: &wgpu::Buffer,
    size: u64,
) -> mpsc::Receiver<Result<(), wgpu::BufferAsyncError>> {
    let (tx, rx) = mpsc::channel();
    buf.slice(0..size)
        .map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
    rx
}

fn await_map_rx(
    ctx: &GpuContext,
    rx: &mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>,
) -> Result<(), RenderError> {
    loop {
        match rx.try_recv() {
            Ok(res) => return Ok(res?),
            Err(mpsc::TryRecvError::Disconnected) => {
                return Err(RenderError::BufferAsync(wgpu::BufferAsyncError));
            }
            Err(mpsc::TryRecvError::Empty) => {
                ctx.device.poll(wgpu::PollType::wait_indefinitely())?;
            }
        }
    }
}

fn unpad_mapped_into(
    buf: &wgpu::Buffer,
    size: u64,
    row_bytes: u32,
    rows: u32,
    padded_stride: u32,
    dst: &mut Vec<u8>,
) -> Result<(), RenderError> {
    let slice = buf.slice(0..size);
    let mapped = slice
        .get_mapped_range()
        .map_err(|_| wgpu::BufferAsyncError)?;
    let total = (row_bytes as usize) * (rows as usize);
    dst.clear();
    if dst.capacity() < total {
        dst.reserve(total - dst.capacity());
    }
    let stride = padded_stride as usize;
    let rb = row_bytes as usize;
    for r in 0..rows as usize {
        let start = r * stride;
        dst.extend_from_slice(&mapped[start..start + rb]);
    }
    Ok(())
}

fn unpad_mapped_slice(
    buf: &wgpu::Buffer,
    size: u64,
    row_bytes: u32,
    rows: u32,
    padded_stride: u32,
) -> Result<Vec<u8>, RenderError> {
    let mut tight = Vec::with_capacity((row_bytes as usize) * (rows as usize));
    unpad_mapped_into(buf, size, row_bytes, rows, padded_stride, &mut tight)?;
    Ok(tight)
}

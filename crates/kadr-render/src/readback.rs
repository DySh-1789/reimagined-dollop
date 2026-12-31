use crate::context::{GpuContext, RenderError};
use crate::effects::RgbToYuvUniform;
use crate::wgpu;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

const MAP_POLL_TIMEOUT: Duration = Duration::from_secs(10);

pub fn align_bytes_per_row(unaligned: u32) -> u32 {
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    unaligned.div_ceil(align).checked_mul(align).unwrap_or(0)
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
    buf: wgpu::Buffer,
    size: u64,
    in_use: Arc<AtomicBool>,
    quarantined: bool,
}

impl StagingSlot {
    fn new(device: &wgpu::Device, size: u64) -> Self {
        let alloc = size.max(256);
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("staging_yuv"),
            size: alloc,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            buf,
            size: alloc,
            in_use: Arc::new(AtomicBool::new(false)),
            quarantined: false,
        }
    }

    fn ensure_size(&mut self, device: &wgpu::Device, size: u64) {
        if self.size < size {
            *self = Self::new(device, size);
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
            .map(|_| StagingSlot::new(device, 256))
            .collect();
        Self { slots, cursor: 0 }
    }

    fn acquire_slot_idx(
        &mut self,
        device: &wgpu::Device,
        total_size: u64,
    ) -> Option<(usize, Arc<AtomicBool>)> {
        let n = self.slots.len();
        for offset in 0..n {
            let idx = (self.cursor + offset) % n;
            if !self.slots[idx].quarantined && !self.slots[idx].in_use.load(Ordering::Acquire) {
                self.cursor = (idx + 1) % n;
                self.slots[idx].ensure_size(device, total_size);
                self.slots[idx].in_use.store(true, Ordering::Release);
                return Some((idx, Arc::clone(&self.slots[idx].in_use)));
            }
        }
        None
    }
}

/// Handle returned by [`YuvReadback::encode_convert`] to be passed to [`YuvReadback::finish_enqueue`]
/// immediately after the command encoder has been submitted to the GPU queue.
pub struct EncodedYuvJob {
    slot_idx: usize,
    slot_in_use: Arc<AtomicBool>,
    consumed: bool,
    width: u32,
    height: u32,
    uv_w: u32,
    uv_h: u32,
    y_stride: u32,
    uv_stride: u32,
    y_size: u64,
    uv_size: u64,
    total_size: u64,
}

impl Drop for EncodedYuvJob {
    fn drop(&mut self) {
        if !self.consumed {
            self.slot_in_use.store(false, Ordering::Release);
        }
    }
}

struct PendingReadback {
    slot_idx: usize,
    frame_idx: i64,
    width: u32,
    height: u32,
    #[allow(dead_code)]
    uv_w: u32,
    #[allow(dead_code)]
    uv_h: u32,
    y_stride: u32,
    uv_stride: u32,
    y_size: u64,
    uv_size: u64,
    total_size: u64,
    rx: mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>,
}

/// Computes the 4-byte-aligned NV12 interleaved UV plane stride (`uv_w * 2` rounded up to 4).
pub const fn nv12_uv_stride(uv_w: u32) -> u32 {
    uv_w.saturating_mul(2).saturating_add(3) & !3
}

pub struct YuvReadback {
    nv12: bool,
    bgl: wgpu::BindGroupLayout,
    pipeline: wgpu::ComputePipeline,
    uniform_buf: wgpu::Buffer,
    gpu_buf: wgpu::Buffer,
    gpu_buf_size: u64,
    gpu_buf_gen: u64,
    cached_bg: Option<(wgpu::TextureView, u64, wgpu::BindGroup)>,
    bg_creates: u64,
    staging: StagingPool,
    pending: VecDeque<PendingReadback>,
}

pub fn supports_compute_yuv_readback(device: &wgpu::Device) -> bool {
    let limits = device.limits();
    limits.max_storage_buffers_per_shader_stage >= 1
        && limits.max_compute_workgroups_per_dimension > 0
        && limits.max_compute_invocations_per_workgroup >= 64
}

impl YuvReadback {
    pub fn try_new(device: &wgpu::Device) -> Option<Self> {
        if !supports_compute_yuv_readback(device) {
            return None;
        }
        Some(Self::new_unchecked(device, false))
    }

    /// Creates a compute readback pipeline targeting the interleaved NV12 entry point (`cs_nv12`).
    pub fn try_new_nv12(device: &wgpu::Device) -> Option<Self> {
        if !supports_compute_yuv_readback(device) {
            return None;
        }
        Some(Self::new_unchecked(device, true))
    }

    pub const fn is_nv12(&self) -> bool {
        self.nv12
    }

    fn new_unchecked(device: &wgpu::Device, nv12: bool) -> Self {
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
            ],
        });

        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("rgb_to_yuv_pl"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });

        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("rgb_to_yuv_pipe"),
            layout: Some(&pl),
            module: &shader,
            entry_point: Some(if nv12 { "cs_nv12" } else { "cs_yuv" }),
            compilation_options: Default::default(),
            cache: None,
        });

        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rgb_to_yuv_uniform"),
            size: std::mem::size_of::<RgbToYuvUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let gpu_buf = alloc_gpu_storage(device, 256);

        Self {
            nv12,
            bgl,
            pipeline,
            uniform_buf,
            gpu_buf,
            gpu_buf_size: 256,
            gpu_buf_gen: 1,
            cached_bg: None,
            bg_creates: 0,
            staging: StagingPool::new(device, 3),
            pending: VecDeque::with_capacity(3),
        }
    }

    pub fn bind_group_creates(&self) -> u64 {
        self.bg_creates
    }

    pub fn clear_cached_bg(&mut self) {
        self.cached_bg = None;
    }

    pub fn shrink_buffers(&mut self, device: &wgpu::Device) {
        self.cached_bg = None;
        if self.pending.is_empty() {
            if self.gpu_buf_size > 256 {
                self.gpu_buf = alloc_gpu_storage(device, 256);
                self.gpu_buf_size = 256;
                self.gpu_buf_gen = self.gpu_buf_gen.wrapping_add(1);
            }
            for slot in &mut self.staging.slots {
                if !slot.quarantined && !slot.in_use.load(Ordering::Acquire) && slot.size > 256 {
                    *slot = StagingSlot::new(device, 256);
                }
            }
        }
    }

    pub fn capacity(&self) -> usize {
        self.staging.slots.len()
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Encodes the single-pass RGB->YUV420p compute shader and staging copy into `enc`.
    /// Caller must submit `enc` and then call [`Self::finish_enqueue`] with the returned handle.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_convert(
        &mut self,
        enc: &mut wgpu::CommandEncoder,
        ctx: &GpuContext,
        src_view: &wgpu::TextureView,
        width: u32,
        height: u32,
        skip_srgb_encode: bool,
    ) -> Result<EncodedYuvJob, RenderError> {
        if width == 0 || height == 0 {
            return Err(RenderError::InvalidDimensions(width, height));
        }
        if self.pending.len() >= self.staging.slots.len() {
            return Err(RenderError::StagingPoolExhausted);
        }
        let uv_w = width.div_ceil(2);
        let uv_h = height.div_ceil(2);
        // Compute shader writes into a storage buffer copied via copy_buffer_to_buffer,
        // which only requires 4-byte alignment (matches y_u32_stride / uv_u32_stride).
        let y_stride = (width.saturating_add(3)) & !3;
        let uv_stride = if self.nv12 {
            nv12_uv_stride(uv_w)
        } else {
            (uv_w.saturating_add(3)) & !3
        };
        if y_stride == 0 || uv_stride == 0 {
            return Err(RenderError::InvalidDimensions(width, height));
        }
        let y_size = (y_stride as u64) * (height as u64);
        let uv_size = (uv_stride as u64) * (uv_h as u64);
        let total_size = if self.nv12 {
            y_size + uv_size
        } else {
            y_size + uv_size * 2
        };

        if self.gpu_buf_size < total_size {
            self.gpu_buf = alloc_gpu_storage(&ctx.device, total_size);
            self.gpu_buf_size = total_size;
            self.gpu_buf_gen = self.gpu_buf_gen.wrapping_add(1);
            self.cached_bg = None;
        }

        let uniform = RgbToYuvUniform {
            width,
            height,
            y_u32_stride: y_stride / 4,
            uv_u32_stride: uv_stride / 4,
            u_offset_u32: (y_size / 4) as u32,
            v_offset_u32: if self.nv12 {
                0
            } else {
                ((y_size + uv_size) / 4) as u32
            },
            skip_srgb_encode: u32::from(skip_srgb_encode),
            _pad: 0,
        };
        ctx.queue
            .write_buffer(&self.uniform_buf, 0, bytemuck::bytes_of(&uniform));

        let cache_valid = self
            .cached_bg
            .as_ref()
            .is_some_and(|(v, g, _)| v == src_view && *g == self.gpu_buf_gen);
        if !cache_valid {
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
                        resource: wgpu::BindingResource::TextureView(src_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: self.gpu_buf.as_entire_binding(),
                    },
                ],
            });
            self.bg_creates = self.bg_creates.saturating_add(1);
            self.cached_bg = Some((src_view.clone(), self.gpu_buf_gen, bg));
        }

        let (slot_idx, slot_in_use) = self
            .staging
            .acquire_slot_idx(&ctx.device, total_size)
            .ok_or(RenderError::StagingPoolExhausted)?;
        let slot = &self.staging.slots[slot_idx];

        if let Some((_, _, bg)) = &self.cached_bg {
            let mut cpass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("rgb_to_yuv_pass"),
                timestamp_writes: None,
            });
            cpass.set_bind_group(0, bg, &[]);
            cpass.set_pipeline(&self.pipeline);
            let tiles_x = width.div_ceil(8);
            let tiles_y = height.div_ceil(2);
            cpass.dispatch_workgroups(tiles_x.div_ceil(8), tiles_y.div_ceil(8), 1);
        }

        enc.copy_buffer_to_buffer(&self.gpu_buf, 0, &slot.buf, 0, total_size);

        Ok(EncodedYuvJob {
            slot_idx,
            slot_in_use,
            consumed: false,
            width,
            height,
            uv_w,
            uv_h,
            y_stride,
            uv_stride,
            y_size,
            uv_size,
            total_size,
        })
    }

    /// Starts async readback mapping for a job encoded via [`Self::encode_convert`] after submit.
    pub fn finish_enqueue(&mut self, mut job: EncodedYuvJob, frame_idx: i64) {
        job.consumed = true;
        let slot = &self.staging.slots[job.slot_idx];
        let rx = start_map_async(&slot.buf, job.total_size);
        self.pending.push_back(PendingReadback {
            slot_idx: job.slot_idx,
            frame_idx,
            width: job.width,
            height: job.height,
            uv_w: job.uv_w,
            uv_h: job.uv_h,
            y_stride: job.y_stride,
            uv_stride: job.uv_stride,
            y_size: job.y_size,
            uv_size: job.uv_size,
            total_size: job.total_size,
            rx,
        });
    }

    pub fn enqueue_convert(
        &mut self,
        ctx: &GpuContext,
        linear_view: &wgpu::TextureView,
        width: u32,
        height: u32,
        frame_idx: i64,
    ) -> Result<(), RenderError> {
        let mut enc = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("rgb_to_yuv_enc"),
            });
        let job = self.encode_convert(&mut enc, ctx, linear_view, width, height, false)?;
        ctx.queue.submit([enc.finish()]);
        self.finish_enqueue(job, frame_idx);
        Ok(())
    }

    /// Maps the oldest pending readback slot and invokes `f` with the raw plane slices,
    /// dimensions, row strides, and frame index without copying into [`Yuv420pPlanes`].
    pub fn with_oldest_mapped<F, R>(
        &mut self,
        ctx: &GpuContext,
        f: F,
    ) -> Result<Option<R>, RenderError>
    where
        F: FnOnce(i64, u32, u32, &[u8], u32, &[u8], &[u8], u32) -> R,
    {
        let Some(req) = self.pending.pop_front() else {
            return Ok(None);
        };
        if let Err(e) = await_map_rx(ctx, &req.rx) {
            let slot = &mut self.staging.slots[req.slot_idx];
            slot.quarantined = true;
            slot.in_use.store(false, Ordering::Release);
            self.cached_bg = None;
            return Err(e);
        }

        struct SlotGuard<'a> {
            buf: &'a wgpu::Buffer,
            in_use: &'a std::sync::atomic::AtomicBool,
        }
        impl Drop for SlotGuard<'_> {
            fn drop(&mut self) {
                self.buf.unmap();
                self.in_use.store(false, Ordering::Release);
            }
        }

        let slot = &self.staging.slots[req.slot_idx];
        let _guard = SlotGuard {
            buf: &slot.buf,
            in_use: &slot.in_use,
        };
        let slice = slot.buf.slice(0..req.total_size);
        let mapped = slice
            .get_mapped_range()
            .map_err(|_| wgpu::BufferAsyncError)?;
        let y_bytes = &mapped[0..req.y_size as usize];
        let u_start = req.y_size as usize;
        let u_bytes = &mapped[u_start..u_start + req.uv_size as usize];
        let v_start = u_start + req.uv_size as usize;
        let v_bytes = if self.nv12 {
            &[]
        } else {
            &mapped[v_start..v_start + req.uv_size as usize]
        };

        let out = f(
            req.frame_idx,
            req.width,
            req.height,
            y_bytes,
            req.y_stride,
            u_bytes,
            v_bytes,
            req.uv_stride,
        );
        drop(mapped);
        Ok(Some(out))
    }

    pub fn collect_oldest_into(
        &mut self,
        ctx: &GpuContext,
        dst: &mut Yuv420pPlanes,
    ) -> Result<Option<i64>, RenderError> {
        debug_assert!(
            !self.nv12,
            "collect_oldest_into expects I420 YuvReadback, not NV12"
        );
        self.with_oldest_mapped(
            ctx,
            |frame_idx, width, height, y_bytes, y_stride, u_bytes, v_bytes, uv_stride| {
                let uv_w = width.div_ceil(2);
                let uv_h = height.div_ceil(2);
                unpad_slice_into(y_bytes, width, height, y_stride, &mut dst.y);
                unpad_slice_into(u_bytes, uv_w, uv_h, uv_stride, &mut dst.u);
                unpad_slice_into(v_bytes, uv_w, uv_h, uv_stride, &mut dst.v);
                dst.width = width;
                dst.height = height;
                frame_idx
            },
        )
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
            let ok = await_map_rx(ctx, &req.rx).is_ok();
            let slot = &mut self.staging.slots[req.slot_idx];
            if ok {
                slot.buf.unmap();
            } else {
                slot.quarantined = true;
            }
            slot.in_use.store(false, Ordering::Release);
        }
        self.cached_bg = None;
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

/// Single-pass 2-row Q16 fixed-point BT.709 limited-range RGBA8 -> YUV420p band converter.
#[inline]
#[allow(clippy::too_many_arguments)]
fn convert_rgba_band_bt709(
    rgba: &[u8],
    w: usize,
    h: usize,
    cw: usize,
    cy_start: usize,
    cy_end: usize,
    y_out: &mut [u8],
    u_out: &mut [u8],
    v_out: &mut [u8],
) {
    // BT.709 limited-range Q16 coefficients:
    // Y  = 16  + ((11966*R + 40255*G + 4064*B + 32768) >> 16)
    // Cb = 128 + ((-1649*Rsum - 5547*Gsum + 7196*Bsum + 32768) >> 16)
    // Cr = 128 + (( 7196*Rsum - 6536*Gsum -  660*Bsum + 32768) >> 16)
    const YR: i32 = 11966;
    const YG: i32 = 40255;
    const YB: i32 = 4064;
    const UR: i32 = -1649;
    const UG: i32 = -5547;
    const UB: i32 = 7196;
    const VR: i32 = 7196;
    const VG: i32 = -6536;
    const VB: i32 = -660;

    let row_bytes = w * 4;
    let pairs_x = w / 2;
    let odd_x = (w & 1) != 0;

    for cy in cy_start..cy_end {
        let y0 = cy * 2;
        let y1 = (y0 + 1).min(h - 1);
        let has_y1 = y0 + 1 < h;

        let rgba0 = &rgba[y0 * row_bytes..(y0 + 1) * row_bytes];
        let rgba1 = &rgba[y1 * row_bytes..(y1 + 1) * row_bytes];

        let local_cy = cy - cy_start;
        let y_row0_off = local_cy * 2 * w;
        let y_row1_off = y_row0_off + w;
        let uv_off = local_cy * cw;

        for cx in 0..pairs_x {
            let x0 = cx * 2;
            let p0 = x0 * 4;

            let r00 = rgba0[p0] as i32;
            let g00 = rgba0[p0 + 1] as i32;
            let b00 = rgba0[p0 + 2] as i32;
            let r10 = rgba0[p0 + 4] as i32;
            let g10 = rgba0[p0 + 5] as i32;
            let b10 = rgba0[p0 + 6] as i32;

            let r01 = rgba1[p0] as i32;
            let g01 = rgba1[p0 + 1] as i32;
            let b01 = rgba1[p0 + 2] as i32;
            let r11 = rgba1[p0 + 4] as i32;
            let g11 = rgba1[p0 + 5] as i32;
            let b11 = rgba1[p0 + 6] as i32;

            y_out[y_row0_off + x0] =
                (16 + ((YR * r00 + YG * g00 + YB * b00 + 32768) >> 16)).clamp(16, 235) as u8;
            y_out[y_row0_off + x0 + 1] =
                (16 + ((YR * r10 + YG * g10 + YB * b10 + 32768) >> 16)).clamp(16, 235) as u8;
            if has_y1 {
                y_out[y_row1_off + x0] =
                    (16 + ((YR * r01 + YG * g01 + YB * b01 + 32768) >> 16)).clamp(16, 235) as u8;
                y_out[y_row1_off + x0 + 1] =
                    (16 + ((YR * r11 + YG * g11 + YB * b11 + 32768) >> 16)).clamp(16, 235) as u8;
            }

            let rs = r00 + r10 + r01 + r11;
            let gs = g00 + g10 + g01 + g11;
            let bs = b00 + b10 + b01 + b11;
            u_out[uv_off + cx] =
                (128 + ((UR * rs + UG * gs + UB * bs + 32768) >> 16)).clamp(16, 240) as u8;
            v_out[uv_off + cx] =
                (128 + ((VR * rs + VG * gs + VB * bs + 32768) >> 16)).clamp(16, 240) as u8;
        }

        if odd_x {
            let x0 = w - 1;
            let p0 = x0 * 4;
            let r00 = rgba0[p0] as i32;
            let g00 = rgba0[p0 + 1] as i32;
            let b00 = rgba0[p0 + 2] as i32;
            let r01 = rgba1[p0] as i32;
            let g01 = rgba1[p0 + 1] as i32;
            let b01 = rgba1[p0 + 2] as i32;

            y_out[y_row0_off + x0] =
                (16 + ((YR * r00 + YG * g00 + YB * b00 + 32768) >> 16)).clamp(16, 235) as u8;
            if has_y1 {
                y_out[y_row1_off + x0] =
                    (16 + ((YR * r01 + YG * g01 + YB * b01 + 32768) >> 16)).clamp(16, 235) as u8;
            }
            let rs = (r00 + r01) * 2;
            let gs = (g00 + g01) * 2;
            let bs = (b00 + b01) * 2;
            u_out[uv_off + pairs_x] =
                (128 + ((UR * rs + UG * gs + UB * bs + 32768) >> 16)).clamp(16, 240) as u8;
            v_out[uv_off + pairs_x] =
                (128 + ((VR * rs + VG * gs + VB * bs + 32768) >> 16)).clamp(16, 240) as u8;
        }
    }
}

/// CPU fallback converting sRGB-encoded `RGBA8` pixels into limited-range BT.709 `YUV420P` planes.
/// Uses single-pass 2-row Q16 fixed-point math, parallelized across bands for HD/4K frames.
pub fn rgba8_to_yuv420p_bt709(rgba: &[u8], width: u32, height: u32, dst: &mut Yuv420pPlanes) {
    let w = width as usize;
    let h = height as usize;
    let cw = width.div_ceil(2) as usize;
    let ch = height.div_ceil(2) as usize;
    dst.width = width;
    dst.height = height;

    let (Some(y_len), Some(uv_len), Some(needed_rgba)) = (
        w.checked_mul(h),
        cw.checked_mul(ch),
        w.checked_mul(h).and_then(|px| px.checked_mul(4)),
    ) else {
        dst.y.clear();
        dst.u.clear();
        dst.v.clear();
        return;
    };

    if w == 0 || h == 0 || rgba.len() < needed_rgba {
        dst.y.clear();
        dst.u.clear();
        dst.v.clear();
        return;
    }

    dst.y.resize(y_len, 16);
    dst.u.resize(uv_len, 128);
    dst.v.resize(uv_len, 128);

    let threads = if w * h >= 640 * 360 {
        std::thread::available_parallelism()
            .map(|n| n.get().clamp(1, 4))
            .unwrap_or(1)
            .min(ch.max(1))
    } else {
        1
    };

    if threads <= 1 {
        convert_rgba_band_bt709(rgba, w, h, cw, 0, ch, &mut dst.y, &mut dst.u, &mut dst.v);
        return;
    }

    let band_ch = ch.div_ceil(threads);
    std::thread::scope(|scope| {
        let mut y_rem = dst.y.as_mut_slice();
        let mut u_rem = dst.u.as_mut_slice();
        let mut v_rem = dst.v.as_mut_slice();
        let mut cy_start = 0usize;

        while cy_start < ch {
            let cy_end = (cy_start + band_ch).min(ch);
            let rows_in_band = (cy_end * 2).min(h) - cy_start * 2;
            let (y_band, y_rest) = y_rem.split_at_mut(rows_in_band * w);
            let (u_band, u_rest) = u_rem.split_at_mut((cy_end - cy_start) * cw);
            let (v_band, v_rest) = v_rem.split_at_mut((cy_end - cy_start) * cw);
            y_rem = y_rest;
            u_rem = u_rest;
            v_rem = v_rest;

            scope.spawn(move || {
                convert_rgba_band_bt709(rgba, w, h, cw, cy_start, cy_end, y_band, u_band, v_band);
            });
            cy_start = cy_end;
        }
    });
}

/// Reusable staging buffer for CPU-fallback RGBA8 GPU-to-CPU readbacks without per-frame allocation.
pub struct RgbaReadback {
    staging: Option<(wgpu::Buffer, u64)>,
}

impl RgbaReadback {
    pub fn new() -> Self {
        Self { staging: None }
    }

    pub fn clear(&mut self) {
        self.staging = None;
    }

    pub fn readback_into(
        &mut self,
        ctx: &GpuContext,
        texture: &wgpu::Texture,
        width: u32,
        height: u32,
        dst: &mut Vec<u8>,
    ) -> Result<(), RenderError> {
        if width == 0 || height == 0 {
            return Err(RenderError::InvalidDimensions(width, height));
        }
        let row_bytes = width
            .checked_mul(4)
            .ok_or(RenderError::InvalidDimensions(width, height))?;
        let padded_bpr = align_bytes_per_row(row_bytes);
        if padded_bpr == 0 {
            return Err(RenderError::InvalidDimensions(width, height));
        }
        let total_size = (padded_bpr as u64) * (height as u64);

        let needs_alloc = self.staging.as_ref().is_none_or(|(_, sz)| *sz < total_size);
        if needs_alloc {
            let buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("rgba8_readback_staging"),
                size: total_size,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.staging = Some((buf, total_size));
        }
        let res = {
            let Some((staging, _)) = self.staging.as_ref() else {
                unreachable!("checked above");
            };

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
                    buffer: staging,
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

            let rx = start_map_async(staging, total_size);
            if let Err(e) = await_map_rx(ctx, &rx) {
                Err((e, true))
            } else {
                let inner = (|| -> Result<(), RenderError> {
                    let slice = staging.slice(0..total_size);
                    let mapped = slice
                        .get_mapped_range()
                        .map_err(|_| wgpu::BufferAsyncError)?;
                    unpad_slice_into(&mapped, row_bytes, height, padded_bpr, dst);
                    Ok(())
                })();
                staging.unmap();
                inner.map_err(|e| (e, false))
            }
        };
        match res {
            Ok(()) => Ok(()),
            Err((e, drop_staging)) => {
                if drop_staging {
                    self.staging = None;
                }
                Err(e)
            }
        }
    }
}

impl Default for RgbaReadback {
    fn default() -> Self {
        Self::new()
    }
}

pub fn readback_rgba8(
    ctx: &GpuContext,
    texture: &wgpu::Texture,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, RenderError> {
    let mut rb = RgbaReadback::new();
    let mut out = Vec::new();
    rb.readback_into(ctx, texture, width, height, &mut out)?;
    Ok(out)
}

fn alloc_gpu_storage(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("gpu_yuv_storage"),
        size: size.max(256),
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    })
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
    let deadline = Instant::now() + MAP_POLL_TIMEOUT;
    loop {
        match rx.try_recv() {
            Ok(res) => return Ok(res?),
            Err(mpsc::TryRecvError::Disconnected) => {
                return Err(RenderError::BufferAsync(wgpu::BufferAsyncError));
            }
            Err(mpsc::TryRecvError::Empty) => {
                let now = Instant::now();
                if now >= deadline {
                    return Err(RenderError::BufferAsync(wgpu::BufferAsyncError));
                }
                let remaining = deadline.saturating_duration_since(now);
                ctx.device.poll(wgpu::PollType::Wait {
                    submission_index: None,
                    timeout: Some(remaining),
                })?;
            }
        }
    }
}

fn unpad_slice_into(
    mapped: &[u8],
    row_bytes: u32,
    rows: u32,
    padded_stride: u32,
    dst: &mut Vec<u8>,
) {
    let total = (row_bytes as usize) * (rows as usize);
    dst.clear();
    dst.reserve(total);
    let stride = padded_stride as usize;
    let rb = row_bytes as usize;
    if stride == rb {
        dst.extend_from_slice(&mapped[..total]);
    } else {
        for r in 0..rows as usize {
            let start = r * stride;
            dst.extend_from_slice(&mapped[start..start + rb]);
        }
    }
}

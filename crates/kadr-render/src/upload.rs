use crate::wgpu;
use kadr_core::{ColorInfo, PixelFormat, VideoFrame};
use std::collections::HashMap;

pub struct UploadedFrame {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub color: ColorInfo,
    pub p0: wgpu::TextureView,
    pub p1: wgpu::TextureView,
    pub p2: wgpu::TextureView,
}

const MAX_UPLOAD_POOL_BYTES: usize = 64 * 1024 * 1024;
const STALE_BUCKET_FRAMES: u64 = 4;

struct PoolBucket {
    textures: Vec<(wgpu::Texture, wgpu::TextureView)>,
    cursor: usize,
    prev_used: usize,
    bytes_per_tex: usize,
    last_used_frame: u64,
}

pub struct FrameUploader {
    dummy_view: wgpu::TextureView,
    _dummy_tex: wgpu::Texture,
    pool: HashMap<(u32, u32, wgpu::TextureFormat), PoolBucket>,
    pooled_bytes: usize,
    frame_seq: u64,
}

impl FrameUploader {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let dummy_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kadr_dummy_1x1"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &dummy_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &[128u8],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(1),
                rows_per_image: Some(1),
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
        let dummy_view = dummy_tex.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            dummy_view,
            _dummy_tex: dummy_tex,
            pool: HashMap::new(),
            pooled_bytes: 0,
            frame_seq: 0,
        }
    }

    pub fn pooled_bytes(&self) -> usize {
        self.pooled_bytes
    }

    pub fn begin_frame(&mut self) {
        for bucket in self.pool.values_mut() {
            bucket.prev_used = bucket.cursor;
            bucket.cursor = 0;
        }
        self.frame_seq = self.frame_seq.wrapping_add(1);
        let cur = self.frame_seq;
        // Evict resolutions/formats not used in the last few frames so stale 4K/photo textures
        // release GPU/iGPU memory promptly.
        self.pool.retain(|_, b| {
            let keep = cur.saturating_sub(b.last_used_frame) <= STALE_BUCKET_FRAMES;
            if !keep {
                self.pooled_bytes = self
                    .pooled_bytes
                    .saturating_sub(b.textures.len() * b.bytes_per_tex);
            }
            keep
        });
        // Incremental LRU eviction when over budget: first trim surplus textures above prev_used,
        // then pop one texture at a time from the least-recently-used bucket.
        if self.pooled_bytes > MAX_UPLOAD_POOL_BYTES {
            for bucket in self.pool.values_mut() {
                while self.pooled_bytes > MAX_UPLOAD_POOL_BYTES
                    && bucket.textures.len() > bucket.prev_used
                {
                    bucket.textures.pop();
                    self.pooled_bytes = self.pooled_bytes.saturating_sub(bucket.bytes_per_tex);
                }
            }
            while self.pooled_bytes > MAX_UPLOAD_POOL_BYTES {
                let oldest_key = self
                    .pool
                    .iter()
                    .filter(|(_, b)| !b.textures.is_empty())
                    .min_by_key(|(_, b)| (b.last_used_frame, std::cmp::Reverse(b.bytes_per_tex)))
                    .map(|(k, _)| *k);
                let Some(key) = oldest_key else {
                    break;
                };
                let remove_bucket = if let Some(b) = self.pool.get_mut(&key) {
                    if b.textures.pop().is_some() {
                        self.pooled_bytes = self.pooled_bytes.saturating_sub(b.bytes_per_tex);
                    }
                    b.textures.is_empty()
                } else {
                    false
                };
                if remove_bucket {
                    self.pool.remove(&key);
                }
            }
        }
    }

    pub fn upload(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &VideoFrame,
    ) -> UploadedFrame {
        let w = frame.width.max(1);
        let h = frame.height.max(1);
        match frame.format {
            PixelFormat::Yuv420p => {
                let cw = w.div_ceil(2);
                let ch = h.div_ceil(2);
                let v0 = self.upload_plane(
                    device,
                    queue,
                    "y_plane",
                    w,
                    h,
                    wgpu::TextureFormat::R8Unorm,
                    &frame.planes[0].data,
                    frame.planes[0].stride,
                    1,
                );
                let v1 = self.upload_plane(
                    device,
                    queue,
                    "u_plane",
                    cw,
                    ch,
                    wgpu::TextureFormat::R8Unorm,
                    &frame.planes[1].data,
                    frame.planes[1].stride,
                    1,
                );
                let v2 = self.upload_plane(
                    device,
                    queue,
                    "v_plane",
                    cw,
                    ch,
                    wgpu::TextureFormat::R8Unorm,
                    &frame.planes[2].data,
                    frame.planes[2].stride,
                    1,
                );
                UploadedFrame {
                    width: w,
                    height: h,
                    format: frame.format,
                    color: frame.color,
                    p0: v0,
                    p1: v1,
                    p2: v2,
                }
            }
            PixelFormat::Nv12 => {
                let cw = w.div_ceil(2);
                let ch = h.div_ceil(2);
                let v0 = self.upload_plane(
                    device,
                    queue,
                    "nv12_y",
                    w,
                    h,
                    wgpu::TextureFormat::R8Unorm,
                    &frame.planes[0].data,
                    frame.planes[0].stride,
                    1,
                );
                let v1 = self.upload_plane(
                    device,
                    queue,
                    "nv12_uv",
                    cw,
                    ch,
                    wgpu::TextureFormat::Rg8Unorm,
                    &frame.planes[1].data,
                    frame.planes[1].stride,
                    2,
                );
                UploadedFrame {
                    width: w,
                    height: h,
                    format: frame.format,
                    color: frame.color,
                    p0: v0,
                    p1: v1,
                    p2: self.dummy_view.clone(),
                }
            }
            PixelFormat::Rgba8 => {
                let v0 = self.upload_plane(
                    device,
                    queue,
                    "rgba8",
                    w,
                    h,
                    wgpu::TextureFormat::Rgba8Unorm,
                    &frame.planes[0].data,
                    frame.planes[0].stride,
                    4,
                );
                UploadedFrame {
                    width: w,
                    height: h,
                    format: frame.format,
                    color: frame.color,
                    p0: v0,
                    p1: self.dummy_view.clone(),
                    p2: self.dummy_view.clone(),
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn upload_plane(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        label: &str,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
        data: &[u8],
        stride: u32,
        bpp: u32,
    ) -> wgpu::TextureView {
        let key = (width, height, format);
        let bytes_per_tex = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(bpp as usize);
        let cur_frame = self.frame_seq;
        let bucket = self.pool.entry(key).or_insert_with(|| PoolBucket {
            textures: Vec::new(),
            cursor: 0,
            prev_used: 0,
            bytes_per_tex,
            last_used_frame: cur_frame,
        });
        bucket.last_used_frame = cur_frame;
        if bucket.cursor == bucket.textures.len() {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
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
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            bucket.textures.push((tex, view));
            self.pooled_bytes = self.pooled_bytes.saturating_add(bytes_per_tex);
        }
        let (tex, view) = &bucket.textures[bucket.cursor];
        bucket.cursor += 1;

        let min_row = width * bpp;
        let bpr = stride.max(min_row);
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bpr),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        view.clone()
    }
}

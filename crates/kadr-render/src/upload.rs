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

pub struct FrameUploader {
    dummy_view: wgpu::TextureView,
    _dummy_tex: wgpu::Texture,
    pool: HashMap<(u32, u32, wgpu::TextureFormat), Vec<(wgpu::Texture, wgpu::TextureView)>>,
    cursors: HashMap<(u32, u32, wgpu::TextureFormat), usize>,
    total_pooled: usize,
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
            cursors: HashMap::new(),
            total_pooled: 0,
        }
    }

    pub fn begin_frame(&mut self) {
        for cursor in self.cursors.values_mut() {
            *cursor = 0;
        }
        if self.total_pooled > 64 {
            self.pool.clear();
            self.cursors.clear();
            self.total_pooled = 0;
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
        let cursor = self.cursors.entry(key).or_insert(0);
        let list = self.pool.entry(key).or_default();
        if *cursor == list.len() {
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
            list.push((tex, view));
            self.total_pooled += 1;
        }
        let (tex, view) = &list[*cursor];
        *cursor += 1;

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

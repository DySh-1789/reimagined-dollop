use crate::probe::MediaError;
use crate::pts_index::{PtsIndex, cache_file_for};
use crate::video_decoder::VideoDecoder;
use kadr_core::{MediaAsset, PixelFormat, Time, VideoFrame};
use std::path::Path;
use std::sync::Arc;

pub const THUMB_WIDTH: u32 = 160;
pub const THUMB_HEIGHT: u32 = 90;

#[derive(Clone, Debug)]
pub struct Thumbnail {
    pub width: u32,
    pub height: u32,
    pub rgba8: Vec<u8>,
}

pub fn load_or_generate_thumbnail(asset: &MediaAsset) -> Result<Thumbnail, MediaError> {
    if let Some(cache_path) = cache_file_for(&asset.path, "thumb.png")
        && cache_path.exists()
        && let Ok(img) = image::open(&cache_path)
    {
        let rgba = img.to_rgba8();
        let (w, h) = rgba.dimensions();
        return Ok(Thumbnail {
            width: w,
            height: h,
            rgba8: rgba.into_raw(),
        });
    }

    let thumb = if asset.is_image {
        let resized = image::open(&asset.path)?
            .thumbnail(THUMB_WIDTH, THUMB_HEIGHT)
            .to_rgba8();
        let (rw, rh) = resized.dimensions();
        Thumbnail {
            width: rw,
            height: rh,
            rgba8: resized.into_raw(),
        }
    } else if let Some(v) = &asset.video {
        let pts_idx = Arc::new(PtsIndex::build_or_load(&asset.path, v.stream_index.0)?);
        let mut dec = VideoDecoder::open_with_limits(
            &asset.path,
            v.stream_index.0,
            pts_idx,
            1,
            16 * 1024 * 1024,
        )?;
        let sample_t = Time(asset.duration.0 / 4);
        let vf = dec.decode_at(sample_t)?;
        frame_to_thumb_rgba(&vf)
    } else {
        // Audio-only asset: solid dark teal waveform icon placeholder
        let mut rgba8 = vec![0u8; (THUMB_WIDTH * THUMB_HEIGHT * 4) as usize];
        let (pixels, _) = rgba8.as_chunks_mut::<4>();
        for px in pixels {
            *px = [28, 52, 68, 255];
        }
        Thumbnail {
            width: THUMB_WIDTH,
            height: THUMB_HEIGHT,
            rgba8,
        }
    };

    if let Some(cache_path) = cache_file_for(&asset.path, "thumb.png") {
        save_png(&cache_path, &thumb);
    }
    Ok(thumb)
}

fn save_png(path: &Path, thumb: &Thumbnail) {
    if let Some(img) = image::ImageBuffer::<image::Rgba<u8>, &[u8]>::from_raw(
        thumb.width,
        thumb.height,
        thumb.rgba8.as_slice(),
    ) {
        let mut buf = std::io::Cursor::new(Vec::new());
        if img.write_to(&mut buf, image::ImageFormat::Png).is_ok() {
            let _ = crate::pts_index::atomic_write_bytes(path, buf.get_ref());
        }
    }
}

/// Computes aspect-preserving thumbnail dimensions fitting inside `THUMB_WIDTH x THUMB_HEIGHT`.
fn fit_thumb_dims(src_w: u32, src_h: u32) -> (u32, u32) {
    let sw = src_w.max(1) as f64;
    let sh = src_h.max(1) as f64;
    let scale = (THUMB_WIDTH as f64 / sw).min(THUMB_HEIGHT as f64 / sh);
    let dst_w = (sw * scale).round().clamp(1.0, THUMB_WIDTH as f64) as u32;
    let dst_h = (sh * scale).round().clamp(1.0, THUMB_HEIGHT as f64) as u32;
    (dst_w, dst_h)
}

/// Downsamples directly from `VideoFrame` into an aspect-preserving RGBA8 thumbnail (~<=58 KiB)
/// without allocating a full-resolution RGBA intermediate buffer, respecting `Plane::stride`.
pub(crate) fn frame_to_thumb_rgba(vf: &VideoFrame) -> Thumbnail {
    let src_w = vf.width.max(1);
    let src_h = vf.height.max(1);
    let (dst_w, dst_h) = fit_thumb_dims(src_w, src_h);
    let mut out = vec![0u8; (dst_w * dst_h * 4) as usize];

    for dy in 0..dst_h {
        let sy = ((dy as u64 * src_h as u64) / dst_h as u64).min((src_h - 1) as u64) as u32;
        for dx in 0..dst_w {
            let sx = ((dx as u64 * src_w as u64) / dst_w as u64).min((src_w - 1) as u64) as u32;
            let dst_idx = (dy * dst_w + dx) as usize;
            match vf.format {
                PixelFormat::Rgba8 => {
                    let stride = vf.planes[0].stride.max(src_w * 4) as usize;
                    let s = (sy as usize) * stride + (sx as usize) * 4;
                    let d = dst_idx * 4;
                    if s + 4 <= vf.planes[0].data.len() {
                        out[d..d + 4].copy_from_slice(&vf.planes[0].data[s..s + 4]);
                    }
                }
                PixelFormat::Yuv420p => {
                    let cw = src_w.div_ceil(2);
                    let y_stride = vf.planes[0].stride.max(src_w) as usize;
                    let u_stride = vf.planes[1].stride.max(cw) as usize;
                    let v_stride = vf.planes[2].stride.max(cw) as usize;
                    let yi = (sy as usize) * y_stride + (sx as usize);
                    let ui = ((sy / 2) as usize) * u_stride + ((sx / 2) as usize);
                    let vi = ((sy / 2) as usize) * v_stride + ((sx / 2) as usize);
                    let y = vf.planes[0].data.get(yi).copied().unwrap_or(16) as f32;
                    let u = vf.planes[1].data.get(ui).copied().unwrap_or(128) as f32;
                    let v = vf.planes[2].data.get(vi).copied().unwrap_or(128) as f32;
                    write_yuv_px(&mut out, dst_idx, y, u, v);
                }
                PixelFormat::Nv12 => {
                    let cw = src_w.div_ceil(2);
                    let y_stride = vf.planes[0].stride.max(src_w) as usize;
                    let uv_stride = vf.planes[1].stride.max(cw * 2) as usize;
                    let yi = (sy as usize) * y_stride + (sx as usize);
                    let uv_i = ((sy / 2) as usize) * uv_stride + ((sx / 2) as usize) * 2;
                    let y = vf.planes[0].data.get(yi).copied().unwrap_or(16) as f32;
                    let u = vf.planes[1].data.get(uv_i).copied().unwrap_or(128) as f32;
                    let v = vf.planes[1].data.get(uv_i + 1).copied().unwrap_or(128) as f32;
                    write_yuv_px(&mut out, dst_idx, y, u, v);
                }
            }
        }
    }

    Thumbnail {
        width: dst_w,
        height: dst_h,
        rgba8: out,
    }
}

fn write_yuv_px(out: &mut [u8], idx: usize, y_raw: f32, cb_raw: f32, cr_raw: f32) {
    let y = (y_raw - 16.0) * (255.0 / 219.0);
    let cb = (cb_raw - 128.0) * (255.0 / 224.0);
    let cr = (cr_raw - 128.0) * (255.0 / 224.0);
    let r = (y + 1.5748 * cr).clamp(0.0, 255.0) as u8;
    let g = (y - 0.1873 * cb - 0.4681 * cr).clamp(0.0, 255.0) as u8;
    let b = (y + 1.8556 * cb).clamp(0.0, 255.0) as u8;
    let p = idx * 4;
    out[p] = r;
    out[p + 1] = g;
    out[p + 2] = b;
    out[p + 3] = 255;
}

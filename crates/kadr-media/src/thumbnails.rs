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
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Some(img) = image::ImageBuffer::<image::Rgba<u8>, &[u8]>::from_raw(
        thumb.width,
        thumb.height,
        thumb.rgba8.as_slice(),
    ) {
        let _ = img.save(path);
    }
}

/// Downsamples directly from `VideoFrame` into `THUMB_WIDTH x THUMB_HEIGHT` RGBA8 (~58 KiB)
/// without allocating a full-resolution RGBA intermediate buffer.
fn frame_to_thumb_rgba(vf: &VideoFrame) -> Thumbnail {
    let src_w = vf.width.max(1);
    let src_h = vf.height.max(1);
    let dst_w = THUMB_WIDTH;
    let dst_h = THUMB_HEIGHT;
    let mut out = vec![0u8; (dst_w * dst_h * 4) as usize];

    for dy in 0..dst_h {
        let sy = ((dy as u64 * src_h as u64) / dst_h as u64).min((src_h - 1) as u64) as u32;
        for dx in 0..dst_w {
            let sx = ((dx as u64 * src_w as u64) / dst_w as u64).min((src_w - 1) as u64) as u32;
            let dst_idx = (dy * dst_w + dx) as usize;
            match vf.format {
                PixelFormat::Rgba8 => {
                    let s = ((sy * src_w + sx) * 4) as usize;
                    let d = dst_idx * 4;
                    if s + 4 <= vf.planes[0].data.len() {
                        out[d..d + 4].copy_from_slice(&vf.planes[0].data[s..s + 4]);
                    }
                }
                PixelFormat::Yuv420p => {
                    let cw = src_w.div_ceil(2);
                    let y = vf.planes[0].data[(sy * src_w + sx) as usize] as f32;
                    let u = vf.planes[1].data[((sy / 2) * cw + (sx / 2)) as usize] as f32;
                    let v = vf.planes[2].data[((sy / 2) * cw + (sx / 2)) as usize] as f32;
                    write_yuv_px(&mut out, dst_idx, y, u, v);
                }
                PixelFormat::Nv12 => {
                    let cw = src_w.div_ceil(2);
                    let y = vf.planes[0].data[(sy * src_w + sx) as usize] as f32;
                    let uv_i = (((sy / 2) * cw + (sx / 2)) * 2) as usize;
                    let u = vf.planes[1].data[uv_i] as f32;
                    let v = vf.planes[1].data[uv_i + 1] as f32;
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

use crate::image_source::load_image_frame;
use crate::probe::MediaError;
use crate::pts_index::cache_file_for;
use crate::video_decoder::VideoDecoder;
use kadr_core::{MediaAsset, PixelFormat, Time, VideoFrame};
use std::path::Path;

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
        let vf = load_image_frame(&asset.path)?;
        resize_rgba_frame(&vf.planes[0].data, vf.width, vf.height)
    } else if let Some(v) = &asset.video {
        let mut dec = VideoDecoder::open(&asset.path, v.stream_index.0)?;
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
    if let Some(img) = image::RgbaImage::from_raw(thumb.width, thumb.height, thumb.rgba8.clone()) {
        let _ = img.save(path);
    }
}

fn resize_rgba_frame(rgba: &[u8], w: u32, h: u32) -> Thumbnail {
    let Some(img) = image::RgbaImage::from_raw(w, h, rgba.to_vec()) else {
        return Thumbnail {
            width: 1,
            height: 1,
            rgba8: vec![0, 0, 0, 255],
        };
    };
    let resized = image::imageops::resize(
        &img,
        THUMB_WIDTH,
        THUMB_HEIGHT,
        image::imageops::FilterType::Triangle,
    );
    let (rw, rh) = resized.dimensions();
    Thumbnail {
        width: rw,
        height: rh,
        rgba8: resized.into_raw(),
    }
}

fn frame_to_thumb_rgba(vf: &VideoFrame) -> Thumbnail {
    let w = vf.width.max(1);
    let h = vf.height.max(1);
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    match vf.format {
        PixelFormat::Rgba8 => return resize_rgba_frame(&vf.planes[0].data, w, h),
        PixelFormat::Yuv420p => {
            let cw = w.div_ceil(2);
            let y_p = &vf.planes[0].data;
            let u_p = &vf.planes[1].data;
            let v_p = &vf.planes[2].data;
            for py in 0..h {
                for px in 0..w {
                    let y = y_p[(py * w + px) as usize] as f32;
                    let u = u_p[((py / 2) * cw + (px / 2)) as usize] as f32;
                    let v = v_p[((py / 2) * cw + (px / 2)) as usize] as f32;
                    write_yuv_px(&mut rgba, (py * w + px) as usize, y, u, v);
                }
            }
        }
        PixelFormat::Nv12 => {
            let cw = w.div_ceil(2);
            let y_p = &vf.planes[0].data;
            let uv_p = &vf.planes[1].data;
            for py in 0..h {
                for px in 0..w {
                    let y = y_p[(py * w + px) as usize] as f32;
                    let uv_i = (((py / 2) * cw + (px / 2)) * 2) as usize;
                    let u = uv_p[uv_i] as f32;
                    let v = uv_p[uv_i + 1] as f32;
                    write_yuv_px(&mut rgba, (py * w + px) as usize, y, u, v);
                }
            }
        }
    }
    resize_rgba_frame(&rgba, w, h)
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

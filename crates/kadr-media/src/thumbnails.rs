use crate::probe::MediaError;
use crate::pts_index::{cache_file_for, discard_other_streams};
use ffmpeg_next::{Packet, codec, format, frame, software};
use kadr_core::MediaAsset;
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
    if let Some(cache_path) = cache_file_for(&asset.path, "thumb_v2.png")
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
        let sample_us = (asset.duration.to_micros() / 4).max(0);
        decode_single_video_thumb(&asset.path, v.stream_index.0, sample_us)?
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

    if let Some(cache_path) = cache_file_for(&asset.path, "thumb_v2.png") {
        save_png(&cache_path, &thumb);
    }
    Ok(thumb)
}

/// Lightweight 1-thread video thumbnailer: seeks once to `origin_us + sample_us` without scanning
/// the whole file for a `PtsIndex`, decodes the very first available frame, and downsamples
/// directly to `<= 160x90` RGBA8.
fn decode_single_video_thumb(
    path: &Path,
    stream_index: usize,
    sample_us: i64,
) -> Result<Thumbnail, MediaError> {
    crate::init();
    let mut ictx = format::input(path)?;
    let origin_us = crate::ts::resolve_container_origin(path, &ictx, stream_index).to_micros();
    let stream = ictx
        .stream(stream_index)
        .ok_or(MediaError::InvalidStream(stream_index))?;
    let mut ctx = codec::context::Context::from_parameters(stream.parameters())?;
    ctx.set_threading(codec::threading::Config {
        kind: codec::threading::Type::Frame,
        count: 1,
    });
    let mut decoder = ctx.decoder().video()?;
    discard_other_streams(&mut ictx, stream_index);

    let mut ff_frame = frame::Video::empty();
    let mut pkt = Packet::empty();

    let mut try_decode_first = |ictx: &mut format::context::Input,
                                decoder: &mut codec::decoder::Video,
                                seek_us: Option<i64>|
     -> bool {
        if let Some(us) = seek_us {
            crate::seek_with_fallback(ictx, us);
            decoder.flush();
        }
        while crate::read_packet(ictx, &mut pkt).is_ok() {
            if pkt.stream() != stream_index {
                continue;
            }
            match decoder.send_packet(&pkt) {
                Ok(()) => {}
                Err(ffmpeg_next::Error::Other { errno }) if errno == ffmpeg_next::error::EAGAIN => {
                    if decoder.receive_frame(&mut ff_frame).is_ok() {
                        return true;
                    }
                    if decoder.send_packet(&pkt).is_err() {
                        continue;
                    }
                }
                Err(_) => continue,
            }
            if decoder.receive_frame(&mut ff_frame).is_ok() {
                return true;
            }
        }
        let _ = decoder.send_eof();
        decoder.receive_frame(&mut ff_frame).is_ok()
    };

    let target_us = origin_us.saturating_add(sample_us);
    let got_frame = if sample_us > 0 {
        try_decode_first(&mut ictx, &mut decoder, Some(target_us))
            || try_decode_first(&mut ictx, &mut decoder, Some(origin_us))
    } else {
        try_decode_first(&mut ictx, &mut decoder, None)
    };
    if !got_frame {
        return Err(MediaError::FrameNotFound);
    }

    let src_w = ff_frame.width().max(1);
    let src_h = ff_frame.height().max(1);
    let (dst_w, dst_h) = fit_thumb_dims(src_w, src_h);

    let mut scaler = software::scaling::Context::get(
        ff_frame.format(),
        src_w,
        src_h,
        format::Pixel::RGBA,
        dst_w,
        dst_h,
        software::scaling::Flags::FAST_BILINEAR,
    )?;
    let mut rgba_frame = frame::Video::empty();
    scaler.run(&ff_frame, &mut rgba_frame)?;

    let stride = rgba_frame.stride(0);
    let data = rgba_frame.data(0);
    let row_bytes = (dst_w * 4) as usize;
    let mut out = Vec::with_capacity(row_bytes * dst_h as usize);
    for r in 0..dst_h as usize {
        let start = r * stride;
        let end = (start + row_bytes).min(data.len());
        if start < data.len() {
            out.extend_from_slice(&data[start..end]);
            if end - start < row_bytes {
                out.resize(out.len() + (row_bytes - (end - start)), 0);
            }
        } else {
            out.resize(out.len() + row_bytes, 0);
        }
    }
    Ok(Thumbnail {
        width: dst_w,
        height: dst_h,
        rgba8: out,
    })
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

/// Number of evenly spaced preview frames packed horizontally in a Media Pool hover-scrub strip.
pub const SCRUB_STRIP_FRAMES: u32 = 8;

/// Horizontal sprite sheet of `frame_count` thumbnails (`frame_width * frame_count` x `frame_height`)
/// cached on disk by `media_cache_key` for zero-latency Media Pool hover scrubbing.
#[derive(Clone, Debug)]
pub struct ScrubStrip {
    pub frame_width: u32,
    pub frame_height: u32,
    pub frame_count: u32,
    pub rgba8: Vec<u8>,
}

impl ScrubStrip {
    pub fn total_width(&self) -> u32 {
        self.frame_width * self.frame_count
    }
}

pub fn load_or_generate_scrub_strip(asset: &MediaAsset) -> Result<ScrubStrip, MediaError> {
    let never = std::sync::atomic::AtomicBool::new(false);
    load_or_generate_scrub_strip_cancellable(asset, &never)
}

pub fn load_or_generate_scrub_strip_cancellable(
    asset: &MediaAsset,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<ScrubStrip, MediaError> {
    if cancel.load(std::sync::atomic::Ordering::Acquire) {
        return Err(MediaError::Cancelled);
    }
    let Some(v) = &asset.video else {
        return Err(MediaError::NoVideoStream);
    };
    if asset.is_image || asset.duration.0 <= 0 {
        return Err(MediaError::NoVideoStream);
    }

    if let Some(cache_path) = cache_file_for(&asset.path, "scrub_strip_v2.png")
        && cache_path.exists()
        && let Ok(img) = image::open(&cache_path)
    {
        let rgba = img.to_rgba8();
        let (tw, th) = rgba.dimensions();
        if tw >= SCRUB_STRIP_FRAMES && tw.is_multiple_of(SCRUB_STRIP_FRAMES) && th > 0 {
            return Ok(ScrubStrip {
                frame_width: tw / SCRUB_STRIP_FRAMES,
                frame_height: th,
                frame_count: SCRUB_STRIP_FRAMES,
                rgba8: rgba.into_raw(),
            });
        }
    }

    let strip = decode_video_scrub_strip(
        &asset.path,
        v.stream_index.0,
        asset.duration.to_micros().max(1),
        cancel,
    )?;
    if let Some(cache_path) = cache_file_for(&asset.path, "scrub_strip_v2.png") {
        let thumb_view = Thumbnail {
            width: strip.total_width(),
            height: strip.frame_height,
            rgba8: strip.rgba8.clone(),
        };
        save_png(&cache_path, &thumb_view);
    }
    Ok(strip)
}

fn decode_video_scrub_strip(
    path: &Path,
    stream_index: usize,
    duration_us: i64,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<ScrubStrip, MediaError> {
    crate::init();
    let mut ictx = format::input(path)?;
    let origin_us = crate::ts::resolve_container_origin(path, &ictx, stream_index).to_micros();
    let stream = ictx
        .stream(stream_index)
        .ok_or(MediaError::InvalidStream(stream_index))?;
    let mut ctx = codec::context::Context::from_parameters(stream.parameters())?;
    ctx.set_threading(codec::threading::Config {
        kind: codec::threading::Type::Frame,
        count: 1,
    });
    let mut decoder = ctx.decoder().video()?;
    discard_other_streams(&mut ictx, stream_index);

    let (dst_w, dst_h) = fit_thumb_dims(decoder.width().max(1), decoder.height().max(1));
    let total_w = dst_w * SCRUB_STRIP_FRAMES;
    let mut strip_rgba = vec![0u8; (total_w * dst_h * 4) as usize];
    let mut scaler: Option<(format::Pixel, u32, u32, software::scaling::Context)> = None;
    let mut ff_frame = frame::Video::empty();
    let mut rgba_frame = frame::Video::empty();
    let mut pkt = Packet::empty();
    let mut got_any = false;
    let mut last_valid_tile: Option<u32> = None;

    for idx in 0..SCRUB_STRIP_FRAMES {
        if cancel.load(std::sync::atomic::Ordering::Acquire) {
            return Err(MediaError::Cancelled);
        }
        let frac = (idx as f64 + 0.5) / SCRUB_STRIP_FRAMES as f64;
        let rel_us = ((duration_us as f64) * frac).round().max(0.0) as i64;
        let sample_us = origin_us.saturating_add(rel_us);
        crate::seek_with_fallback(&mut ictx, sample_us);
        decoder.flush();

        let mut decoded = false;
        while crate::read_packet(&mut ictx, &mut pkt).is_ok() {
            if cancel.load(std::sync::atomic::Ordering::Acquire) {
                return Err(MediaError::Cancelled);
            }
            if pkt.stream() != stream_index {
                continue;
            }
            match decoder.send_packet(&pkt) {
                Ok(()) => {}
                Err(ffmpeg_next::Error::Other { errno }) if errno == ffmpeg_next::error::EAGAIN => {
                    if decoder.receive_frame(&mut ff_frame).is_ok() {
                        decoded = true;
                        break;
                    }
                    if decoder.send_packet(&pkt).is_err() {
                        continue;
                    }
                }
                Err(_) => continue,
            }
            if decoder.receive_frame(&mut ff_frame).is_ok() {
                decoded = true;
                break;
            }
        }
        if !decoded {
            let _ = decoder.send_eof();
            if decoder.receive_frame(&mut ff_frame).is_ok() {
                decoded = true;
            }
        }
        if !decoded {
            crate::seek_with_fallback(&mut ictx, origin_us);
            decoder.flush();
            while crate::read_packet(&mut ictx, &mut pkt).is_ok() {
                if cancel.load(std::sync::atomic::Ordering::Acquire) {
                    return Err(MediaError::Cancelled);
                }
                if pkt.stream() != stream_index {
                    continue;
                }
                match decoder.send_packet(&pkt) {
                    Ok(()) => {}
                    Err(ffmpeg_next::Error::Other { errno })
                        if errno == ffmpeg_next::error::EAGAIN =>
                    {
                        if decoder.receive_frame(&mut ff_frame).is_ok() {
                            decoded = true;
                            break;
                        }
                        if decoder.send_packet(&pkt).is_err() {
                            continue;
                        }
                    }
                    Err(_) => continue,
                }
                if decoder.receive_frame(&mut ff_frame).is_ok() {
                    decoded = true;
                    break;
                }
            }
            if !decoded {
                let _ = decoder.send_eof();
                if decoder.receive_frame(&mut ff_frame).is_ok() {
                    decoded = true;
                }
            }
        }
        if !decoded {
            if let Some(prev_idx) = last_valid_tile {
                let row_bytes = (dst_w * 4) as usize;
                let dst_stride = (total_w * 4) as usize;
                let src_x = (prev_idx * dst_w * 4) as usize;
                let dst_x = (idx * dst_w * 4) as usize;
                for r in 0..dst_h as usize {
                    let s0 = r * dst_stride + src_x;
                    let d0 = r * dst_stride + dst_x;
                    if s0 + row_bytes <= strip_rgba.len() && d0 + row_bytes <= strip_rgba.len() {
                        strip_rgba.copy_within(s0..s0 + row_bytes, d0);
                    }
                }
            }
            continue;
        }
        got_any = true;
        let fw = ff_frame.width().max(1);
        let fh = ff_frame.height().max(1);
        let ffmt = ff_frame.format();
        let rebuild = match &scaler {
            Some((pf, sw, sh, _)) => *pf != ffmt || *sw != fw || *sh != fh,
            None => true,
        };
        if rebuild {
            let s = software::scaling::Context::get(
                ffmt,
                fw,
                fh,
                format::Pixel::RGBA,
                dst_w,
                dst_h,
                software::scaling::Flags::FAST_BILINEAR,
            )?;
            scaler = Some((ffmt, fw, fh, s));
        }
        let (_, _, _, s) = scaler.as_mut().ok_or(MediaError::FrameNotFound)?;
        s.run(&ff_frame, &mut rgba_frame)?;

        let src_stride = rgba_frame.stride(0);
        let src_data = rgba_frame.data(0);
        let row_bytes = (dst_w * 4) as usize;
        let dst_stride = (total_w * 4) as usize;
        let x_off = (idx * dst_w * 4) as usize;
        for r in 0..dst_h as usize {
            let s0 = r * src_stride;
            let s1 = (s0 + row_bytes).min(src_data.len());
            let d0 = r * dst_stride + x_off;
            if s0 < src_data.len() && d0 + (s1 - s0) <= strip_rgba.len() {
                strip_rgba[d0..d0 + (s1 - s0)].copy_from_slice(&src_data[s0..s1]);
            }
        }
        last_valid_tile = Some(idx);
    }

    if !got_any {
        return Err(MediaError::FrameNotFound);
    }
    Ok(ScrubStrip {
        frame_width: dst_w,
        frame_height: dst_h,
        frame_count: SCRUB_STRIP_FRAMES,
        rgba8: strip_rgba,
    })
}

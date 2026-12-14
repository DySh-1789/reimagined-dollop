use crate::encoder::available_h264_encoders;
use crate::probe::MediaError;
use crate::pts_index::{cache_file_for, discard_other_streams};
use crate::ts::ff_ts_to_time;
use ffmpeg_next::{Dictionary, Packet, codec, color, encoder, format, frame, software};
use kadr_core::MediaAsset;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Target proxy video resolution preset (bounds long/short edge while preserving aspect ratio).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum ProxyResolution {
    #[default]
    P720,
    P1080,
}

impl ProxyResolution {
    pub const fn max_height(self) -> u32 {
        match self {
            Self::P720 => 720,
            Self::P1080 => 1080,
        }
    }

    pub const fn cache_filename(self) -> &'static str {
        match self {
            Self::P720 => "proxy_720p.mp4",
            Self::P1080 => "proxy_1080p.mp4",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::P720 => "720p",
            Self::P1080 => "1080p",
        }
    }
}

/// Lifecycle state of a media asset's editing proxy.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ProxyStatus {
    #[default]
    None,
    Generating {
        progress: f32,
        resolution: ProxyResolution,
    },
    Ready {
        path: PathBuf,
        resolution: ProxyResolution,
    },
    Failed(String),
}

/// Computes even aspect-preserving proxy dimensions targeting `res` (never upscaling).
pub fn compute_proxy_dims(src_w: u32, src_h: u32, res: ProxyResolution) -> (u32, u32) {
    let sw = src_w.max(2);
    let sh = src_h.max(2);
    let max_short = res.max_height();
    let max_long = (max_short * 16) / 9;

    let (long_side, short_side) = if sw >= sh { (sw, sh) } else { (sh, sw) };
    let scale = (max_long as f64 / long_side as f64)
        .min(max_short as f64 / short_side as f64)
        .min(1.0);

    let dst_w = (((sw as f64 * scale).round() as u32) & !1).max(2);
    let dst_h = (((sh as f64 * scale).round() as u32) & !1).max(2);
    (dst_w, dst_h)
}

/// Returns the deterministic disk cache path for an asset's proxy file keyed by `media_cache_key`.
pub fn proxy_cache_path(source_path: &Path, res: ProxyResolution) -> Option<PathBuf> {
    cache_file_for(source_path, res.cache_filename())
}

/// Checks if a valid cached proxy already exists on disk for `source_path`.
/// Prefers `720p` then `1080p` (or checks the specific resolution via [`find_proxy_for_resolution`]).
pub fn find_existing_proxy(source_path: &Path) -> Option<(ProxyResolution, PathBuf)> {
    for res in [ProxyResolution::P720, ProxyResolution::P1080] {
        if let Some(p) = find_proxy_for_resolution(source_path, res) {
            return Some((res, p));
        }
    }
    None
}

pub fn find_proxy_for_resolution(source_path: &Path, res: ProxyResolution) -> Option<PathBuf> {
    let path = proxy_cache_path(source_path, res)?;
    let meta = std::fs::metadata(&path).ok()?;
    if meta.is_file() && meta.len() > 256 {
        Some(path)
    } else {
        None
    }
}

/// Removes cached proxy files (720p and 1080p) for `source_path` from the disk cache.
pub fn delete_proxies_for(source_path: &Path) {
    for res in [ProxyResolution::P720, ProxyResolution::P1080] {
        if let Some(p) = proxy_cache_path(source_path, res) {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Generates a lightweight, fast-scrubbing short-GOP editing proxy MP4 (video-only; audio is
/// always decoded from the original asset and final export always uses the original file).
///
/// Writes to a temporary sibling file and atomically renames on completion so cancellation or
/// crashes never leave a corrupted proxy in the disk cache.
pub fn generate_proxy<F>(
    asset: &MediaAsset,
    res: ProxyResolution,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<PathBuf, MediaError>
where
    F: FnMut(f32),
{
    if cancel.load(Ordering::Acquire) {
        return Err(MediaError::Cancelled);
    }
    let Some(vinfo) = &asset.video else {
        return Err(MediaError::NoVideoStream);
    };
    if asset.is_image {
        return Err(MediaError::NoVideoStream);
    }

    let dest = proxy_cache_path(&asset.path, res).ok_or_else(|| {
        MediaError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "cannot resolve proxy cache path for missing source file",
        ))
    })?;
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }

    let mut tmp_os = dest.as_os_str().to_os_string();
    tmp_os.push(format!(".{}.tmp.mp4", std::process::id()));
    let tmp_path = PathBuf::from(tmp_os);
    let _ = std::fs::remove_file(&tmp_path);

    let result = transcode_proxy_video(
        &asset.path,
        vinfo.stream_index.0,
        vinfo.width,
        vinfo.height,
        vinfo.fps,
        asset.duration.as_secs_f64().max(0.01),
        &tmp_path,
        res,
        cancel,
        &mut on_progress,
    );

    match result {
        Ok(()) => {
            if cancel.load(Ordering::Acquire) {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(MediaError::Cancelled);
            }
            if let Err(e) = std::fs::rename(&tmp_path, &dest) {
                // On Windows rename over existing file can fail; remove dest and retry once.
                let _ = std::fs::remove_file(&dest);
                if let Err(e2) = std::fs::rename(&tmp_path, &dest) {
                    let _ = std::fs::remove_file(&tmp_path);
                    return Err(MediaError::Io(e2.kind().into()));
                }
                let _ = e;
            }
            on_progress(1.0);
            Ok(dest)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp_path);
            Err(e)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn transcode_proxy_video<F>(
    src_path: &Path,
    stream_index: usize,
    src_w: u32,
    src_h: u32,
    fps: kadr_core::Rational,
    total_secs: f64,
    out_path: &Path,
    res: ProxyResolution,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<(), MediaError>
where
    F: FnMut(f32),
{
    crate::init();
    let mut ictx = format::input(src_path)?;
    let stream = ictx
        .stream(stream_index)
        .ok_or(MediaError::InvalidStream(stream_index))?;
    let in_tb = stream.time_base();
    let mut dec_ctx = codec::context::Context::from_parameters(stream.parameters())?;
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(1, 4))
        .unwrap_or(2);
    dec_ctx.set_threading(codec::threading::Config {
        kind: codec::threading::Type::Frame,
        count: threads,
    });
    let mut decoder = dec_ctx.decoder().video()?;
    discard_other_streams(&mut ictx, stream_index);

    let (dst_w, dst_h) =
        compute_proxy_dims(decoder.width().max(src_w), decoder.height().max(src_h), res);

    let mut octx = format::output(out_path)?;
    let global_header = octx.format().flags().contains(format::Flags::GLOBAL_HEADER);

    // Use a fast software/hardware H.264 encoder with short GOP (keyframe every 12 frames,
    // zero B-frames) for instantaneous random scrubbing in the timeline.
    let pref = vec![
        "libx264".into(),
        "h264_nvenc".into(),
        "h264_qsv".into(),
        "h264_mf".into(),
        "h264_videotoolbox".into(),
        "libopenh264".into(),
    ];
    let candidates = available_h264_encoders(&pref);
    let mut opened = None;
    let mut last_err = None;
    let enc_tb = in_tb;
    let fps_rat = ffmpeg_next::Rational(fps.num.max(1) as i32, fps.den.max(1) as i32);

    for name in candidates {
        let Some(c) = encoder::find_by_name(&name) else {
            continue;
        };
        let pix_fmt = if matches!(
            name.as_str(),
            "h264_nvenc" | "h264_qsv" | "h264_mf" | "h264_videotoolbox"
        ) {
            format::Pixel::NV12
        } else {
            format::Pixel::YUV420P
        };
        let ctx = codec::context::Context::new_with_codec(c);
        let Ok(mut enc) = ctx.encoder().video() else {
            continue;
        };
        enc.set_width(dst_w);
        enc.set_height(dst_h);
        enc.set_format(pix_fmt);
        enc.set_frame_rate(Some(fps_rat));
        enc.set_time_base(enc_tb);
        // Short GOP (12 frames, no B-frames) = fast backward & forward scrubbing.
        enc.set_gop(12);
        enc.set_max_b_frames(0);
        enc.set_colorspace(color::Space::BT709);
        enc.set_color_range(color::Range::MPEG);
        if name != "libx264" {
            let bitrate = match res {
                ProxyResolution::P720 => 4_000_000,
                ProxyResolution::P1080 => 7_000_000,
            };
            enc.set_bit_rate(bitrate);
        }
        if global_header {
            enc.set_flags(codec::Flags::GLOBAL_HEADER);
        }
        let mut opts = Dictionary::new();
        if name == "libx264" {
            opts.set("preset", "ultrafast");
            opts.set("tune", "fastdecode");
            opts.set("crf", "23");
        }
        match enc.open_with(opts) {
            Ok(v_enc) => {
                opened = Some((c, v_enc, pix_fmt));
                break;
            }
            Err(e) => last_err = Some(e),
        }
    }

    let (v_codec, mut v_encoder, dst_pix_fmt) = opened.ok_or_else(|| {
        last_err
            .map(MediaError::Ffmpeg)
            .unwrap_or(MediaError::NoEncoder)
    })?;

    let mut ost = octx.add_stream(v_codec)?;
    let out_stream_idx = ost.index();
    ost.set_parameters(&v_encoder);
    ost.set_time_base(enc_tb);

    let mut mov_opts = Dictionary::new();
    mov_opts.set("movflags", "+faststart");
    let _ = octx.write_header_with(mov_opts)?;
    let out_tb = octx.stream(out_stream_idx).unwrap().time_base();

    let mut scaler: Option<(format::Pixel, u32, u32, software::scaling::Context)> = None;
    let mut ff_frame = frame::Video::empty();
    let mut scaled_frame = frame::Video::empty();
    let mut pkt = Packet::empty();
    let mut out_pkt = Packet::empty();
    let mut last_pts: Option<i64> = None;
    let mut frames_done: u64 = 0;

    let drain_enc = |enc: &mut encoder::Video,
                     octx: &mut format::context::Output,
                     out_pkt: &mut Packet|
     -> Result<(), MediaError> {
        loop {
            match enc.receive_packet(out_pkt) {
                Ok(()) => {
                    out_pkt.set_stream(out_stream_idx);
                    out_pkt.rescale_ts(enc_tb, out_tb);
                    out_pkt.write_interleaved(octx)?;
                }
                Err(ffmpeg_next::Error::Other { errno }) if errno == ffmpeg_next::error::EAGAIN => {
                    break;
                }
                Err(ffmpeg_next::Error::Eof) => break,
                Err(e) => return Err(MediaError::Ffmpeg(e)),
            }
        }
        Ok(())
    };

    let mut process_decoded =
        |ff_frame: &frame::Video,
         scaler: &mut Option<(format::Pixel, u32, u32, software::scaling::Context)>,
         scaled_frame: &mut frame::Video,
         v_encoder: &mut encoder::Video,
         octx: &mut format::context::Output,
         out_pkt: &mut Packet|
         -> Result<(), MediaError> {
            let fw = ff_frame.width();
            let fh = ff_frame.height();
            let ffmt = ff_frame.format();

            let raw_pts = ff_frame.timestamp().or_else(|| ff_frame.pts()).unwrap_or(0);
            let mono_pts = match last_pts {
                Some(prev) if raw_pts <= prev => prev + 1,
                _ => raw_pts,
            };
            last_pts = Some(mono_pts);

            let needs_scale = fw != dst_w || fh != dst_h || ffmt != dst_pix_fmt;
            if needs_scale {
                let rebuild = match scaler {
                    Some((pf, sw, sh, _)) => *pf != ffmt || *sw != fw || *sh != fh,
                    None => true,
                };
                if rebuild {
                    let s = software::scaling::Context::get(
                        ffmt,
                        fw,
                        fh,
                        dst_pix_fmt,
                        dst_w,
                        dst_h,
                        software::scaling::Flags::FAST_BILINEAR,
                    )?;
                    *scaler = Some((ffmt, fw, fh, s));
                }
                let (_, _, _, s) = scaler.as_mut().unwrap();
                s.run(ff_frame, scaled_frame)?;
                scaled_frame.set_pts(Some(mono_pts));
                v_encoder.send_frame(scaled_frame)?;
            } else {
                let mut copy = ff_frame.clone();
                copy.set_pts(Some(mono_pts));
                v_encoder.send_frame(&copy)?;
            }
            drain_enc(v_encoder, octx, out_pkt)?;

            frames_done += 1;
            if frames_done.is_multiple_of(8) {
                let secs = ff_ts_to_time(mono_pts, in_tb).as_secs_f64();
                on_progress((secs / total_secs).clamp(0.0, 0.99) as f32);
            }
            Ok(())
        };

    while crate::read_packet(&mut ictx, &mut pkt).is_ok() {
        if cancel.load(Ordering::Acquire) {
            return Err(MediaError::Cancelled);
        }
        if pkt.stream() != stream_index {
            continue;
        }
        if decoder.send_packet(&pkt).is_err() {
            continue;
        }
        while decoder.receive_frame(&mut ff_frame).is_ok() {
            if cancel.load(Ordering::Acquire) {
                return Err(MediaError::Cancelled);
            }
            process_decoded(
                &ff_frame,
                &mut scaler,
                &mut scaled_frame,
                &mut v_encoder,
                &mut octx,
                &mut out_pkt,
            )?;
        }
    }

    let _ = decoder.send_eof();
    while decoder.receive_frame(&mut ff_frame).is_ok() {
        if cancel.load(Ordering::Acquire) {
            return Err(MediaError::Cancelled);
        }
        process_decoded(
            &ff_frame,
            &mut scaler,
            &mut scaled_frame,
            &mut v_encoder,
            &mut octx,
            &mut out_pkt,
        )?;
    }

    v_encoder.send_eof()?;
    drain_enc(&mut v_encoder, &mut octx, &mut out_pkt)?;
    octx.write_trailer()?;
    Ok(())
}

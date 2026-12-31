use crate::encoder::available_h264_encoders;
use crate::probe::MediaError;
use crate::pts_index::{cache_file_for, discard_other_streams};
use crate::ts::ff_ts_to_time;
use ffmpeg_next::{Dictionary, Packet, codec, color, encoder, ffi, format, frame, software};
use kadr_core::MediaAsset;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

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
            Self::P720 => "proxy_v2_720p.mp4",
            Self::P1080 => "proxy_v2_1080p.mp4",
        }
    }

    const fn legacy_cache_filename(self) -> &'static str {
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

/// Removes cached proxy files (720p and 1080p, both v2 and legacy v1) for `source_path` from disk.
pub fn delete_proxies_for(source_path: &Path) {
    for res in [ProxyResolution::P720, ProxyResolution::P1080] {
        if let Some(p) = proxy_cache_path(source_path, res) {
            let _ = std::fs::remove_file(p);
        }
        if let Some(legacy) = cache_file_for(source_path, res.legacy_cache_filename()) {
            let _ = std::fs::remove_file(legacy);
        }
    }
}

/// Sweeps stale orphaned `*.tmp.mp4` and `*.bak` files left behind by crashed proxy jobs (older than 1 hour).
fn sweep_stale_tmp_files(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let stale_age = Duration::from_secs(3600);
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !(name_str.ends_with(".tmp.mp4") || name_str.ends_with(".bak")) {
            continue;
        }
        if let Ok(meta) = entry.metadata()
            && let Ok(modified) = meta.modified()
            && let Ok(age) = modified.elapsed()
            && age >= stale_age
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn rename_with_retry(from: &Path, to: &Path) -> Result<(), std::io::Error> {
    let mut attempt: u64 = 0;
    loop {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && attempt < 4 => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(15 * attempt));
            }
            Err(e) => return Err(e),
        }
    }
}

/// Replaces `dest` with `tmp_path` without permanently deleting a valid `dest` if rename fails
/// on Windows (preserves the original `std::io::Error`).
fn replace_file_safely(tmp_path: &Path, dest: &Path) -> Result<(), std::io::Error> {
    match rename_with_retry(tmp_path, dest) {
        Ok(()) => Ok(()),
        Err(first_err) => {
            if !dest.exists() {
                return Err(first_err);
            }
            let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let mut bak_os = dest.as_os_str().to_os_string();
            bak_os.push(format!(".{}.{}.bak", std::process::id(), seq));
            let bak_path = PathBuf::from(bak_os);

            rename_with_retry(dest, &bak_path)?;
            match rename_with_retry(tmp_path, dest) {
                Ok(()) => {
                    let _ = std::fs::remove_file(&bak_path);
                    Ok(())
                }
                Err(rename_err) => {
                    // Restore the previous valid proxy file if moving the new one failed.
                    let _ = rename_with_retry(&bak_path, dest);
                    Err(rename_err)
                }
            }
        }
    }
}

/// Generates a lightweight, fast-scrubbing short-GOP editing proxy MP4 (video-only; audio is
/// always decoded from the original asset and final export always uses the original file).
///
/// Writes to a uniquely named sibling temporary file and atomically replaces on completion so
/// cancellation or crashes never leave a corrupted proxy in the disk cache.
pub fn generate_proxy<F>(
    asset: &MediaAsset,
    res: ProxyResolution,
    cancel: &AtomicBool,
    on_progress: F,
) -> Result<PathBuf, MediaError>
where
    F: FnMut(f32),
{
    generate_proxy_with_hw(asset, res, true, cancel, on_progress)
}

/// Generates an editing proxy MP4, prioritizing hardware H.264 encoders (`h264_nvenc`,
/// `h264_qsv`, `h264_mf`, `h264_videotoolbox`) ahead of `libx264` when `hw_encode` is enabled.
/// When `hw_encode` is `false`, strictly uses software encoders (`libx264`, `libopenh264`).
pub fn generate_proxy_with_hw<F>(
    asset: &MediaAsset,
    res: ProxyResolution,
    hw_encode: bool,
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
        sweep_stale_tmp_files(parent);
    }

    let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut tmp_os = dest.as_os_str().to_os_string();
    tmp_os.push(format!(".{}.{}.tmp.mp4", std::process::id(), seq));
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
        hw_encode,
        cancel,
        &mut on_progress,
    );

    match result {
        Ok(()) => {
            if cancel.load(Ordering::Acquire) {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(MediaError::Cancelled);
            }
            if let Err(e) = replace_file_safely(&tmp_path, &dest) {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(MediaError::Io(e));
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

fn configure_scaler_colorspace(
    scaler: &mut software::scaling::Context,
    src_cs: color::Space,
    src_range: color::Range,
    src_pix_fmt: format::Pixel,
) {
    let cs_id = match src_cs {
        color::Space::BT470BG | color::Space::SMPTE170M | color::Space::FCC => ffi::SWS_CS_ITU601,
        _ => ffi::SWS_CS_ITU709,
    };
    let src_full: std::ffi::c_int = i32::from(
        src_range == color::Range::JPEG
            || matches!(
                src_pix_fmt,
                format::Pixel::YUVJ420P | format::Pixel::YUVJ422P | format::Pixel::YUVJ444P
            ),
    );
    let dst_full: std::ffi::c_int = 0; // MPEG limited range matching encoder settings
    unsafe {
        let inv_table = ffi::sws_getCoefficients(cs_id);
        let table = ffi::sws_getCoefficients(ffi::SWS_CS_ITU709);
        if !inv_table.is_null() && !table.is_null() {
            ffi::sws_setColorspaceDetails(
                scaler.as_mut_ptr(),
                inv_table,
                src_full,
                table,
                dst_full,
                0,
                1 << 16,
                1 << 16,
            );
        }
    }
}

/// Copies `AV_PKT_DATA_DISPLAYMATRIX` (rotation/flip metadata) from input stream parameters to
/// output stream parameters so rotated smartphone/camera clips preserve orientation in proxies.
fn copy_display_matrix_side_data(
    in_params: &codec::Parameters,
    out_stream: &mut format::stream::StreamMut<'_>,
) {
    unsafe {
        let in_par = in_params.as_ptr();
        let out_par = (*out_stream.as_mut_ptr()).codecpar;
        if in_par.is_null() || out_par.is_null() {
            return;
        }
        let sd = ffi::av_packet_side_data_get(
            (*in_par).coded_side_data,
            (*in_par).nb_coded_side_data,
            ffi::AVPacketSideDataType::AV_PKT_DATA_DISPLAYMATRIX,
        );
        if !sd.is_null() && !(*sd).data.is_null() && (*sd).size > 0 {
            let new_sd = ffi::av_packet_side_data_new(
                &mut (*out_par).coded_side_data,
                &mut (*out_par).nb_coded_side_data,
                ffi::AVPacketSideDataType::AV_PKT_DATA_DISPLAYMATRIX,
                (*sd).size,
                0,
            );
            if !new_sd.is_null() && !(*new_sd).data.is_null() {
                std::ptr::copy_nonoverlapping((*sd).data, (*new_sd).data, (*sd).size);
            }
        }
    }
}

fn open_proxy_cpu_decoder(params: codec::Parameters) -> Result<codec::decoder::Video, MediaError> {
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(1, 4))
        .unwrap_or(2);
    let mut dec_ctx = codec::context::Context::from_parameters(params)?;
    dec_ctx.set_threading(codec::threading::Config {
        kind: codec::threading::Type::Frame,
        count: threads,
    });
    Ok(dec_ctx.decoder().video()?)
}

struct TempFileGuard {
    path: PathBuf,
    active: bool,
}

impl TempFileGuard {
    fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            active: true,
        }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

enum TranscodeOutcome {
    Done,
    RetryCpu,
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
    hw_encode: bool,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<(), MediaError>
where
    F: FnMut(f32),
{
    let mut tmp_guard = TempFileGuard::new(out_path);
    match transcode_proxy_video_once(
        src_path,
        stream_index,
        src_w,
        src_h,
        fps,
        total_secs,
        out_path,
        res,
        hw_encode,
        cancel,
        on_progress,
    )? {
        TranscodeOutcome::Done => {
            tmp_guard.disarm();
            Ok(())
        }
        TranscodeOutcome::RetryCpu => {
            if cancel.load(Ordering::Acquire) {
                return Err(MediaError::Cancelled);
            }
            // All FFmpeg handles from the failed HW pass have been dropped above; remove the
            // partial output file before retrying cleanly in pure CPU mode.
            let _ = std::fs::remove_file(out_path);
            match transcode_proxy_video_once(
                src_path,
                stream_index,
                src_w,
                src_h,
                fps,
                total_secs,
                out_path,
                res,
                false,
                cancel,
                on_progress,
            )? {
                TranscodeOutcome::Done => {
                    tmp_guard.disarm();
                    Ok(())
                }
                TranscodeOutcome::RetryCpu => Err(MediaError::FrameNotFound),
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn transcode_proxy_video_once<F>(
    src_path: &Path,
    stream_index: usize,
    src_w: u32,
    src_h: u32,
    fps: kadr_core::Rational,
    total_secs: f64,
    out_path: &Path,
    res: ProxyResolution,
    hw_encode: bool,
    cancel: &AtomicBool,
    on_progress: &mut F,
) -> Result<TranscodeOutcome, MediaError>
where
    F: FnMut(f32),
{
    crate::init();
    let mut ictx = format::input(src_path)?;
    let container_origin = crate::ts::resolve_container_origin(src_path, &ictx, stream_index);
    let stream = ictx
        .stream(stream_index)
        .ok_or(MediaError::InvalidStream(stream_index))?;
    let in_tb = stream.time_base();
    let in_params = stream.parameters();
    let in_rotate_meta = stream.metadata().get("rotate").map(str::to_string);

    // Use shared HW decoding when HW acceleration is enabled, with transparent CPU fallback.
    let (mut decoder, hw_dec_state) = if hw_encode {
        let mut hw_ctx = codec::context::Context::from_parameters(in_params.clone())?;
        if let Some(hw) = crate::hw_decode::try_attach_hw_device(&mut hw_ctx, in_params.id()) {
            hw_ctx.set_threading(codec::threading::Config {
                kind: codec::threading::Type::Frame,
                count: 1,
            });
            match hw_ctx.decoder().video() {
                Ok(dec) => (dec, Some(hw)),
                Err(_) => (open_proxy_cpu_decoder(in_params.clone())?, None),
            }
        } else {
            (open_proxy_cpu_decoder(in_params.clone())?, None)
        }
    } else {
        (open_proxy_cpu_decoder(in_params.clone())?, None)
    };
    let in_sar = decoder.aspect_ratio();
    let default_src_cs = decoder.color_space();
    let default_src_range = decoder.color_range();
    discard_other_streams(&mut ictx, stream_index);

    let eff_src_w = decoder.width().max(src_w);
    let eff_src_h = decoder.height().max(src_h);
    if eff_src_w == 0 || eff_src_h == 0 {
        return Err(MediaError::NoVideoStream);
    }
    let (dst_w, dst_h) = compute_proxy_dims(eff_src_w, eff_src_h, res);

    let mut octx = format::output(out_path)?;
    let global_header = octx.format().flags().contains(format::Flags::GLOBAL_HEADER);

    // Use a fast hardware/software H.264 encoder with short GOP (keyframe every 12 frames,
    // zero B-frames) for instantaneous random scrubbing in the timeline.
    // Standard 90 kHz timebase avoids HW encoder failures on MKV/WebM (1/1e9 ns timebases).
    const ENC_TB_DEN: i32 = 90_000;
    let enc_tb = ffmpeg_next::Rational(1, ENC_TB_DEN);
    let mut fps_num = (fps.num.max(1)) as i128;
    let mut fps_den = (fps.den.max(1)) as i128;
    {
        let (mut a, mut b) = (fps_num, fps_den);
        while b != 0 {
            let t = a % b;
            a = b;
            b = t;
        }
        if a > 1 {
            fps_num /= a;
            fps_den /= a;
        }
    }
    let fps_rat = match (i32::try_from(fps_num), i32::try_from(fps_den)) {
        (Ok(n), Ok(d)) if n > 0 && d > 0 => ffmpeg_next::Rational(n, d),
        _ => {
            let rounded = ((fps_num as f64 / fps_den as f64) * 1000.0)
                .round()
                .clamp(1_000.0, 240_000.0) as i32;
            ffmpeg_next::Rational(rounded, 1000)
        }
    };
    let frame_step_enc: i64 = (((ENC_TB_DEN as i128).saturating_mul(fps_den)) / fps_num)
        .clamp(1, i64::MAX as i128) as i64;

    let pref: Vec<String> = if hw_encode {
        vec![
            "h264_nvenc".into(),
            "h264_qsv".into(),
            "h264_mf".into(),
            "h264_videotoolbox".into(),
            "libx264".into(),
            "libopenh264".into(),
        ]
    } else {
        // Respect hw_encode == false strictly: software encoders only.
        vec!["libx264".into(), "libopenh264".into()]
    };
    let candidates = available_h264_encoders(&pref);
    let mut opened = None;
    let mut last_err = None;

    'cand: for name in candidates {
        let Some(c) = encoder::find_by_name(&name) else {
            continue;
        };
        let is_hw = matches!(
            name.as_str(),
            "h264_nvenc" | "h264_qsv" | "h264_mf" | "h264_videotoolbox"
        );
        let fmt_attempts: &[format::Pixel] = if is_hw {
            &[format::Pixel::NV12, format::Pixel::YUV420P]
        } else {
            &[format::Pixel::YUV420P]
        };
        for &pix_fmt in fmt_attempts {
            let ctx = codec::context::Context::new_with_codec(c);
            let Ok(mut enc) = ctx.encoder().video() else {
                continue;
            };
            enc.set_width(dst_w);
            enc.set_height(dst_h);
            enc.set_format(pix_fmt);
            enc.set_frame_rate(Some(fps_rat));
            enc.set_time_base(enc_tb);
            if in_sar.numerator() > 0 && in_sar.denominator() > 0 {
                enc.set_aspect_ratio(in_sar);
            }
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
            match name.as_str() {
                "libx264" => {
                    opts.set("preset", "ultrafast");
                    opts.set("tune", "fastdecode");
                    opts.set("crf", "23");
                }
                "h264_nvenc" => {
                    opts.set("preset", "p1");
                    opts.set("tune", "ull");
                }
                "h264_qsv" => {
                    opts.set("preset", "veryfast");
                }
                _ => {}
            }
            match enc.open_with(opts) {
                Ok(v_enc) => {
                    opened = Some((c, v_enc, pix_fmt));
                    break 'cand;
                }
                Err(e) => last_err = Some(e),
            }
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
    copy_display_matrix_side_data(&in_params, &mut ost);
    if let Some(rot) = &in_rotate_meta {
        let mut meta = Dictionary::new();
        meta.set("rotate", rot);
        ost.set_metadata(meta);
    }

    // Mark proxy container as already PTS-normalized relative to the original container origin so
    // `PtsIndex` preserves any small sub-frame A/V lead without double-normalizing.
    let mut out_meta = Dictionary::new();
    out_meta.set("kadr_pts_normalized", "1");
    octx.set_metadata(out_meta);

    let mut mov_opts = Dictionary::new();
    mov_opts.set("movflags", "+faststart+use_metadata_tags");
    let _ = octx.write_header_with(mov_opts)?;
    let out_tb = octx
        .stream(out_stream_idx)
        .ok_or(MediaError::InvalidStream(out_stream_idx))?
        .time_base();

    let mut scaler: Option<(
        format::Pixel,
        u32,
        u32,
        color::Space,
        color::Range,
        software::scaling::Context,
    )> = None;
    let mut ff_frame = frame::Video::empty();
    let mut sw_transfer_frame = frame::Video::empty();
    let mut scaled_frame = frame::Video::empty();
    let mut pkt = Packet::empty();
    let mut out_pkt = Packet::empty();
    let mut base_origin: Option<kadr_core::Time> = None;
    let mut last_enc_pts: Option<i64> = None;
    let mut last_out_pts: Option<i64> = None;
    let mut last_out_dts: Option<i64> = None;
    let mut frames_done: u64 = 0;

    let mut drain_enc = |enc: &mut encoder::Video,
                         octx: &mut format::context::Output,
                         out_pkt: &mut Packet|
     -> Result<(), MediaError> {
        loop {
            match enc.receive_packet(out_pkt) {
                Ok(()) => {
                    out_pkt.set_stream(out_stream_idx);
                    out_pkt.rescale_ts(enc_tb, out_tb);
                    if let Some(dts) = out_pkt.dts() {
                        let dts = match last_out_dts {
                            Some(prev) if dts <= prev => prev.saturating_add(1),
                            _ => dts,
                        };
                        out_pkt.set_dts(Some(dts));
                        last_out_dts = Some(dts);
                    }
                    if let Some(pts) = out_pkt.pts() {
                        let mut pts = match last_out_pts {
                            Some(prev) if pts <= prev => prev.saturating_add(1),
                            _ => pts,
                        };
                        if let Some(dts) = out_pkt.dts()
                            && pts < dts
                        {
                            pts = dts;
                        }
                        out_pkt.set_pts(Some(pts));
                        last_out_pts = Some(pts);
                    }
                    if out_pkt.duration() <= 0 {
                        out_pkt.set_duration(1);
                    }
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

    let mut process_decoded = |ff_frame: &frame::Video,
                               scaler: &mut Option<(
        format::Pixel,
        u32,
        u32,
        color::Space,
        color::Range,
        software::scaling::Context,
    )>,
                               scaled_frame: &mut frame::Video,
                               v_encoder: &mut encoder::Video,
                               octx: &mut format::context::Output,
                               out_pkt: &mut Packet,
                               drain_enc: &mut dyn FnMut(
        &mut encoder::Video,
        &mut format::context::Output,
        &mut Packet,
    ) -> Result<(), MediaError>|
     -> Result<(), MediaError> {
        let fw = ff_frame.width();
        let fh = ff_frame.height();
        if fw == 0 || fh == 0 {
            return Ok(());
        }
        let ffmt = ff_frame.format();

        let enc_pts = if let Some(raw_pts) = ff_frame.timestamp().or_else(|| ff_frame.pts()) {
            let frame_time = crate::ts::ff_ts_to_time(raw_pts, in_tb);
            let origin = *base_origin.get_or_insert_with(|| container_origin.min(frame_time));
            let rel_time = kadr_core::Time(frame_time.0.saturating_sub(origin.0).max(0));
            let rescaled = crate::ts::time_to_ff_ts(rel_time, enc_tb);
            match last_enc_pts {
                // Advance by +1 tick (11 us at 90 kHz) instead of a full frame step to prevent VFR drift.
                Some(prev) if rescaled <= prev => prev.saturating_add(1),
                _ => rescaled.max(0),
            }
        } else {
            last_enc_pts.map_or(0, |prev| prev.saturating_add(frame_step_enc))
        };
        last_enc_pts = Some(enc_pts);

        let frame_cs = match ff_frame.color_space() {
            color::Space::Unspecified => default_src_cs,
            other => other,
        };
        let frame_range = match ff_frame.color_range() {
            color::Range::Unspecified => default_src_range,
            other => other,
        };

        let needs_color_conv = matches!(
            frame_cs,
            color::Space::BT470BG | color::Space::SMPTE170M | color::Space::FCC
        ) || frame_range == color::Range::JPEG
            || matches!(
                ffmt,
                format::Pixel::YUVJ420P | format::Pixel::YUVJ422P | format::Pixel::YUVJ444P
            );
        let needs_scale = fw != dst_w || fh != dst_h || ffmt != dst_pix_fmt || needs_color_conv;
        if needs_scale {
            let rebuild = match scaler {
                Some((pf, sw, sh, cs, rng, _)) => {
                    *pf != ffmt || *sw != fw || *sh != fh || *cs != frame_cs || *rng != frame_range
                }
                None => true,
            };
            if rebuild {
                let mut s = software::scaling::Context::get(
                    ffmt,
                    fw,
                    fh,
                    dst_pix_fmt,
                    dst_w,
                    dst_h,
                    software::scaling::Flags::FAST_BILINEAR,
                )?;
                configure_scaler_colorspace(&mut s, frame_cs, frame_range, ffmt);
                *scaler = Some((ffmt, fw, fh, frame_cs, frame_range, s));
            }
            // Guard against data race with encoder lookahead threads holding refs on previous
            // `scaled_frame` buffers (mirrors encoder.rs writable check).
            unsafe {
                let ptr = scaled_frame.as_mut_ptr();
                if ffi::av_frame_is_writable(ptr) == 0 {
                    ffi::av_frame_unref(ptr);
                }
            }
            let (_, _, _, _, _, s) = scaler.as_mut().ok_or(MediaError::FrameNotFound)?;
            s.run(ff_frame, scaled_frame)?;
            scaled_frame.set_pts(Some(enc_pts));
            v_encoder.send_frame(scaled_frame)?;
        } else {
            let mut copy = ff_frame.clone();
            copy.set_pts(Some(enc_pts));
            v_encoder.send_frame(&copy)?;
        }
        drain_enc(v_encoder, octx, out_pkt)?;

        frames_done += 1;
        if frames_done.is_multiple_of(8) {
            let secs = ff_ts_to_time(enc_pts, enc_tb).as_secs_f64();
            on_progress((secs / total_secs).clamp(0.0, 0.99) as f32);
        }
        Ok(())
    };

    let mut hw_transfer_err = false;
    while crate::read_packet(&mut ictx, &mut pkt).is_ok() {
        if cancel.load(Ordering::Acquire) {
            return Err(MediaError::Cancelled);
        }
        if pkt.stream() != stream_index {
            continue;
        }
        let mut sent = false;
        match decoder.send_packet(&pkt) {
            Ok(()) => sent = true,
            Err(ffmpeg_next::Error::Other { errno }) if errno == ffmpeg_next::error::EAGAIN => {}
            Err(_) => continue,
        }
        for attempt in 0..2 {
            while decoder.receive_frame(&mut ff_frame).is_ok() {
                if cancel.load(Ordering::Acquire) {
                    return Err(MediaError::Cancelled);
                }
                let frame_to_encode = if let Some(hw) = &hw_dec_state {
                    match crate::hw_decode::transfer_if_hw_frame(
                        &ff_frame,
                        &mut sw_transfer_frame,
                        hw.hw_pix_fmt,
                    ) {
                        Ok(true) => &sw_transfer_frame,
                        Ok(false) => &ff_frame,
                        Err(_) => {
                            crate::hw_decode::invalidate_shared_hw_device(hw.backend);
                            hw_transfer_err = true;
                            break;
                        }
                    }
                } else {
                    &ff_frame
                };
                process_decoded(
                    frame_to_encode,
                    &mut scaler,
                    &mut scaled_frame,
                    &mut v_encoder,
                    &mut octx,
                    &mut out_pkt,
                    &mut drain_enc,
                )?;
            }
            if hw_transfer_err || sent || attempt == 1 {
                break;
            }
            match decoder.send_packet(&pkt) {
                Ok(()) => sent = true,
                Err(_) => break,
            }
        }
        if hw_transfer_err {
            break;
        }
    }

    if !hw_transfer_err {
        let _ = decoder.send_eof();
        while decoder.receive_frame(&mut ff_frame).is_ok() {
            if cancel.load(Ordering::Acquire) {
                return Err(MediaError::Cancelled);
            }
            let frame_to_encode = if let Some(hw) = &hw_dec_state {
                match crate::hw_decode::transfer_if_hw_frame(
                    &ff_frame,
                    &mut sw_transfer_frame,
                    hw.hw_pix_fmt,
                ) {
                    Ok(true) => &sw_transfer_frame,
                    Ok(false) => &ff_frame,
                    Err(_) => {
                        crate::hw_decode::invalidate_shared_hw_device(hw.backend);
                        hw_transfer_err = true;
                        break;
                    }
                }
            } else {
                &ff_frame
            };
            process_decoded(
                frame_to_encode,
                &mut scaler,
                &mut scaled_frame,
                &mut v_encoder,
                &mut octx,
                &mut out_pkt,
                &mut drain_enc,
            )?;
        }
    }

    if hw_transfer_err && hw_dec_state.is_some() {
        return Ok(TranscodeOutcome::RetryCpu);
    }

    if cancel.load(Ordering::Acquire) {
        return Err(MediaError::Cancelled);
    }
    if frames_done == 0 {
        return Err(MediaError::FrameNotFound);
    }

    v_encoder.send_eof()?;
    drain_enc(&mut v_encoder, &mut octx, &mut out_pkt)?;
    octx.write_trailer()?;
    Ok(TranscodeOutcome::Done)
}

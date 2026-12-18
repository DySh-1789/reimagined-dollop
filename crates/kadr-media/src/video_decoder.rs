use crate::frame_cache::FrameCache;
use crate::hw_decode::{
    HwDecodeBackend, HwDecodeState, invalidate_shared_hw_device, transfer_if_hw_frame,
    try_attach_hw_device,
};
use crate::probe::MediaError;
use crate::pts_index::PtsIndex;
use crate::ts::ff_ts_to_time;
use ffmpeg_next::{Packet, codec, color, format, frame, software};
use kadr_core::{ColorInfo, ColorRange, ColorSpace, MediaId, PixelFormat, Plane, Time, VideoFrame};
use parking_lot::{Condvar, Mutex, RwLock};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

pub const DEFAULT_MAX_GOP_FRAMES: usize = 96;
pub const DEFAULT_MAX_GOP_BYTES: usize = 48 * 1024 * 1024;
pub type RepaintCallback = Arc<dyn Fn() + Send + Sync>;

pub struct VideoDecoder {
    path: PathBuf,
    ictx: format::context::Input,
    stream_index: usize,
    time_base: ffmpeg_next::Rational,
    decoder: codec::decoder::Video,
    hw_state: Option<HwDecodeState>,
    hw_silent_cpu_fallback: bool,
    hw_transfer_failed: bool,
    sw_transfer_frame: frame::Video,
    pts_index: Arc<PtsIndex>,
    gop_buffer: BTreeMap<i64, Arc<VideoFrame>>,
    gop_bytes: usize,
    max_gop_frames: usize,
    max_gop_bytes: usize,
    scale_div: u32,
    gop_range: Option<(Time, Time)>,
    last_decoded_pts: Option<Time>,
    default_color: ColorInfo,
    scaler: Option<(
        format::Pixel,
        u32,
        u32,
        u32,
        u32,
        ColorInfo,
        software::scaling::Context,
    )>,
    scaled_yuv: frame::Video,
    ff_frame: frame::Video,
    pkt: Packet,
    packets_decoded: u64,
}

impl VideoDecoder {
    pub fn open(path: &Path, stream_index: usize) -> Result<Self, MediaError> {
        let pts_index = Arc::new(PtsIndex::build_or_load(path, stream_index)?);
        Self::open_with_index(path, stream_index, pts_index)
    }

    pub fn open_with_index(
        path: &Path,
        stream_index: usize,
        pts_index: impl Into<Arc<PtsIndex>>,
    ) -> Result<Self, MediaError> {
        Self::open_with_limits(
            path,
            stream_index,
            pts_index.into(),
            DEFAULT_MAX_GOP_FRAMES,
            DEFAULT_MAX_GOP_BYTES,
        )
    }

    pub fn open_with_limits(
        path: &Path,
        stream_index: usize,
        pts_index: Arc<PtsIndex>,
        max_gop_frames: usize,
        max_gop_bytes: usize,
    ) -> Result<Self, MediaError> {
        Self::open_with_limits_and_scale(
            path,
            stream_index,
            pts_index,
            max_gop_frames,
            max_gop_bytes,
            1,
        )
    }

    pub fn open_with_limits_and_scale(
        path: &Path,
        stream_index: usize,
        pts_index: Arc<PtsIndex>,
        max_gop_frames: usize,
        max_gop_bytes: usize,
        scale_div: u32,
    ) -> Result<Self, MediaError> {
        Self::open_with_options(
            path,
            stream_index,
            pts_index,
            max_gop_frames,
            max_gop_bytes,
            scale_div,
            false,
        )
    }

    fn open_cpu_decoder(
        params: codec::Parameters,
        scale_div: u32,
    ) -> Result<codec::decoder::Video, MediaError> {
        let threads = thread::available_parallelism()
            .map(|n| n.get().clamp(1, 4))
            .unwrap_or(2);
        let mut ctx = codec::context::Context::from_parameters(params)?;
        ctx.set_threading(codec::threading::Config {
            kind: codec::threading::Type::Frame,
            count: threads,
        });
        unsafe {
            let avctx = ctx.as_mut_ptr();
            #[allow(clippy::unnecessary_cast)]
            {
                (*avctx).flags2 |= ffmpeg_next::ffi::AV_CODEC_FLAG2_FAST as i32;
            }
            if scale_div >= 2 {
                (*avctx).skip_loop_filter = ffmpeg_next::ffi::AVDiscard::AVDISCARD_NONREF;
            }
        }
        Ok(ctx.decoder().video()?)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_with_options(
        path: &Path,
        stream_index: usize,
        pts_index: Arc<PtsIndex>,
        max_gop_frames: usize,
        max_gop_bytes: usize,
        scale_div: u32,
        hw_decode: bool,
    ) -> Result<Self, MediaError> {
        crate::init();
        let mut ictx = format::input(path)?;
        let stream = ictx
            .stream(stream_index)
            .ok_or(MediaError::InvalidStream(stream_index))?;
        let time_base = stream.time_base();
        let params = stream.parameters();
        let codec_id = params.id();

        let (decoder, hw_state) = if hw_decode {
            let mut hw_ctx = codec::context::Context::from_parameters(params.clone())?;
            let attached = try_attach_hw_device(&mut hw_ctx, codec_id);
            if let Some(hw) = attached {
                // Keep thread_count = 1 for HWACCEL decoders to avoid surface pool starvation /
                // driver deadlocks under FF_THREAD_FRAME > 1.
                hw_ctx.set_threading(codec::threading::Config {
                    kind: codec::threading::Type::Frame,
                    count: 1,
                });
                match hw_ctx.decoder().video() {
                    Ok(dec) => (dec, Some(hw)),
                    Err(e) => {
                        invalidate_shared_hw_device(hw.backend);
                        tracing::warn!(
                            "HW decoder open failed ({}) for {}, falling back to CPU: {e}",
                            hw.backend.label(),
                            path.display()
                        );
                        (Self::open_cpu_decoder(params, scale_div)?, None)
                    }
                }
            } else {
                (Self::open_cpu_decoder(params, scale_div)?, None)
            }
        } else {
            (Self::open_cpu_decoder(params, scale_div)?, None)
        };
        crate::pts_index::discard_other_streams(&mut ictx, stream_index);

        let space = match decoder.color_space() {
            color::Space::BT470BG | color::Space::SMPTE170M | color::Space::FCC => {
                ColorSpace::Bt601
            }
            _ => ColorSpace::Bt709,
        };
        let range = match decoder.color_range() {
            color::Range::JPEG => ColorRange::Full,
            _ => ColorRange::Limited,
        };
        let normalized_scale = match scale_div {
            4 => 4,
            2 => 2,
            _ => 1,
        };

        Ok(Self {
            path: path.to_path_buf(),
            ictx,
            stream_index,
            time_base,
            decoder,
            hw_state,
            hw_silent_cpu_fallback: false,
            hw_transfer_failed: false,
            sw_transfer_frame: frame::Video::empty(),
            pts_index,
            gop_buffer: BTreeMap::new(),
            gop_bytes: 0,
            max_gop_frames: max_gop_frames.max(1),
            max_gop_bytes: max_gop_bytes.max(1024 * 1024),
            scale_div: normalized_scale,
            gop_range: None,
            last_decoded_pts: None,
            default_color: ColorInfo { space, range },
            scaler: None,
            scaled_yuv: frame::Video::empty(),
            ff_frame: frame::Video::empty(),
            pkt: Packet::empty(),
            packets_decoded: 0,
        })
    }

    /// Reopens the underlying FFmpeg decoder in pure CPU mode after a runtime HW surface transfer
    /// error so playback recovers transparently instead of failing with `FrameNotFound`.
    fn fallback_to_cpu(&mut self) -> Result<(), MediaError> {
        let prev_backend = self.active_backend();
        if let Some(hw) = &self.hw_state {
            invalidate_shared_hw_device(hw.backend);
        }
        let params = self
            .ictx
            .stream(self.stream_index)
            .ok_or(MediaError::InvalidStream(self.stream_index))?
            .parameters();
        let cpu_dec = Self::open_cpu_decoder(params, self.scale_div)?;
        self.decoder = cpu_dec;
        self.hw_state = None;
        self.hw_silent_cpu_fallback = false;
        self.hw_transfer_failed = false;
        self.sw_transfer_frame = frame::Video::empty();
        self.ff_frame = frame::Video::empty();
        self.gop_buffer.clear();
        self.gop_bytes = 0;
        self.gop_range = None;
        self.last_decoded_pts = None;
        tracing::warn!(
            "runtime HW decode transfer failed ({}) for {}; switched to CPU fallback",
            prev_backend.label(),
            self.path.display()
        );
        Ok(())
    }

    pub fn active_backend(&self) -> HwDecodeBackend {
        if self.hw_silent_cpu_fallback {
            return HwDecodeBackend::Cpu;
        }
        self.hw_state
            .as_ref()
            .map(|h| h.backend)
            .unwrap_or(HwDecodeBackend::Cpu)
    }

    pub fn pts_index(&self) -> &PtsIndex {
        &self.pts_index
    }

    pub fn pts_index_arc(&self) -> Arc<PtsIndex> {
        Arc::clone(&self.pts_index)
    }

    pub fn packets_decoded(&self) -> u64 {
        self.packets_decoded
    }

    pub fn decode_at(&mut self, t: Time) -> Result<Arc<VideoFrame>, MediaError> {
        let target_pts = self
            .pts_index
            .frame_at(t)
            .ok_or(MediaError::FrameNotFound)?
            .pts;

        // 1. Check GOP buffer directly (zero packet decoding on backward/within-GOP scrubs).
        if let Some(frame) = self.gop_buffer.get(&target_pts.0) {
            return Ok(Arc::clone(frame));
        }
        if let Some((lo, hi)) = self.gop_range
            && target_pts >= lo
            && target_pts <= hi
            && let Some((_, f)) = self.gop_buffer.range(..=target_pts.0).next_back()
            && (target_pts.0 - f.pts.0).abs() <= 2_000
        {
            return Ok(Arc::clone(f));
        }

        // 2. Decide between sequential forward decoding vs seeking to keyframe.
        let kf_target = self
            .pts_index
            .keyframe_before(target_pts)
            .map(|e| e.pts)
            .unwrap_or(Time::ZERO);

        let can_step_forward = if let Some(last) = self.last_decoded_pts {
            target_pts >= last
                && (target_pts - last) <= Time::from_secs_f64(2.0)
                && (kf_target <= last || self.gop_range.is_some_and(|(lo, _)| kf_target <= lo))
        } else {
            false
        };

        let seeking = !can_step_forward;
        if seeking {
            // Preserve negative container/edit-list PTS and add +2 us epsilon so fractional FPS
            // truncation (e.g. 29.97/30/60) never falls 1 us before a keyframe under BACKWARD seek.
            let seek_us = Time(kf_target.0.saturating_add(self.pts_index.pts_offset.0))
                .to_micros()
                .saturating_add(2);
            crate::seek_with_fallback(&mut self.ictx, seek_us);
            self.decoder.flush();
            self.gop_buffer.clear();
            self.gop_bytes = 0;
            self.gop_range = Some((kf_target, kf_target));
            self.last_decoded_pts = None;
        }

        // 3. Decode packets until we reach target_pts (or hit EOF).
        let mut reached_eof = false;
        let target_entry_idx = self
            .pts_index
            .entries
            .partition_point(|e| e.pts <= target_pts)
            .saturating_sub(1);

        while self.last_decoded_pts.is_none_or(|p| p < target_pts) {
            match crate::read_packet(&mut self.ictx, &mut self.pkt) {
                Ok(()) => {
                    if self.pkt.stream() != self.stream_index {
                        continue;
                    }
                    self.packets_decoded += 1;
                    match self.decoder.send_packet(&self.pkt) {
                        Ok(()) => {}
                        Err(e)
                            if e == ffmpeg_next::Error::Other {
                                errno: ffmpeg_next::error::EAGAIN,
                            } =>
                        {
                            self.drain_frames(target_pts, target_entry_idx, seeking);
                            if self.hw_transfer_failed {
                                break;
                            }
                            if let Err(retry_err) = self.decoder.send_packet(&self.pkt) {
                                tracing::debug!(
                                    "send_packet retry after EAGAIN failed: {retry_err}"
                                );
                                continue;
                            }
                        }
                        Err(e) => {
                            tracing::debug!("send_packet failed: {e}");
                            continue;
                        }
                    }
                    self.drain_frames(target_pts, target_entry_idx, seeking);
                    if self.hw_transfer_failed {
                        break;
                    }
                }
                Err(_) => {
                    reached_eof = true;
                    break;
                }
            }
        }

        if self.hw_transfer_failed && self.hw_state.is_some() {
            self.fallback_to_cpu()?;
            return self.decode_at(t);
        }

        if reached_eof && self.last_decoded_pts.is_none_or(|p| p < target_pts) {
            let _ = self.decoder.send_eof();
            self.drain_frames(target_pts, target_entry_idx, seeking);
            if self.hw_transfer_failed && self.hw_state.is_some() {
                self.fallback_to_cpu()?;
                return self.decode_at(t);
            }
        }

        if let Some(frame) = self.gop_buffer.get(&target_pts.0) {
            return Ok(Arc::clone(frame));
        }
        if let Some((_, f)) = self.gop_buffer.range(..=target_pts.0).next_back() {
            return Ok(Arc::clone(f));
        }
        if let Some((_, f)) = self.gop_buffer.iter().next() {
            return Ok(Arc::clone(f));
        }
        Err(MediaError::FrameNotFound)
    }

    fn drain_frames(&mut self, target_pts: Time, target_entry_idx: usize, seeking: bool) {
        while self.decoder.receive_frame(&mut self.ff_frame).is_ok() {
            let pts = match self.ff_frame.timestamp().or_else(|| self.ff_frame.pts()) {
                Some(raw_pts) => {
                    let normalized = Time(
                        ff_ts_to_time(raw_pts, self.time_base)
                            .0
                            .saturating_sub(self.pts_index.pts_offset.0)
                            .max(0),
                    );
                    self.last_decoded_pts = Some(normalized);
                    normalized
                }
                None => {
                    let next = match self.last_decoded_pts {
                        Some(last) => Time(last.0.saturating_add(1)),
                        None => Time::ZERO,
                    };
                    self.last_decoded_pts = Some(next);
                    next
                }
            };

            // On random seek across long GOPs (especially 4K), skip allocating & copying early
            // intermediate frames that would immediately be evicted from gop_buffer before we
            // even reach target_pts.
            if seeking && pts < target_pts {
                let (dw, dh, _) = effective_dims_for(
                    self.scale_div,
                    self.ff_frame.width(),
                    self.ff_frame.height(),
                );
                let est_bytes = ((dw as usize) * (dh as usize) * 3 / 2).max(1);
                let max_keep = (self.max_gop_bytes / est_bytes)
                    .min(self.max_gop_frames)
                    .max(1);
                let cur_idx = self
                    .pts_index
                    .entries
                    .partition_point(|e| e.pts <= pts)
                    .saturating_sub(1);
                let remaining = target_entry_idx.saturating_sub(cur_idx);
                if remaining >= max_keep {
                    continue;
                }
            }

            let hw_pix_fmt = self.hw_state.as_ref().map(|hw| hw.hw_pix_fmt);
            let convert_res = if let Some(hw_pix_fmt) = hw_pix_fmt {
                match transfer_if_hw_frame(&self.ff_frame, &mut self.sw_transfer_frame, hw_pix_fmt)
                {
                    Ok(true) => {
                        self.hw_silent_cpu_fallback = false;
                        convert_ff_frame_fields(
                            &self.sw_transfer_frame,
                            pts,
                            self.scale_div,
                            self.default_color,
                            &mut self.scaler,
                            &mut self.scaled_yuv,
                        )
                    }
                    Ok(false) => {
                        // hw_get_format fell back to a software pixel format (e.g. 10-bit profile):
                        // clear hw_state so fallback doesn't stay stuck and accurately report CPU decoding.
                        self.hw_silent_cpu_fallback = true;
                        self.hw_state = None;
                        convert_ff_frame_fields(
                            &self.ff_frame,
                            pts,
                            self.scale_div,
                            self.default_color,
                            &mut self.scaler,
                            &mut self.scaled_yuv,
                        )
                    }
                    Err(rc) => {
                        tracing::debug!("av_hwframe_transfer_data failed (rc={rc})");
                        self.hw_transfer_failed = true;
                        return;
                    }
                }
            } else {
                convert_ff_frame_fields(
                    &self.ff_frame,
                    pts,
                    self.scale_div,
                    self.default_color,
                    &mut self.scaler,
                    &mut self.scaled_yuv,
                )
            };

            if let Ok(vf) = convert_res {
                let bytes = vf.byte_len();
                let arc = Arc::new(vf);
                if let Some(old) = self.gop_buffer.insert(pts.0, arc) {
                    self.gop_bytes = self.gop_bytes.saturating_sub(old.byte_len());
                }
                self.gop_bytes += bytes;

                while self.gop_buffer.len() > self.max_gop_frames
                    || (self.gop_bytes > self.max_gop_bytes && self.gop_buffer.len() > 1)
                {
                    if let Some((&oldest_key, _)) = self.gop_buffer.iter().next()
                        && let Some(removed) = self.gop_buffer.remove(&oldest_key)
                    {
                        self.gop_bytes = self.gop_bytes.saturating_sub(removed.byte_len());
                    } else {
                        break;
                    }
                }
                if let Some((&lo, _)) = self.gop_buffer.iter().next()
                    && let Some((&hi, _)) = self.gop_buffer.iter().next_back()
                {
                    self.gop_range = Some((Time(lo), Time(hi)));
                }
            }
        }
    }
}

fn effective_dims_for(scale_div: u32, w: u32, h: u32) -> (u32, u32, u32) {
    if scale_div > 1 && w >= scale_div * 4 && h >= scale_div * 4 {
        let dw = ((w / scale_div) & !1).max(2);
        let dh = ((h / scale_div) & !1).max(2);
        (dw, dh, scale_div)
    } else {
        (w, h, 1)
    }
}

#[allow(clippy::type_complexity)]
fn convert_ff_frame_fields(
    src: &frame::Video,
    pts: Time,
    scale_div: u32,
    default_color: ColorInfo,
    scaler: &mut Option<(
        format::Pixel,
        u32,
        u32,
        u32,
        u32,
        ColorInfo,
        software::scaling::Context,
    )>,
    scaled_yuv: &mut frame::Video,
) -> Result<VideoFrame, MediaError> {
    let w = src.width();
    let h = src.height();
    let (dst_w, dst_h, eff_div) = effective_dims_for(scale_div, w, h);

    let space = match src.color_space() {
        color::Space::BT470BG | color::Space::SMPTE170M | color::Space::FCC => ColorSpace::Bt601,
        color::Space::BT709 => ColorSpace::Bt709,
        _ => default_color.space,
    };
    let range = match src.color_range() {
        color::Range::JPEG => ColorRange::Full,
        color::Range::MPEG => ColorRange::Limited,
        _ => {
            if matches!(
                src.format(),
                format::Pixel::YUVJ420P
                    | format::Pixel::YUVJ422P
                    | format::Pixel::YUVJ444P
                    | format::Pixel::YUVJ440P
            ) {
                ColorRange::Full
            } else {
                default_color.range
            }
        }
    };
    let color = ColorInfo { space, range };

    match src.format() {
        format::Pixel::YUV420P | format::Pixel::YUVJ420P => {
            if eff_div == 1 {
                let cw = w.div_ceil(2);
                let ch = h.div_ceil(2);
                Ok(VideoFrame {
                    frame_id: kadr_core::next_frame_id(),
                    width: w,
                    height: h,
                    pts,
                    format: PixelFormat::Yuv420p,
                    color,
                    planes: vec![
                        copy_plane_tight(src.data(0), src.stride(0), w, h),
                        copy_plane_tight(src.data(1), src.stride(1), cw, ch),
                        copy_plane_tight(src.data(2), src.stride(2), cw, ch),
                    ],
                })
            } else {
                let dst_cw = dst_w / 2;
                let dst_ch = dst_h / 2;
                let src_cw = w.div_ceil(2);
                let src_ch = h.div_ceil(2);
                Ok(VideoFrame {
                    frame_id: kadr_core::next_frame_id(),
                    width: dst_w,
                    height: dst_h,
                    pts,
                    format: PixelFormat::Yuv420p,
                    color,
                    planes: vec![
                        downsample_plane_u8(
                            src.data(0),
                            src.stride(0),
                            w,
                            h,
                            dst_w,
                            dst_h,
                            eff_div,
                        ),
                        downsample_plane_u8(
                            src.data(1),
                            src.stride(1),
                            src_cw,
                            src_ch,
                            dst_cw,
                            dst_ch,
                            eff_div,
                        ),
                        downsample_plane_u8(
                            src.data(2),
                            src.stride(2),
                            src_cw,
                            src_ch,
                            dst_cw,
                            dst_ch,
                            eff_div,
                        ),
                    ],
                })
            }
        }
        format::Pixel::NV12 => {
            if eff_div == 1 {
                let cw = w.div_ceil(2);
                let ch = h.div_ceil(2);
                Ok(VideoFrame {
                    frame_id: kadr_core::next_frame_id(),
                    width: w,
                    height: h,
                    pts,
                    format: PixelFormat::Nv12,
                    color,
                    planes: vec![
                        copy_plane_tight(src.data(0), src.stride(0), w, h),
                        copy_plane_tight(src.data(1), src.stride(1), cw * 2, ch),
                    ],
                })
            } else {
                let dst_cw = dst_w / 2;
                let dst_ch = dst_h / 2;
                let src_cw = w.div_ceil(2);
                let src_ch = h.div_ceil(2);
                Ok(VideoFrame {
                    frame_id: kadr_core::next_frame_id(),
                    width: dst_w,
                    height: dst_h,
                    pts,
                    format: PixelFormat::Nv12,
                    color,
                    planes: vec![
                        downsample_plane_u8(
                            src.data(0),
                            src.stride(0),
                            w,
                            h,
                            dst_w,
                            dst_h,
                            eff_div,
                        ),
                        downsample_nv12_uv(
                            src.data(1),
                            src.stride(1),
                            src_cw,
                            src_ch,
                            dst_cw,
                            dst_ch,
                            eff_div,
                        ),
                    ],
                })
            }
        }
        other_fmt => {
            let needs_rebuild = match scaler.as_ref() {
                Some((fmt, sw, sh, dw, dh, sc, _)) => {
                    *fmt != other_fmt
                        || *sw != w
                        || *sh != h
                        || *dw != dst_w
                        || *dh != dst_h
                        || *sc != color
                }
                None => true,
            };
            if needs_rebuild {
                *scaled_yuv = frame::Video::empty();
                let flags = if eff_div > 1 {
                    software::scaling::Flags::FAST_BILINEAR
                } else {
                    software::scaling::Flags::BILINEAR
                };
                let mut s = software::scaling::Context::get(
                    other_fmt,
                    w,
                    h,
                    format::Pixel::YUV420P,
                    dst_w,
                    dst_h,
                    flags,
                )?;
                unsafe {
                    let cs = match color.space {
                        ColorSpace::Bt601 => ffmpeg_next::ffi::SWS_CS_ITU601,
                        ColorSpace::Bt709 => ffmpeg_next::ffi::SWS_CS_ITU709,
                    };
                    let coeffs = ffmpeg_next::ffi::sws_getCoefficients(cs);
                    let range_flag = match color.range {
                        ColorRange::Full => 1,
                        ColorRange::Limited => 0,
                    };
                    let _ = ffmpeg_next::ffi::sws_setColorspaceDetails(
                        s.as_mut_ptr(),
                        coeffs,
                        range_flag,
                        coeffs,
                        range_flag,
                        0,
                        1 << 16,
                        1 << 16,
                    );
                }
                *scaler = Some((other_fmt, w, h, dst_w, dst_h, color, s));
            }
            let (_, _, _, _, _, _, sc) = scaler.as_mut().ok_or(MediaError::FrameNotFound)?;
            sc.run(src, scaled_yuv)?;
            let cw = dst_w.div_ceil(2);
            let ch = dst_h.div_ceil(2);
            Ok(VideoFrame {
                frame_id: kadr_core::next_frame_id(),
                width: dst_w,
                height: dst_h,
                pts,
                format: PixelFormat::Yuv420p,
                color,
                planes: vec![
                    copy_plane_tight(scaled_yuv.data(0), scaled_yuv.stride(0), dst_w, dst_h),
                    copy_plane_tight(scaled_yuv.data(1), scaled_yuv.stride(1), cw, ch),
                    copy_plane_tight(scaled_yuv.data(2), scaled_yuv.stride(2), cw, ch),
                ],
            })
        }
    }
}

fn copy_plane_tight(data: &[u8], stride: usize, row_bytes: u32, rows: u32) -> Plane {
    let rb = row_bytes as usize;
    let total = rb * rows as usize;
    if stride == rb && data.len() >= total {
        return Plane {
            data: data[..total].to_vec(),
            stride: row_bytes,
        };
    }
    let mut out = Vec::with_capacity(total);
    for r in 0..rows as usize {
        let start = r * stride;
        let end = (start + rb).min(data.len());
        if start < data.len() {
            out.extend_from_slice(&data[start..end]);
            if end - start < rb {
                out.resize(out.len() + (rb - (end - start)), 0);
            }
        } else {
            out.resize(out.len() + rb, 0);
        }
    }
    Plane {
        data: out,
        stride: row_bytes,
    }
}

/// Fast 2x or 4x box-filter planar downsampler for preview-quality YUV420p/NV12 frames.
fn downsample_plane_u8(
    data: &[u8],
    stride: usize,
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    div: u32,
) -> Plane {
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let sw = src_w as usize;
    let sh = src_h as usize;
    let step = div as usize;
    let mut out = vec![0u8; dw * dh];

    if step == 2 {
        let interior_dw = (sw / 2).min(dw);
        let max_sx = sw.saturating_sub(1);
        for dy in 0..dh {
            let sy0 = (dy * 2).min(sh.saturating_sub(1));
            let sy1 = (sy0 + 1).min(sh.saturating_sub(1));
            let r0 = sy0 * stride;
            let r1 = sy1 * stride;
            if r1 + sw > data.len() || r0 + sw > data.len() {
                continue;
            }
            let s0 = &data[r0..r0 + sw];
            let s1 = &data[r1..r1 + sw];
            let dst_row = &mut out[dy * dw..(dy + 1) * dw];

            let (out_chunks, out_rem) = dst_row[..interior_dw].as_chunks_mut::<8>();
            let (s0_chunks, rem_a) = s0[..interior_dw * 2].as_chunks::<16>();
            let (s1_chunks, rem_b) = s1[..interior_dw * 2].as_chunks::<16>();
            for ((d, a), b) in out_chunks
                .iter_mut()
                .zip(s0_chunks.iter())
                .zip(s1_chunks.iter())
            {
                for (i, slot) in d.iter_mut().enumerate() {
                    let x = i * 2;
                    let sum = a[x] as u16 + a[x + 1] as u16 + b[x] as u16 + b[x + 1] as u16;
                    *slot = ((sum + 2) >> 2) as u8;
                }
            }
            for (i, slot) in out_rem.iter_mut().enumerate() {
                let x = i * 2;
                let sum =
                    rem_a[x] as u16 + rem_a[x + 1] as u16 + rem_b[x] as u16 + rem_b[x + 1] as u16;
                *slot = ((sum + 2) >> 2) as u8;
            }
            for (i, slot) in dst_row[interior_dw..].iter_mut().enumerate() {
                let dx = interior_dw + i;
                let sx0 = (dx * 2).min(max_sx);
                let sx1 = (sx0 + 1).min(max_sx);
                let sum = s0[sx0] as u16 + s0[sx1] as u16 + s1[sx0] as u16 + s1[sx1] as u16;
                *slot = ((sum + 2) >> 2) as u8;
            }
        }
    } else {
        // 4x downsample: average 2x2 samples strided by 2 inside each 4x4 block (4 loads/px)
        let interior_dw = (sw / 4).min(dw);
        let max_sx = sw.saturating_sub(1);
        for dy in 0..dh {
            let sy0 = (dy * step).min(sh.saturating_sub(1));
            let sy1 = (sy0 + 2).min(sh.saturating_sub(1));
            let r0 = sy0 * stride;
            let r1 = sy1 * stride;
            if r1 + sw > data.len() || r0 + sw > data.len() {
                continue;
            }
            let s0 = &data[r0..r0 + sw];
            let s1 = &data[r1..r1 + sw];
            let dst_row = &mut out[dy * dw..(dy + 1) * dw];

            let (out_chunks, out_rem) = dst_row[..interior_dw].as_chunks_mut::<4>();
            let (s0_chunks, rem_a) = s0[..interior_dw * 4].as_chunks::<16>();
            let (s1_chunks, rem_b) = s1[..interior_dw * 4].as_chunks::<16>();
            for ((d, a), b) in out_chunks
                .iter_mut()
                .zip(s0_chunks.iter())
                .zip(s1_chunks.iter())
            {
                for (i, slot) in d.iter_mut().enumerate() {
                    let x = i * 4;
                    let sum = a[x] as u16 + a[x + 2] as u16 + b[x] as u16 + b[x + 2] as u16;
                    *slot = ((sum + 2) >> 2) as u8;
                }
            }
            for (i, slot) in out_rem.iter_mut().enumerate() {
                let x = i * 4;
                let sum =
                    rem_a[x] as u16 + rem_a[x + 2] as u16 + rem_b[x] as u16 + rem_b[x + 2] as u16;
                *slot = ((sum + 2) >> 2) as u8;
            }
            for (i, slot) in dst_row[interior_dw..].iter_mut().enumerate() {
                let dx = interior_dw + i;
                let sx0 = (dx * step).min(max_sx);
                let sx1 = (sx0 + 2).min(max_sx);
                let sum = s0[sx0] as u16 + s0[sx1] as u16 + s1[sx0] as u16 + s1[sx1] as u16;
                *slot = ((sum + 2) >> 2) as u8;
            }
        }
    }

    Plane {
        data: out,
        stride: dst_w,
    }
}

/// Fast 2x or 4x box-filter downsampler for interleaved NV12 UV chroma planes.
fn downsample_nv12_uv(
    data: &[u8],
    stride: usize,
    src_cw: u32,
    src_ch: u32,
    dst_cw: u32,
    dst_ch: u32,
    div: u32,
) -> Plane {
    let dcw = dst_cw as usize;
    let dch = dst_ch as usize;
    let scw = src_cw as usize;
    let sch = src_ch as usize;
    let step = div as usize;
    let sub = if step == 2 { 1 } else { 2 };
    let mut out = vec![128u8; dcw * 2 * dch];
    let src_row_bytes = scw * 2;
    let interior_cw = (scw / step).min(dcw);
    let max_sx = scw.saturating_sub(1);

    for dy in 0..dch {
        let sy0 = (dy * step).min(sch.saturating_sub(1));
        let sy1 = (sy0 + sub).min(sch.saturating_sub(1));
        let r0 = sy0 * stride;
        let r1 = sy1 * stride;
        if r0 + src_row_bytes > data.len() || r1 + src_row_bytes > data.len() {
            continue;
        }
        let s0 = &data[r0..r0 + src_row_bytes];
        let s1 = &data[r1..r1 + src_row_bytes];
        let dst_row = &mut out[dy * dcw * 2..(dy + 1) * dcw * 2];

        if step == 2 {
            let (out_chunks, out_rem) = dst_row[..interior_cw * 2].as_chunks_mut::<8>();
            let (s0_chunks, rem_a) = s0[..interior_cw * 4].as_chunks::<16>();
            let (s1_chunks, rem_b) = s1[..interior_cw * 4].as_chunks::<16>();
            for ((d, a), b) in out_chunks
                .iter_mut()
                .zip(s0_chunks.iter())
                .zip(s1_chunks.iter())
            {
                for i in 0..4 {
                    let sx = i * 4;
                    let ox = i * 2;
                    let u_sum = a[sx] as u16 + a[sx + 2] as u16 + b[sx] as u16 + b[sx + 2] as u16;
                    let v_sum =
                        a[sx + 1] as u16 + a[sx + 3] as u16 + b[sx + 1] as u16 + b[sx + 3] as u16;
                    d[ox] = ((u_sum + 2) >> 2) as u8;
                    d[ox + 1] = ((v_sum + 2) >> 2) as u8;
                }
            }
            for (i, d) in out_rem.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let sx = i * 4;
                let u_sum = rem_a[sx] as u16
                    + rem_a[sx + 2] as u16
                    + rem_b[sx] as u16
                    + rem_b[sx + 2] as u16;
                let v_sum = rem_a[sx + 1] as u16
                    + rem_a[sx + 3] as u16
                    + rem_b[sx + 1] as u16
                    + rem_b[sx + 3] as u16;
                d[0] = ((u_sum + 2) >> 2) as u8;
                d[1] = ((v_sum + 2) >> 2) as u8;
            }
        } else {
            let (out_chunks, out_rem) = dst_row[..interior_cw * 2].as_chunks_mut::<8>();
            let (s0_chunks, rem_a) = s0[..interior_cw * 8].as_chunks::<32>();
            let (s1_chunks, rem_b) = s1[..interior_cw * 8].as_chunks::<32>();
            for ((d, a), b) in out_chunks
                .iter_mut()
                .zip(s0_chunks.iter())
                .zip(s1_chunks.iter())
            {
                for i in 0..4 {
                    let sx = i * 8;
                    let ox = i * 2;
                    let u_sum = a[sx] as u16 + a[sx + 4] as u16 + b[sx] as u16 + b[sx + 4] as u16;
                    let v_sum =
                        a[sx + 1] as u16 + a[sx + 5] as u16 + b[sx + 1] as u16 + b[sx + 5] as u16;
                    d[ox] = ((u_sum + 2) >> 2) as u8;
                    d[ox + 1] = ((v_sum + 2) >> 2) as u8;
                }
            }
            for (i, d) in out_rem.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let sx = i * 8;
                let u_sum = rem_a[sx] as u16
                    + rem_a[sx + 4] as u16
                    + rem_b[sx] as u16
                    + rem_b[sx + 4] as u16;
                let v_sum = rem_a[sx + 1] as u16
                    + rem_a[sx + 5] as u16
                    + rem_b[sx + 1] as u16
                    + rem_b[sx + 5] as u16;
                d[0] = ((u_sum + 2) >> 2) as u8;
                d[1] = ((v_sum + 2) >> 2) as u8;
            }
        }

        for dx in interior_cw..dcw {
            let sx0 = (dx * step).min(max_sx);
            let sx1 = (sx0 + sub).min(max_sx);
            let u_sum =
                s0[sx0 * 2] as u16 + s0[sx1 * 2] as u16 + s1[sx0 * 2] as u16 + s1[sx1 * 2] as u16;
            let v_sum = s0[sx0 * 2 + 1] as u16
                + s0[sx1 * 2 + 1] as u16
                + s1[sx0 * 2 + 1] as u16
                + s1[sx1 * 2 + 1] as u16;
            dst_row[dx * 2] = ((u_sum + 2) >> 2) as u8;
            dst_row[dx * 2 + 1] = ((v_sum + 2) >> 2) as u8;
        }
    }

    Plane {
        data: out,
        stride: dst_cw * 2,
    }
}

// ---------------------------------------------------------------------------
// Background worker per active video asset
// ---------------------------------------------------------------------------

#[derive(Default)]
struct WorkerState {
    urgent: VecDeque<Time>,
    prefetch: VecDeque<Time>,
    quit: bool,
}

pub struct VideoDecoderWorker {
    state: Arc<(Mutex<WorkerState>, Condvar)>,
    cancel: Arc<AtomicBool>,
    pts_index: Arc<RwLock<Option<Arc<PtsIndex>>>>,
    active_backend: Arc<RwLock<HwDecodeBackend>>,
    handle: Option<JoinHandle<()>>,
}

impl VideoDecoderWorker {
    pub fn spawn(
        media_id: MediaId,
        path: PathBuf,
        stream_index: usize,
        cache: Arc<Mutex<FrameCache>>,
        repaint: RepaintCallback,
    ) -> Self {
        Self::spawn_with_limits(
            media_id,
            path,
            stream_index,
            cache,
            repaint,
            DEFAULT_MAX_GOP_FRAMES,
            DEFAULT_MAX_GOP_BYTES,
        )
    }

    pub fn spawn_with_limits(
        media_id: MediaId,
        path: PathBuf,
        stream_index: usize,
        cache: Arc<Mutex<FrameCache>>,
        repaint: RepaintCallback,
        max_gop_frames: usize,
        max_gop_bytes: usize,
    ) -> Self {
        Self::spawn_with_limits_and_scale(
            media_id,
            path,
            stream_index,
            cache,
            repaint,
            max_gop_frames,
            max_gop_bytes,
            1,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn spawn_with_limits_and_scale(
        media_id: MediaId,
        path: PathBuf,
        stream_index: usize,
        cache: Arc<Mutex<FrameCache>>,
        repaint: RepaintCallback,
        max_gop_frames: usize,
        max_gop_bytes: usize,
        scale_div: u32,
    ) -> Self {
        Self::spawn_with_options(
            media_id,
            path,
            stream_index,
            cache,
            repaint,
            max_gop_frames,
            max_gop_bytes,
            scale_div,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn spawn_with_options(
        media_id: MediaId,
        path: PathBuf,
        stream_index: usize,
        cache: Arc<Mutex<FrameCache>>,
        repaint: RepaintCallback,
        max_gop_frames: usize,
        max_gop_bytes: usize,
        scale_div: u32,
        hw_decode: bool,
    ) -> Self {
        let cache_epoch = cache.lock().epoch();
        Self::spawn_with_options_epoch(
            media_id,
            path,
            stream_index,
            cache,
            cache_epoch,
            repaint,
            max_gop_frames,
            max_gop_bytes,
            scale_div,
            hw_decode,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn spawn_with_options_epoch(
        media_id: MediaId,
        path: PathBuf,
        stream_index: usize,
        cache: Arc<Mutex<FrameCache>>,
        cache_epoch: u64,
        repaint: RepaintCallback,
        max_gop_frames: usize,
        max_gop_bytes: usize,
        scale_div: u32,
        hw_decode: bool,
    ) -> Self {
        let pts_index = Arc::new(RwLock::new(None));
        let pts_bg = Arc::clone(&pts_index);
        let active_backend = Arc::new(RwLock::new(HwDecodeBackend::Cpu));
        let backend_bg = Arc::clone(&active_backend);
        let state = Arc::new((Mutex::new(WorkerState::default()), Condvar::new()));
        let state_bg = Arc::clone(&state);
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);

        let handle = thread::Builder::new()
            .name(format!("kadr-vdec-{}", media_id.0))
            .spawn(move || {
                let pts_idx =
                    match PtsIndex::build_or_load_cancellable(&path, stream_index, &cancel_bg) {
                        Ok(idx) => Arc::new(idx),
                        Err(MediaError::Cancelled) => return,
                        Err(e) => {
                            tracing::error!(
                                "failed to build pts index for {}: {e}",
                                path.display()
                            );
                            return;
                        }
                    };
                if cancel_bg.load(Ordering::Acquire) {
                    return;
                }
                let mut decoder = match VideoDecoder::open_with_options(
                    &path,
                    stream_index,
                    Arc::clone(&pts_idx),
                    max_gop_frames,
                    max_gop_bytes,
                    scale_div,
                    hw_decode,
                ) {
                    Ok(d) => d,
                    Err(e) => {
                        tracing::error!("failed to open video decoder for {}: {e}", path.display());
                        return;
                    }
                };
                *backend_bg.write() = decoder.active_backend();
                *pts_bg.write() = Some(pts_idx);
                (repaint)();

                let (lock, cv) = &*state_bg;
                loop {
                    let (target, is_urgent) = {
                        let mut guard = lock.lock();
                        loop {
                            if guard.quit || cancel_bg.load(Ordering::Acquire) {
                                return;
                            }
                            if let Some(u) = guard.urgent.pop_front() {
                                break (u, true);
                            }
                            if let Some(p) = guard.prefetch.pop_front() {
                                break (p, false);
                            }
                            cv.wait(&mut guard);
                        }
                    };

                    // Skip if exact/near frame is already cached
                    let target_pts = decoder
                        .pts_index()
                        .frame_at(target)
                        .map(|e| e.pts)
                        .unwrap_or(target);
                    let (epoch_stale, already) = {
                        let mut c = cache.lock();
                        if c.epoch() != cache_epoch {
                            (true, false)
                        } else {
                            let hit = c
                                .get_matching(media_id, target_pts, Time::from_ticks(2_000))
                                .is_some();
                            (false, hit)
                        }
                    };
                    if epoch_stale {
                        continue;
                    }
                    if already {
                        if is_urgent {
                            (repaint)();
                        }
                        continue;
                    }

                    match decoder.decode_at(target) {
                        Ok(frame) => {
                            let cur_backend = decoder.active_backend();
                            if *backend_bg.read() != cur_backend {
                                *backend_bg.write() = cur_backend;
                            }
                            let inserted = {
                                let mut c = cache.lock();
                                if cancel_bg.load(Ordering::Acquire) {
                                    return;
                                }
                                c.insert_if_epoch(cache_epoch, media_id, frame)
                            };
                            if inserted && is_urgent {
                                (repaint)();
                            }
                        }
                        Err(e) => {
                            let cur_backend = decoder.active_backend();
                            if *backend_bg.read() != cur_backend {
                                *backend_bg.write() = cur_backend;
                            }
                            tracing::debug!("decode_at failed for {}: {e}", path.display());
                        }
                    }
                }
            })
            .ok();

        Self {
            state,
            cancel,
            pts_index,
            active_backend,
            handle,
        }
    }

    /// Signals this worker to stop immediately without blocking to join the thread.
    /// Call before sending evicted workers to an async reaper thread so in-flight decodes
    /// stop touching the cache right away.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
        let (lock, cv) = &*self.state;
        let mut guard = lock.lock();
        guard.quit = true;
        guard.urgent.clear();
        guard.prefetch.clear();
        cv.notify_all();
    }

    pub fn active_backend(&self) -> HwDecodeBackend {
        *self.active_backend.read()
    }

    pub fn pts_index(&self) -> Option<Arc<PtsIndex>> {
        self.pts_index.read().as_ref().map(Arc::clone)
    }

    pub fn request_frame(&self, t: Time) {
        self.request_frames(&[t]);
    }

    pub fn request_frames(&self, times: &[Time]) {
        self.request_urgent_and_prefetch(times, &[]);
    }

    pub fn request_prefetch(&self, times: &[Time]) {
        let (lock, cv) = &*self.state;
        let mut guard = lock.lock();
        for &t in times {
            if guard.prefetch.len() >= 8 {
                break;
            }
            if !guard.prefetch.contains(&t) {
                guard.prefetch.push_back(t);
            }
        }
        cv.notify_one();
    }

    /// Replaces the worker's urgent and prefetch queues under a single lock acquisition and
    /// issues a single condvar wake-up.
    pub fn request_urgent_and_prefetch(&self, urgent: &[Time], prefetch: &[Time]) {
        let (lock, cv) = &*self.state;
        let mut guard = lock.lock();
        guard.urgent.clear();
        guard.prefetch.clear();
        for &t in urgent {
            if guard.urgent.len() >= 8 {
                break;
            }
            if !guard.urgent.contains(&t) {
                guard.urgent.push_back(t);
            }
        }
        for &t in prefetch {
            if guard.prefetch.len() >= 8 {
                break;
            }
            if !guard.prefetch.contains(&t) {
                guard.prefetch.push_back(t);
            }
        }
        cv.notify_one();
    }
}

impl Drop for VideoDecoderWorker {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        {
            let (lock, cv) = &*self.state;
            let mut guard = lock.lock();
            guard.quit = true;
            cv.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

use crate::probe::MediaError;
use ffmpeg_next::{ChannelLayout, Dictionary, Packet, codec, color, encoder, format, frame};
use kadr_core::Rational;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct ExportCodecConfig {
    pub width: u32,
    pub height: u32,
    pub fps: Rational,
    pub sample_rate: u32,
    pub crf: u8,
    pub bitrate_kbps: Option<u32>,
    pub preset: String,
    pub encoder_preference: Vec<String>,
}

impl Default for ExportCodecConfig {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            fps: Rational::fps(30, 1),
            sample_rate: 48_000,
            crf: 18,
            bitrate_kbps: None,
            preset: "medium".into(),
            encoder_preference: vec![
                "h264_nvenc".into(),
                "h264_qsv".into(),
                "h264_mf".into(),
                "h264_videotoolbox".into(),
                "h264_vaapi".into(),
                "libx264".into(),
                "libopenh264".into(),
            ],
        }
    }
}

pub fn available_h264_encoders(preference: &[String]) -> Vec<String> {
    crate::init();
    preference
        .iter()
        .filter(|name| encoder::find_by_name(name).is_some())
        .cloned()
        .collect()
}

/// Computes a resolution- and FPS-scaled default video bitrate in bits/sec (~9 Mbps for 1080p30,
/// ~18 Mbps for 1080p60, ~37 Mbps for 4K30) for encoders that do not use CRF/CQ.
pub fn recommended_bitrate_bps(width: u32, height: u32, fps: Rational) -> usize {
    let pixels_per_sec = (width.max(2) as f64) * (height.max(2) as f64) * fps.as_f64().max(1.0);
    ((pixels_per_sec * 0.15).round() as usize).clamp(2_000_000, 80_000_000)
}

struct UnfinishedOutputCleanup(Option<PathBuf>);

impl Drop for UnfinishedOutputCleanup {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

pub struct Mp4Encoder {
    octx: format::context::Output,
    v_stream_idx: usize,
    v_encoder: encoder::Video,
    v_enc_tb: ffmpeg_next::Rational,
    v_ost_tb: ffmpeg_next::Rational,
    v_pix_fmt: format::Pixel,
    v_frame: frame::Video,
    v_pkt: Packet,
    v_last_dts: Option<i64>,
    a_stream_idx: usize,
    a_encoder: encoder::Audio,
    a_enc_tb: ffmpeg_next::Rational,
    a_ost_tb: ffmpeg_next::Rational,
    a_frame: frame::Audio,
    a_pkt: Packet,
    a_frame_size: usize,
    a_pending_interleaved: Vec<f32>,
    a_pending_offset: usize,
    a_samples_written: i64,
    a_last_pts: Option<i64>,
    a_last_dts: Option<i64>,
    width: u32,
    height: u32,
    encoder_name: String,
    // Dropped last (after `octx` closes the file handle) to clean up partial output on abort/error.
    cleanup: UnfinishedOutputCleanup,
}

impl Mp4Encoder {
    pub fn create(path: &Path, cfg: &ExportCodecConfig) -> Result<Self, MediaError> {
        if cfg.width < 2
            || cfg.height < 2
            || !cfg.width.is_multiple_of(2)
            || !cfg.height.is_multiple_of(2)
        {
            return Err(MediaError::InvalidDimensions(cfg.width, cfg.height));
        }
        if cfg.fps.num <= 0 || cfg.fps.den <= 0 {
            return Err(MediaError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("invalid export fps {}/{}", cfg.fps.num, cfg.fps.den),
            )));
        }
        crate::init();
        let octx = format::output(path)?;
        match Self::create_with_output(octx, path, cfg) {
            Ok(enc) => Ok(enc),
            Err(e) => {
                let _ = std::fs::remove_file(path);
                Err(e)
            }
        }
    }

    fn create_with_output(
        mut octx: format::context::Output,
        path: &Path,
        cfg: &ExportCodecConfig,
    ) -> Result<Self, MediaError> {
        let global_header = octx.format().flags().contains(format::Flags::GLOBAL_HEADER);

        // 1. Open video encoder using preference chain
        let (v_codec, v_opened, v_pix_fmt, encoder_name) = open_video_encoder(cfg, global_header)?;
        let mut v_ost = octx.add_stream(v_codec)?;
        let v_stream_idx = v_ost.index();
        v_ost.set_parameters(&v_opened);
        let (fps_num, fps_den) = fps_to_i32(cfg.fps)?;
        let v_enc_tb = ffmpeg_next::Rational(fps_den, fps_num);
        v_ost.set_avg_frame_rate(ffmpeg_next::Rational(fps_num, fps_den));
        v_ost.set_time_base(v_enc_tb);

        // 2. Open AAC audio encoder (planar f32 stereo)
        let a_codec = encoder::find(codec::Id::AAC).ok_or(MediaError::NoEncoder)?;
        let a_ctx = codec::context::Context::new_with_codec(a_codec);
        let mut a_enc = a_ctx.encoder().audio()?;
        if global_header {
            a_enc.set_flags(codec::Flags::GLOBAL_HEADER);
        }
        a_enc.set_rate(cfg.sample_rate as i32);
        a_enc.set_channel_layout(ChannelLayout::STEREO);
        a_enc.set_format(format::Sample::F32(format::sample::Type::Planar));
        a_enc.set_bit_rate(192_000);
        let a_enc_tb = ffmpeg_next::Rational(1, cfg.sample_rate as i32);
        a_enc.set_time_base(a_enc_tb);
        let a_opened = a_enc.open_as(a_codec)?;
        let fs = a_opened.frame_size() as usize;
        let a_frame_size = if fs == 0 { 1024 } else { fs };

        let mut a_ost = octx.add_stream(a_codec)?;
        let a_stream_idx = a_ost.index();
        a_ost.set_parameters(&a_opened);
        a_ost.set_time_base(a_enc_tb);

        // 3. Write header (+faststart for MP4)
        let mut mov_opts = Dictionary::new();
        mov_opts.set("movflags", "+faststart");
        let _ = octx.write_header_with(mov_opts)?;

        let v_ost_tb = octx
            .stream(v_stream_idx)
            .ok_or(MediaError::InvalidStream(v_stream_idx))?
            .time_base();
        let a_ost_tb = octx
            .stream(a_stream_idx)
            .ok_or(MediaError::InvalidStream(a_stream_idx))?
            .time_base();
        let v_frame = frame::Video::new(v_pix_fmt, cfg.width, cfg.height);
        let mut a_frame = frame::Audio::new(
            format::Sample::F32(format::sample::Type::Planar),
            a_frame_size,
            ChannelLayout::STEREO,
        );
        a_frame.set_rate(cfg.sample_rate);

        Ok(Self {
            octx,
            v_stream_idx,
            v_encoder: v_opened,
            v_enc_tb,
            v_ost_tb,
            v_pix_fmt,
            v_frame,
            v_pkt: Packet::empty(),
            v_last_dts: None,
            a_stream_idx,
            a_encoder: a_opened,
            a_enc_tb,
            a_ost_tb,
            a_frame,
            a_pkt: Packet::empty(),
            a_frame_size,
            a_pending_interleaved: Vec::new(),
            a_pending_offset: 0,
            a_samples_written: 0,
            a_last_pts: None,
            a_last_dts: None,
            width: cfg.width,
            height: cfg.height,
            encoder_name,
            cleanup: UnfinishedOutputCleanup(Some(path.to_path_buf())),
        })
    }

    pub fn encoder_name(&self) -> &str {
        &self.encoder_name
    }

    pub fn write_video_yuv420(
        &mut self,
        y: &[u8],
        u: &[u8],
        v: &[u8],
        frame_index: i64,
    ) -> Result<(), MediaError> {
        let w = self.width as usize;
        let h = self.height as usize;
        let cw = self.width.div_ceil(2) as usize;
        let ch = self.height.div_ceil(2) as usize;
        let y_len = w.checked_mul(h).ok_or(MediaError::InvalidFrameBuffer)?;
        let uv_len = cw.checked_mul(ch).ok_or(MediaError::InvalidFrameBuffer)?;
        if y.len() < y_len || u.len() < uv_len || v.len() < uv_len {
            return Err(MediaError::InvalidFrameBuffer);
        }
        // Avoid av_frame_make_writable() copying 12+ MB of stale pixels when the encoder still
        // holds a refcount on the previous buffer: unref + fresh buffer allocation instead.
        unsafe {
            let ptr = self.v_frame.as_mut_ptr();
            if ffmpeg_next::ffi::av_frame_is_writable(ptr) == 0 {
                ffmpeg_next::ffi::av_frame_unref(ptr);
                self.v_frame.set_format(self.v_pix_fmt);
                self.v_frame.set_width(self.width);
                self.v_frame.set_height(self.height);
                let rc = ffmpeg_next::ffi::av_frame_get_buffer(ptr, 0);
                if rc < 0 {
                    return Err(MediaError::Ffmpeg(ffmpeg_next::Error::from(rc)));
                }
            }
        }
        copy_into_ff_plane(y, w, h, self.v_frame.stride(0), self.v_frame.data_mut(0))?;
        if self.v_pix_fmt == format::Pixel::NV12 {
            pack_uv_into_nv12(
                u,
                v,
                cw,
                ch,
                self.v_frame.stride(1),
                self.v_frame.data_mut(1),
            )?;
        } else {
            copy_into_ff_plane(u, cw, ch, self.v_frame.stride(1), self.v_frame.data_mut(1))?;
            copy_into_ff_plane(v, cw, ch, self.v_frame.stride(2), self.v_frame.data_mut(2))?;
        }
        self.v_frame.set_pts(Some(frame_index));

        self.v_encoder.send_frame(&self.v_frame)?;
        self.drain_video_packets()?;
        Ok(())
    }

    pub fn write_audio_interleaved(&mut self, samples_f32: &[f32]) -> Result<(), MediaError> {
        if !samples_f32.len().is_multiple_of(2) {
            return Err(MediaError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "interleaved stereo audio buffer must have an even length, got {}",
                    samples_f32.len()
                ),
            )));
        }
        self.a_pending_interleaved.extend_from_slice(samples_f32);
        let chunk_len = self.a_frame_size * 2;
        while self.a_pending_interleaved.len() - self.a_pending_offset >= chunk_len {
            let off = self.a_pending_offset;
            encode_audio_slice(
                &self.a_pending_interleaved[off..off + chunk_len],
                self.a_frame_size,
                &mut self.a_frame,
                &mut self.a_pkt,
                &mut self.a_encoder,
                &mut self.a_samples_written,
                &mut self.a_last_pts,
                &mut self.a_last_dts,
                self.a_stream_idx,
                self.a_enc_tb,
                self.a_ost_tb,
                &mut self.octx,
            )?;
            self.a_pending_offset += chunk_len;
        }
        if self.a_pending_offset >= self.a_pending_interleaved.len() {
            self.a_pending_interleaved.clear();
            self.a_pending_offset = 0;
        } else if self.a_pending_offset >= 16_384 {
            self.a_pending_interleaved
                .copy_within(self.a_pending_offset.., 0);
            let remaining = self.a_pending_interleaved.len() - self.a_pending_offset;
            self.a_pending_interleaved.truncate(remaining);
            self.a_pending_offset = 0;
        }
        Ok(())
    }

    fn drain_video_packets(&mut self) -> Result<(), MediaError> {
        let pkt = &mut self.v_pkt;
        loop {
            match self.v_encoder.receive_packet(pkt) {
                Ok(()) => {
                    if pkt.duration() <= 0 {
                        pkt.set_duration(1);
                    }
                    pkt.set_stream(self.v_stream_idx);
                    pkt.rescale_ts(self.v_enc_tb, self.v_ost_tb);
                    if let Some(dts) = pkt.dts() {
                        let dts = match self.v_last_dts {
                            Some(prev) if dts <= prev => prev.saturating_add(1),
                            _ => dts,
                        };
                        pkt.set_dts(Some(dts));
                        self.v_last_dts = Some(dts);
                        if let Some(pts) = pkt.pts()
                            && pts < dts
                        {
                            pkt.set_pts(Some(dts));
                        }
                    }
                    pkt.write_interleaved(&mut self.octx)?;
                }
                Err(ffmpeg_next::Error::Other { errno }) if errno == ffmpeg_next::error::EAGAIN => {
                    break;
                }
                Err(ffmpeg_next::Error::Eof) => break,
                Err(e) => return Err(MediaError::Ffmpeg(e)),
            }
        }
        Ok(())
    }

    fn drain_audio_packets(&mut self) -> Result<(), MediaError> {
        drain_audio_packets_inner(
            &mut self.a_encoder,
            &mut self.a_pkt,
            self.a_stream_idx,
            self.a_enc_tb,
            self.a_ost_tb,
            &mut self.a_last_pts,
            &mut self.a_last_dts,
            &mut self.octx,
        )
    }

    pub fn finish(mut self) -> Result<(), MediaError> {
        let rem = &self.a_pending_interleaved[self.a_pending_offset..];
        let rem_frames = rem.len() / 2;
        if rem_frames > 0 {
            let mut padded = Vec::with_capacity(self.a_frame_size * 2);
            padded.extend_from_slice(rem);
            padded.resize(self.a_frame_size * 2, 0.0);
            encode_audio_slice(
                &padded,
                self.a_frame_size,
                &mut self.a_frame,
                &mut self.a_pkt,
                &mut self.a_encoder,
                &mut self.a_samples_written,
                &mut self.a_last_pts,
                &mut self.a_last_dts,
                self.a_stream_idx,
                self.a_enc_tb,
                self.a_ost_tb,
                &mut self.octx,
            )?;
        }
        self.v_encoder.send_eof()?;
        self.drain_video_packets()?;
        self.a_encoder.send_eof()?;
        self.drain_audio_packets()?;
        self.octx.write_trailer()?;
        self.cleanup.0 = None;
        Ok(())
    }
}

fn fps_to_i32(fps: Rational) -> Result<(i32, i32), MediaError> {
    let num = i32::try_from(fps.num).map_err(|_| {
        MediaError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("export fps numerator out of i32 range: {}", fps.num),
        ))
    })?;
    let den = i32::try_from(fps.den).map_err(|_| {
        MediaError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("export fps denominator out of i32 range: {}", fps.den),
        ))
    })?;
    Ok((num, den))
}

#[allow(clippy::too_many_arguments)]
fn encode_audio_slice(
    interleaved: &[f32],
    samples: usize,
    a_frame: &mut frame::Audio,
    a_pkt: &mut Packet,
    a_encoder: &mut encoder::Audio,
    a_samples_written: &mut i64,
    a_last_pts: &mut Option<i64>,
    a_last_dts: &mut Option<i64>,
    a_stream_idx: usize,
    a_enc_tb: ffmpeg_next::Rational,
    a_ost_tb: ffmpeg_next::Rational,
    octx: &mut format::context::Output,
) -> Result<(), MediaError> {
    unsafe {
        let ptr = a_frame.as_mut_ptr();
        if ffmpeg_next::ffi::av_frame_is_writable(ptr) == 0 {
            ffmpeg_next::ffi::av_frame_unref(ptr);
            a_frame.set_format(format::Sample::F32(format::sample::Type::Planar));
            a_frame.set_channel_layout(ChannelLayout::STEREO);
            a_frame.set_samples(samples);
            let rc = ffmpeg_next::ffi::av_frame_get_buffer(ptr, 0);
            if rc < 0 {
                return Err(MediaError::Ffmpeg(ffmpeg_next::Error::from(rc)));
            }
        }
    }
    a_frame.set_rate(a_enc_tb.denominator() as u32);
    a_frame.set_pts(Some(*a_samples_written));
    *a_samples_written += samples as i64;

    // Single-pass stereo deinterleaving into planar f32 L/R planes.
    if a_frame.samples() < samples || interleaved.len() < samples * 2 {
        return Err(MediaError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "audio frame buffer too small",
        )));
    }
    unsafe {
        let ptr = a_frame.as_mut_ptr();
        let byte_len = samples.saturating_mul(std::mem::size_of::<f32>());
        let linesize0 = (*ptr).linesize[0].max(0) as usize;
        let data0 = (*ptr).data[0] as *mut f32;
        let data1 = (*ptr).data[1] as *mut f32;
        let addr0 = data0 as usize;
        let addr1 = data1 as usize;
        let overlaps =
            addr0 < addr1.saturating_add(byte_len) && addr1 < addr0.saturating_add(byte_len);
        if data0.is_null()
            || data1.is_null()
            || overlaps
            || !data0.is_aligned()
            || !data1.is_aligned()
            || (linesize0 > 0 && linesize0 < byte_len)
        {
            return Err(MediaError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid planar audio buffer layout",
            )));
        }
        let left = std::slice::from_raw_parts_mut(data0, samples);
        let right = std::slice::from_raw_parts_mut(data1, samples);
        for (i, lr) in interleaved
            .as_chunks::<2>()
            .0
            .iter()
            .take(samples)
            .enumerate()
        {
            left[i] = lr[0];
            right[i] = lr[1];
        }
    }

    a_encoder.send_frame(a_frame)?;
    drain_audio_packets_inner(
        a_encoder,
        a_pkt,
        a_stream_idx,
        a_enc_tb,
        a_ost_tb,
        a_last_pts,
        a_last_dts,
        octx,
    )
}

#[allow(clippy::too_many_arguments)]
fn drain_audio_packets_inner(
    a_encoder: &mut encoder::Audio,
    pkt: &mut Packet,
    a_stream_idx: usize,
    a_enc_tb: ffmpeg_next::Rational,
    a_ost_tb: ffmpeg_next::Rational,
    last_pts: &mut Option<i64>,
    last_dts: &mut Option<i64>,
    octx: &mut format::context::Output,
) -> Result<(), MediaError> {
    loop {
        match a_encoder.receive_packet(pkt) {
            Ok(()) => {
                pkt.set_stream(a_stream_idx);
                pkt.rescale_ts(a_enc_tb, a_ost_tb);
                if let Some(dts) = pkt.dts() {
                    let dts = match *last_dts {
                        Some(prev) if dts <= prev => prev.saturating_add(1),
                        _ => dts,
                    };
                    pkt.set_dts(Some(dts));
                    *last_dts = Some(dts);
                }
                if let Some(pts) = pkt.pts() {
                    let mut pts = match *last_pts {
                        Some(prev) if pts <= prev => prev.saturating_add(1),
                        _ => pts,
                    };
                    if let Some(dts) = pkt.dts()
                        && pts < dts
                    {
                        pts = dts;
                    }
                    pkt.set_pts(Some(pts));
                    *last_pts = Some(pts);
                }
                if pkt.duration() <= 0 {
                    pkt.set_duration(1);
                }
                pkt.write_interleaved(octx)?;
            }
            Err(ffmpeg_next::Error::Other { errno }) if errno == ffmpeg_next::error::EAGAIN => {
                break;
            }
            Err(ffmpeg_next::Error::Eof) => break,
            Err(e) => return Err(MediaError::Ffmpeg(e)),
        }
    }
    Ok(())
}

fn copy_into_ff_plane(
    src: &[u8],
    row_bytes: usize,
    rows: usize,
    dst_stride: usize,
    dst: &mut [u8],
) -> Result<(), MediaError> {
    let total = row_bytes
        .checked_mul(rows)
        .ok_or(MediaError::InvalidFrameBuffer)?;
    if dst_stride == row_bytes && src.len() >= total && dst.len() >= total {
        dst[..total].copy_from_slice(&src[..total]);
        return Ok(());
    }
    for r in 0..rows {
        let s0 = r
            .checked_mul(row_bytes)
            .ok_or(MediaError::InvalidFrameBuffer)?;
        let s1 = s0
            .checked_add(row_bytes)
            .ok_or(MediaError::InvalidFrameBuffer)?;
        let d0 = r
            .checked_mul(dst_stride)
            .ok_or(MediaError::InvalidFrameBuffer)?;
        let d1 = d0
            .checked_add(row_bytes)
            .ok_or(MediaError::InvalidFrameBuffer)?;
        if s1 > src.len() || d1 > dst.len() {
            return Err(MediaError::InvalidFrameBuffer);
        }
        dst[d0..d1].copy_from_slice(&src[s0..s1]);
    }
    Ok(())
}

fn pack_uv_into_nv12(
    u: &[u8],
    v: &[u8],
    cw: usize,
    ch: usize,
    dst_stride: usize,
    dst: &mut [u8],
) -> Result<(), MediaError> {
    let dst_row_bytes = cw.checked_mul(2).ok_or(MediaError::InvalidFrameBuffer)?;
    for r in 0..ch {
        let s0 = r.checked_mul(cw).ok_or(MediaError::InvalidFrameBuffer)?;
        let s1 = s0.checked_add(cw).ok_or(MediaError::InvalidFrameBuffer)?;
        let d0 = r
            .checked_mul(dst_stride)
            .ok_or(MediaError::InvalidFrameBuffer)?;
        let d1 = d0
            .checked_add(dst_row_bytes)
            .ok_or(MediaError::InvalidFrameBuffer)?;
        if s1 > u.len() || s1 > v.len() || d1 > dst.len() {
            return Err(MediaError::InvalidFrameBuffer);
        }
        let u_row = &u[s0..s1];
        let v_row = &v[s0..s1];
        let dst_row = &mut dst[d0..d1];
        for (pair, (&ub, &vb)) in dst_row
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(u_row.iter().zip(v_row.iter()))
        {
            pair[0] = ub;
            pair[1] = vb;
        }
    }
    Ok(())
}

fn candidate_pixel_formats(codec: &ffmpeg_next::Codec, name: &str) -> Vec<format::Pixel> {
    let hw_prefers_nv12 = matches!(
        name,
        "h264_mf" | "h264_qsv" | "h264_videotoolbox" | "h264_nvenc" | "h264_vaapi"
    );
    let order = if hw_prefers_nv12 {
        [format::Pixel::NV12, format::Pixel::YUV420P]
    } else {
        [format::Pixel::YUV420P, format::Pixel::NV12]
    };

    if let Ok(v) = codec.video()
        && let Some(formats) = v.formats()
    {
        let supported: Vec<format::Pixel> = formats.collect();
        let filtered: Vec<format::Pixel> = order
            .iter()
            .copied()
            .filter(|f| supported.contains(f))
            .collect();
        if !filtered.is_empty() {
            return filtered;
        }
        // Codecs like h264_vaapi may advertise only hardware surface formats (e.g. VAAPI)
        // when opened without a hw_frames_ctx; still allow NV12/YUV420P fallback or fail fast.
        if name == "h264_vaapi" && !supported.is_empty() {
            return Vec::new();
        }
    }
    order.to_vec()
}

fn open_video_encoder(
    cfg: &ExportCodecConfig,
    global_header: bool,
) -> Result<(ffmpeg_next::Codec, encoder::Video, format::Pixel, String), MediaError> {
    let mut last_err = None;
    for name in &cfg.encoder_preference {
        let Some(c) = encoder::find_by_name(name) else {
            continue;
        };
        let pix_candidates = candidate_pixel_formats(&c, name);
        for pix_fmt in pix_candidates {
            let ctx = codec::context::Context::new_with_codec(c);
            let Ok(mut enc) = ctx.encoder().video() else {
                continue;
            };
            enc.set_width(cfg.width);
            enc.set_height(cfg.height);
            enc.set_format(pix_fmt);
            let (fps_num, fps_den) = fps_to_i32(cfg.fps)?;
            let fps_rat = ffmpeg_next::Rational(fps_num, fps_den);
            enc.set_frame_rate(Some(fps_rat));
            enc.set_time_base(ffmpeg_next::Rational(fps_den, fps_num));
            enc.set_gop((cfg.fps.as_f64().round() as u32).max(1) * 2);
            enc.set_colorspace(color::Space::BT709);
            enc.set_color_range(color::Range::MPEG);
            enc.set_color_primaries(color::Primaries::BT709);
            enc.set_color_transfer_characteristic(color::TransferCharacteristic::BT709);
            if let Some(kbps) = cfg.bitrate_kbps {
                enc.set_bit_rate((kbps as usize) * 1000);
            } else if matches!(name.as_str(), "h264_nvenc" | "h264_qsv") {
                enc.set_bit_rate(0);
            } else if name != "libx264" {
                enc.set_bit_rate(recommended_bitrate_bps(cfg.width, cfg.height, cfg.fps));
            }
            if global_header {
                enc.set_flags(codec::Flags::GLOBAL_HEADER);
            }

            let mut opts = Dictionary::new();
            match name.as_str() {
                "libx264" => {
                    opts.set("preset", &cfg.preset);
                    if cfg.bitrate_kbps.is_none() {
                        opts.set("crf", &cfg.crf.to_string());
                    }
                    if matches!(
                        cfg.preset.as_str(),
                        "ultrafast" | "superfast" | "veryfast" | "faster"
                    ) {
                        opts.set(
                            "x264-params",
                            "rc-lookahead=10:me=hex:subme=4:trellis=0:slices=4",
                        );
                    } else {
                        opts.set("x264-params", "rc-lookahead=16");
                    }
                }
                "h264_nvenc" => {
                    opts.set("preset", "p4");
                    if cfg.bitrate_kbps.is_none() {
                        opts.set("rc", "vbr");
                        opts.set("cq", &cfg.crf.to_string());
                    }
                }
                "h264_qsv" => {
                    opts.set("preset", "medium");
                    if cfg.bitrate_kbps.is_none() {
                        opts.set("global_quality", &cfg.crf.to_string());
                    }
                }
                "h264_mf" if cfg.bitrate_kbps.is_none() => {
                    // Map CRF (0..51) -> MF quality (100..1)
                    let mf_q = (100i32 - (cfg.crf as i32) * 2).clamp(20, 95);
                    opts.set("rate_control", "quality");
                    opts.set("quality", &mf_q.to_string());
                }
                _ => {}
            }

            match enc.open_with(opts) {
                Ok(opened) => return Ok((c, opened, pix_fmt, name.clone())),
                Err(e) => {
                    tracing::debug!("encoder candidate {name} ({pix_fmt:?}) failed to open: {e}");
                    last_err = Some(e);
                }
            }
        }
    }
    Err(last_err
        .map(MediaError::Ffmpeg)
        .unwrap_or(MediaError::NoEncoder))
}

use crate::probe::MediaError;
use ffmpeg_next::{ChannelLayout, codec, format, frame, software};
use kadr_core::Time;
use std::path::Path;

fn resolve_channel_layout(layout: ChannelLayout, channels: u16) -> ChannelLayout {
    if !layout.is_empty() && layout.channels() > 0 {
        layout
    } else {
        ChannelLayout::default(channels.max(1) as i32)
    }
}

/// Streams resampled interleaved stereo `f32` chunks at `target_rate` to `on_chunk` without
/// buffering the entire audio file in RAM. Prepends leading silence when the audio stream starts
/// after the container origin so full-stream reads and waveforms align with `StreamingAudioDecoder`.
/// Like [`decode_audio_streaming`], but stops reading packets and draining frames early
/// as soon as `on_chunk` returns `false`.
pub fn decode_audio_streaming_cancellable<F>(
    path: &Path,
    stream_index: usize,
    target_rate: u32,
    mut on_chunk: F,
) -> Result<(), MediaError>
where
    F: FnMut(&[f32]) -> bool,
{
    let keep_going = std::cell::Cell::new(true);
    let mut wrapped = |chunk: &[f32]| {
        if keep_going.get() {
            keep_going.set(on_chunk(chunk));
        }
    };
    crate::init();
    let mut ictx = format::input(path)?;
    let origin = crate::ts::resolve_container_origin(path, &ictx, stream_index);
    let stream = ictx
        .stream(stream_index)
        .ok_or(MediaError::InvalidStream(stream_index))?;
    let time_base = stream.time_base();
    let mut decoder = codec::context::Context::from_parameters(stream.parameters())?
        .decoder()
        .audio()?;
    crate::pts_index::discard_other_streams(&mut ictx, stream_index);

    let in_layout = resolve_channel_layout(decoder.channel_layout(), decoder.channels());
    let in_rate = decoder.rate().max(1);

    let mut resampler = software::resampling::Context::get(
        decoder.format(),
        in_layout,
        in_rate,
        format::Sample::F32(format::sample::Type::Packed),
        ChannelLayout::STEREO,
        target_rate,
    )?;

    let mut in_frame = frame::Audio::empty();
    let mut dst_cap: usize = 0;
    let mut dst_frame = frame::Audio::empty();
    let mut passthrough_buf: Vec<f32> = Vec::new();
    let mut pkt = ffmpeg_next::Packet::empty();
    let mut leading_synced = false;
    let mut leading_skip_frames: usize = 0;
    let mut last_pkt_ts: Option<i64> = None;

    while crate::read_packet(&mut ictx, &mut pkt).is_ok() {
        if pkt.stream() != stream_index {
            continue;
        }
        last_pkt_ts = pkt.pts().or_else(|| pkt.dts());
        match decoder.send_packet(&pkt) {
            Ok(()) => {}
            Err(ffmpeg_next::Error::Other { errno }) if errno == ffmpeg_next::error::EAGAIN => {
                drain_audio_frames(
                    &mut decoder,
                    &mut resampler,
                    &mut in_frame,
                    &mut dst_frame,
                    &mut dst_cap,
                    &mut passthrough_buf,
                    in_layout,
                    in_rate,
                    target_rate,
                    ChannelLayout::STEREO,
                    2,
                    time_base,
                    origin,
                    &mut leading_synced,
                    &mut leading_skip_frames,
                    last_pkt_ts,
                    &mut wrapped,
                );
                if !keep_going.get() {
                    return Ok(());
                }
                if decoder.send_packet(&pkt).is_err() {
                    continue;
                }
            }
            Err(_) => continue,
        }
        drain_audio_frames(
            &mut decoder,
            &mut resampler,
            &mut in_frame,
            &mut dst_frame,
            &mut dst_cap,
            &mut passthrough_buf,
            in_layout,
            in_rate,
            target_rate,
            ChannelLayout::STEREO,
            2,
            time_base,
            origin,
            &mut leading_synced,
            &mut leading_skip_frames,
            last_pkt_ts,
            &mut wrapped,
        );
        if !keep_going.get() {
            return Ok(());
        }
    }

    if !keep_going.get() {
        return Ok(());
    }

    let _ = decoder.send_eof();
    drain_audio_frames(
        &mut decoder,
        &mut resampler,
        &mut in_frame,
        &mut dst_frame,
        &mut dst_cap,
        &mut passthrough_buf,
        in_layout,
        in_rate,
        target_rate,
        ChannelLayout::STEREO,
        2,
        time_base,
        origin,
        &mut leading_synced,
        &mut leading_skip_frames,
        last_pkt_ts,
        &mut wrapped,
    );

    if keep_going.get() {
        flush_resampler_into(
            &mut resampler,
            &mut dst_frame,
            ChannelLayout::STEREO,
            2,
            target_rate,
            Some(&mut leading_skip_frames),
            &mut wrapped,
        );
    }

    Ok(())
}

pub fn decode_audio_streaming<F>(
    path: &Path,
    stream_index: usize,
    target_rate: u32,
    mut on_chunk: F,
) -> Result<(), MediaError>
where
    F: FnMut(&[f32]),
{
    decode_audio_streaming_cancellable(path, stream_index, target_rate, |chunk| {
        on_chunk(chunk);
        true
    })
}

/// Streams mono `f32` samples at the stream's native sample rate (no frequency resampling)
/// for fast waveform peak extraction. Passes `(native_rate, mono_samples)` to `on_chunk`.
pub(crate) fn decode_audio_mono_native_streaming_cancellable<F>(
    path: &Path,
    stream_index: usize,
    cancel: &std::sync::atomic::AtomicBool,
    mut on_chunk: F,
) -> Result<(), MediaError>
where
    F: FnMut(u32, &[f32]),
{
    if cancel.load(std::sync::atomic::Ordering::Acquire) {
        return Err(MediaError::Cancelled);
    }
    crate::init();
    let mut ictx = format::input(path)?;
    let origin = crate::ts::resolve_container_origin(path, &ictx, stream_index);
    let stream = ictx
        .stream(stream_index)
        .ok_or(MediaError::InvalidStream(stream_index))?;
    let time_base = stream.time_base();
    let mut decoder = codec::context::Context::from_parameters(stream.parameters())?
        .decoder()
        .audio()?;
    crate::pts_index::discard_other_streams(&mut ictx, stream_index);

    let in_layout = resolve_channel_layout(decoder.channel_layout(), decoder.channels());
    let native_rate = decoder.rate().max(1);

    let mut resampler = software::resampling::Context::get(
        decoder.format(),
        in_layout,
        native_rate,
        format::Sample::F32(format::sample::Type::Packed),
        ChannelLayout::MONO,
        native_rate,
    )?;

    let mut in_frame = frame::Audio::empty();
    let mut dst_cap: usize = 0;
    let mut dst_frame = frame::Audio::empty();
    let mut passthrough_buf: Vec<f32> = Vec::new();
    let mut pkt = ffmpeg_next::Packet::empty();
    let mut leading_synced = false;
    let mut leading_skip_frames: usize = 0;
    let mut last_pkt_ts: Option<i64> = None;
    let mut emit = |samples: &[f32]| on_chunk(native_rate, samples);

    while crate::read_packet(&mut ictx, &mut pkt).is_ok() {
        if cancel.load(std::sync::atomic::Ordering::Acquire) {
            return Err(MediaError::Cancelled);
        }
        if pkt.stream() != stream_index {
            continue;
        }
        last_pkt_ts = pkt.pts().or_else(|| pkt.dts());
        match decoder.send_packet(&pkt) {
            Ok(()) => {}
            Err(ffmpeg_next::Error::Other { errno }) if errno == ffmpeg_next::error::EAGAIN => {
                drain_audio_frames(
                    &mut decoder,
                    &mut resampler,
                    &mut in_frame,
                    &mut dst_frame,
                    &mut dst_cap,
                    &mut passthrough_buf,
                    in_layout,
                    native_rate,
                    native_rate,
                    ChannelLayout::MONO,
                    1,
                    time_base,
                    origin,
                    &mut leading_synced,
                    &mut leading_skip_frames,
                    last_pkt_ts,
                    &mut emit,
                );
                if decoder.send_packet(&pkt).is_err() {
                    continue;
                }
            }
            Err(_) => continue,
        }
        drain_audio_frames(
            &mut decoder,
            &mut resampler,
            &mut in_frame,
            &mut dst_frame,
            &mut dst_cap,
            &mut passthrough_buf,
            in_layout,
            native_rate,
            native_rate,
            ChannelLayout::MONO,
            1,
            time_base,
            origin,
            &mut leading_synced,
            &mut leading_skip_frames,
            last_pkt_ts,
            &mut emit,
        );
    }

    let _ = decoder.send_eof();
    drain_audio_frames(
        &mut decoder,
        &mut resampler,
        &mut in_frame,
        &mut dst_frame,
        &mut dst_cap,
        &mut passthrough_buf,
        in_layout,
        native_rate,
        native_rate,
        ChannelLayout::MONO,
        1,
        time_base,
        origin,
        &mut leading_synced,
        &mut leading_skip_frames,
        last_pkt_ts,
        &mut emit,
    );

    flush_resampler_into(
        &mut resampler,
        &mut dst_frame,
        ChannelLayout::MONO,
        1,
        native_rate,
        Some(&mut leading_skip_frames),
        &mut emit,
    );

    Ok(())
}

/// Decodes and resamples an entire audio stream to interleaved stereo `f32` at `target_rate`.
pub fn decode_audio_full(
    path: &Path,
    stream_index: usize,
    target_rate: u32,
) -> Result<Vec<f32>, MediaError> {
    let mut out = Vec::new();
    decode_audio_streaming(path, stream_index, target_rate, |chunk| {
        out.extend_from_slice(chunk);
    })?;
    out.shrink_to_fit();
    Ok(out)
}

/// Decodes and resamples an entire audio stream to compact interleaved stereo `i16` at
/// `target_rate` (half the RAM of `f32` for preview playback).
pub fn decode_audio_full_i16(
    path: &Path,
    stream_index: usize,
    target_rate: u32,
) -> Result<Vec<i16>, MediaError> {
    let mut out = Vec::new();
    decode_audio_streaming(path, stream_index, target_rate, |chunk| {
        out.reserve(chunk.len());
        for &s in chunk {
            let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            out.push(v);
        }
    })?;
    out.shrink_to_fit();
    Ok(out)
}

fn flush_resampler_into<F>(
    resampler: &mut software::resampling::Context,
    flush_frame: &mut frame::Audio,
    out_layout: ChannelLayout,
    out_channels: usize,
    out_rate: u32,
    mut leading_skip_frames: Option<&mut usize>,
    on_chunk: &mut F,
) where
    F: FnMut(&[f32]),
{
    const MAX_FLUSH_ITERS: usize = 64;
    for _ in 0..MAX_FLUSH_ITERS {
        unsafe {
            ffmpeg_next::ffi::av_frame_unref(flush_frame.as_mut_ptr());
        }
        flush_frame.set_format(format::Sample::F32(format::sample::Type::Packed));
        flush_frame.set_channel_layout(out_layout);
        flush_frame.set_rate(out_rate);
        match resampler.flush(flush_frame) {
            Ok(Some(_)) => {
                let n = flush_frame.samples();
                if n == 0 {
                    break;
                }
                let skip = match leading_skip_frames.as_deref_mut() {
                    Some(rem) => {
                        let s = (*rem).min(n);
                        *rem -= s;
                        s
                    }
                    None => 0,
                };
                if n > skip {
                    let plane = flush_frame.plane::<f32>(0);
                    let end = (n * out_channels).min(plane.len());
                    let start = (skip * out_channels).min(end);
                    on_chunk(&plane[start..end]);
                }
            }
            Ok(None) => {
                let n = flush_frame.samples();
                if n > 0 {
                    let skip = match leading_skip_frames.as_deref_mut() {
                        Some(rem) => {
                            let s = (*rem).min(n);
                            *rem -= s;
                            s
                        }
                        None => 0,
                    };
                    if n > skip {
                        let plane = flush_frame.plane::<f32>(0);
                        let end = (n * out_channels).min(plane.len());
                        let start = (skip * out_channels).min(end);
                        on_chunk(&plane[start..end]);
                    }
                }
                break;
            }
            Err(_) => break,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn try_emit_f32_passthrough<F>(
    in_frame: &frame::Audio,
    frame_fmt: format::Sample,
    frame_rate: u32,
    target_rate: u32,
    out_channels: usize,
    leading_skip_frames: Option<&mut usize>,
    scratch: &mut Vec<f32>,
    on_chunk: &mut F,
) -> bool
where
    F: FnMut(&[f32]),
{
    if frame_rate != target_rate {
        return false;
    }
    let sample_type = match frame_fmt {
        format::Sample::F32(t) => t,
        _ => return false,
    };
    let n = in_frame.samples();
    let in_ch = in_frame.channels() as usize;
    if n == 0 {
        return true;
    }
    let skip = match leading_skip_frames {
        Some(ref rem) => (**rem).min(n),
        None => 0,
    };
    let emit_frames = n - skip;
    match (sample_type, in_ch, out_channels) {
        (format::sample::Type::Packed, 2, 2) | (format::sample::Type::Packed, 1, 1) => {
            let plane = in_frame.plane::<f32>(0);
            if plane.len() < n * out_channels {
                return false;
            }
            if emit_frames > 0 {
                on_chunk(&plane[skip * out_channels..n * out_channels]);
            }
        }
        (format::sample::Type::Planar, 1, 1) => {
            let plane = in_frame.plane::<f32>(0);
            if plane.len() < n {
                return false;
            }
            if emit_frames > 0 {
                on_chunk(&plane[skip..n]);
            }
        }
        (format::sample::Type::Planar, 2, 2) => {
            if in_frame.planes() < 2 {
                return false;
            }
            let left = in_frame.plane::<f32>(0);
            let right = in_frame.plane::<f32>(1);
            if left.len() < n || right.len() < n {
                return false;
            }
            if emit_frames > 0 {
                scratch.clear();
                scratch.reserve(emit_frames * 2);
                for (&l, &r) in left[skip..n].iter().zip(&right[skip..n]) {
                    scratch.push(l);
                    scratch.push(r);
                }
                on_chunk(scratch);
            }
        }
        (format::sample::Type::Packed, 1, 2) | (format::sample::Type::Planar, 1, 2) => {
            let mono = in_frame.plane::<f32>(0);
            if mono.len() < n {
                return false;
            }
            if emit_frames > 0 {
                scratch.clear();
                scratch.reserve(emit_frames * 2);
                for &m in &mono[skip..n] {
                    scratch.push(m);
                    scratch.push(m);
                }
                on_chunk(scratch);
            }
        }
        (format::sample::Type::Packed, 2, 1) => {
            let plane = in_frame.plane::<f32>(0);
            if plane.len() < n * 2 {
                return false;
            }
            if emit_frames > 0 {
                scratch.clear();
                scratch.reserve(emit_frames);
                for lr in plane[skip * 2..n * 2].as_chunks::<2>().0 {
                    scratch.push(0.5 * (lr[0] + lr[1]));
                }
                on_chunk(scratch);
            }
        }
        (format::sample::Type::Planar, 2, 1) => {
            if in_frame.planes() < 2 {
                return false;
            }
            let left = in_frame.plane::<f32>(0);
            let right = in_frame.plane::<f32>(1);
            if left.len() < n || right.len() < n {
                return false;
            }
            if emit_frames > 0 {
                scratch.clear();
                scratch.reserve(emit_frames);
                for (&l, &r) in left[skip..n].iter().zip(&right[skip..n]) {
                    scratch.push(0.5 * (l + r));
                }
                on_chunk(scratch);
            }
        }
        _ => return false,
    }
    if let Some(rem) = leading_skip_frames {
        *rem -= skip;
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn drain_audio_frames<F>(
    decoder: &mut codec::decoder::Audio,
    resampler: &mut software::resampling::Context,
    in_frame: &mut frame::Audio,
    dst_frame: &mut frame::Audio,
    dst_cap: &mut usize,
    passthrough_buf: &mut Vec<f32>,
    fallback_layout: ChannelLayout,
    in_rate: u32,
    target_rate: u32,
    out_layout: ChannelLayout,
    out_channels: usize,
    time_base: ffmpeg_next::Rational,
    origin: Time,
    leading_synced: &mut bool,
    leading_skip_frames: &mut usize,
    last_pkt_ts: Option<i64>,
    on_chunk: &mut F,
) where
    F: FnMut(&[f32]),
{
    while decoder.receive_frame(in_frame).is_ok() {
        if !*leading_synced {
            *leading_synced = true;
            if let Some(raw_pts) = in_frame
                .timestamp()
                .or_else(|| in_frame.pts())
                .or(last_pkt_ts)
            {
                let rel = Time(
                    crate::ts::ff_ts_to_time(raw_pts, time_base)
                        .0
                        .saturating_sub(origin.0),
                );
                if rel.0 > 0 {
                    // Cap leading silence pad to 60s to protect against corrupt metadata spikes.
                    let pad_frames = ((rel.as_secs_f64() * target_rate as f64).round() as usize)
                        .min(target_rate as usize * 60);
                    if pad_frames > 0 {
                        let zeros = [0.0_f32; 4096];
                        let mut rem_samples = pad_frames.saturating_mul(out_channels);
                        while rem_samples > 0 {
                            let n = rem_samples.min(zeros.len());
                            on_chunk(&zeros[..n]);
                            rem_samples -= n;
                        }
                    }
                } else if rel.0 < 0 {
                    // Drop leading AAC priming / edit-list samples before origin (capped to 60s).
                    let skip_frames = ((-rel.as_secs_f64() * target_rate as f64).round().max(0.0)
                        as usize)
                        .min(target_rate as usize * 60);
                    *leading_skip_frames = skip_frames;
                }
            }
        }
        let frame_layout =
            if !in_frame.channel_layout().is_empty() && in_frame.channel_layout().channels() > 0 {
                in_frame.channel_layout()
            } else if in_frame.channels() as i32 == fallback_layout.channels() {
                fallback_layout
            } else {
                ChannelLayout::default(in_frame.channels().max(1) as i32)
            };
        if in_frame.channel_layout() != frame_layout {
            in_frame.set_channel_layout(frame_layout);
        }
        let frame_rate = if in_frame.rate() > 0 {
            in_frame.rate()
        } else {
            in_frame.set_rate(in_rate);
            in_rate
        };
        let frame_fmt = in_frame.format();
        if (resampler.input().format != frame_fmt
            || resampler.input().channel_layout != frame_layout
            || resampler.input().rate != frame_rate)
            && let Ok(r) = software::resampling::Context::get(
                frame_fmt,
                frame_layout,
                frame_rate,
                format::Sample::F32(format::sample::Type::Packed),
                out_layout,
                target_rate,
            )
        {
            flush_resampler_into(
                resampler,
                dst_frame,
                out_layout,
                out_channels,
                target_rate,
                Some(leading_skip_frames),
                on_chunk,
            );
            *dst_cap = 0;
            *resampler = r;
        }
        if try_emit_f32_passthrough(
            in_frame,
            frame_fmt,
            frame_rate,
            target_rate,
            out_channels,
            Some(leading_skip_frames),
            passthrough_buf,
            on_chunk,
        ) {
            continue;
        }
        let est_samples =
            ((in_frame.samples() as u64 * target_rate as u64) / frame_rate as u64 + 128) as usize;
        if *dst_cap < est_samples {
            *dst_frame = frame::Audio::new(
                format::Sample::F32(format::sample::Type::Packed),
                est_samples,
                out_layout,
            );
            *dst_cap = est_samples;
        } else {
            let rc = unsafe { ffmpeg_next::ffi::av_frame_make_writable(dst_frame.as_mut_ptr()) };
            if rc < 0 {
                tracing::warn!("av_frame_make_writable failed in drain_audio_frames: {rc}");
                *dst_frame = frame::Audio::new(
                    format::Sample::F32(format::sample::Type::Packed),
                    est_samples,
                    out_layout,
                );
                *dst_cap = est_samples;
            } else {
                dst_frame.set_samples(*dst_cap);
            }
        }
        dst_frame.set_rate(target_rate);
        match resampler.run(in_frame, dst_frame) {
            Ok(_) => {
                let n = dst_frame.samples();
                if n > 0 {
                    let skip = (*leading_skip_frames).min(n);
                    *leading_skip_frames -= skip;
                    if n > skip {
                        let plane = dst_frame.plane::<f32>(0);
                        let end = (n * out_channels).min(plane.len());
                        let start = (skip * out_channels).min(end);
                        on_chunk(&plane[start..end]);
                    }
                }
            }
            Err(e) => {
                tracing::warn!("audio resampler.run failed: {e}");
            }
        }
    }
}

/// Slices `[start, start + duration)` out of decoded stereo `f32` samples at `sample_rate`,
/// padding with zeros outside the source bounds.
pub fn slice_stereo_range(pcm: &[f32], sample_rate: u32, start: Time, duration: Time) -> Vec<f32> {
    let start_frame = ((start.as_secs_f64() * sample_rate as f64).round() as i64).max(0) as usize;
    let total_frames =
        ((duration.as_secs_f64() * sample_rate as f64).round() as i64).max(0) as usize;
    let mut out = vec![0.0_f32; total_frames * 2];
    let available_frames = pcm.len() / 2;
    if start_frame < available_frames {
        let copy_frames = total_frames.min(available_frames - start_frame);
        let src_start = start_frame * 2;
        out[..copy_frames * 2].copy_from_slice(&pcm[src_start..src_start + copy_frames * 2]);
    }
    out
}

/// Constant-memory streaming audio decoder with a small sliding stereo `f32` window (~0.5–2 s).
/// Supports sequential forward streaming (export) and seeking with preroll (chunked playback LRU).
pub struct StreamingAudioDecoder {
    ictx: format::context::Input,
    stream_index: usize,
    time_base: ffmpeg_next::Rational,
    decoder: codec::decoder::Audio,
    in_format: format::Sample,
    in_layout: ChannelLayout,
    in_rate: u32,
    target_rate: u32,
    resampler: software::resampling::Context,
    in_frame: frame::Audio,
    dst_frame: frame::Audio,
    dst_cap: usize,
    pkt: ffmpeg_next::Packet,
    passthrough_buf: Vec<f32>,
    /// Interleaved stereo `f32` samples starting at `buf_start_frame` (in `target_rate` frames).
    buf: Vec<f32>,
    buf_offset: usize,
    buf_start_frame: i64,
    /// Earliest frame covered by the current sequential read (including leading silence before a
    /// positive stream start PTS), so `read_frames` does not repeatedly call `seek_before`.
    covered_from_frame: i64,
    /// Fallback timestamp (`pts` or `dts`) from the most recent packet fed to the decoder.
    last_pkt_ts: Option<i64>,
    /// Container PTS origin subtracted so audio frame 0 aligns with normalized video PTS 0.
    pts_offset: Time,
    pts_synced: bool,
    eof: bool,
}

impl StreamingAudioDecoder {
    pub fn open(path: &Path, stream_index: usize, target_rate: u32) -> Result<Self, MediaError> {
        crate::init();
        let mut ictx = format::input(path)?;
        let pts_offset = crate::ts::resolve_container_origin(path, &ictx, stream_index);
        let stream = ictx
            .stream(stream_index)
            .ok_or(MediaError::InvalidStream(stream_index))?;
        let time_base = stream.time_base();
        let decoder = codec::context::Context::from_parameters(stream.parameters())?
            .decoder()
            .audio()?;
        crate::pts_index::discard_other_streams(&mut ictx, stream_index);
        let in_format = decoder.format();
        let in_layout = resolve_channel_layout(decoder.channel_layout(), decoder.channels());
        let in_rate = decoder.rate().max(1);
        let resampler = software::resampling::Context::get(
            in_format,
            in_layout,
            in_rate,
            format::Sample::F32(format::sample::Type::Packed),
            ChannelLayout::STEREO,
            target_rate,
        )?;

        Ok(Self {
            ictx,
            stream_index,
            time_base,
            decoder,
            in_format,
            in_layout,
            in_rate,
            target_rate,
            resampler,
            in_frame: frame::Audio::empty(),
            dst_frame: frame::Audio::empty(),
            dst_cap: 0,
            pkt: ffmpeg_next::Packet::empty(),
            passthrough_buf: Vec::new(),
            buf: Vec::new(),
            buf_offset: 0,
            buf_start_frame: 0,
            covered_from_frame: 0,
            last_pkt_ts: None,
            pts_offset,
            pts_synced: false, // sync from first decoded frame PTS (handles priming & non-zero start)
            eof: false,
        })
    }

    #[inline]
    fn buffered_frames(&self) -> i64 {
        ((self.buf.len().saturating_sub(self.buf_offset)) / 2) as i64
    }

    #[inline]
    fn buf_end_frame(&self) -> i64 {
        self.buf_start_frame + self.buffered_frames()
    }

    fn seek_before(&mut self, target_frame: u64) {
        let target_us = ((target_frame as f64 / self.target_rate as f64) * 1_000_000.0) as i64;
        // Seek ~200 ms early so codec preroll / frame priming settles before target_frame.
        let rel_seek_us = target_us.saturating_sub(200_000).max(0);
        let container_seek_us = rel_seek_us.saturating_add(self.pts_offset.to_micros());
        crate::seek_with_fallback(&mut self.ictx, container_seek_us);
        self.decoder.flush();
        if let Ok(r) = software::resampling::Context::get(
            self.in_format,
            self.in_layout,
            self.in_rate,
            format::Sample::F32(format::sample::Type::Packed),
            ChannelLayout::STEREO,
            self.target_rate,
        ) {
            self.resampler = r;
        }
        self.buf.clear();
        self.buf_offset = 0;
        let seek_frame =
            ((rel_seek_us as f64 / 1_000_000.0) * self.target_rate as f64).round() as i64;
        self.buf_start_frame = seek_frame;
        self.covered_from_frame = if rel_seek_us == 0 {
            0
        } else {
            target_frame as i64
        };
        self.last_pkt_ts = None;
        self.pts_synced = false;
        self.eof = false;
    }

    fn decode_one_packet(&mut self) -> bool {
        if self.eof {
            return false;
        }
        loop {
            match crate::read_packet(&mut self.ictx, &mut self.pkt) {
                Ok(()) => {
                    if self.pkt.stream() != self.stream_index {
                        continue;
                    }
                    self.last_pkt_ts = self.pkt.pts().or_else(|| self.pkt.dts());
                    match self.decoder.send_packet(&self.pkt) {
                        Ok(()) => {}
                        Err(ffmpeg_next::Error::Other { errno })
                            if errno == ffmpeg_next::error::EAGAIN =>
                        {
                            self.drain_into_buf();
                            if self.decoder.send_packet(&self.pkt).is_err() {
                                continue;
                            }
                        }
                        Err(_) => continue,
                    }
                    self.drain_into_buf();
                    return true;
                }
                Err(_) => {
                    self.eof = true;
                    let _ = self.decoder.send_eof();
                    self.drain_into_buf();
                    let buf = &mut self.buf;
                    flush_resampler_into(
                        &mut self.resampler,
                        &mut self.dst_frame,
                        ChannelLayout::STEREO,
                        2,
                        self.target_rate,
                        None,
                        &mut |chunk| buf.extend_from_slice(chunk),
                    );
                    self.dst_cap = 0;
                    if self.pts_synced && self.buf_start_frame < 0 {
                        self.trim_before(0);
                    }
                    return false;
                }
            }
        }
    }

    fn drain_into_buf(&mut self) {
        while self.decoder.receive_frame(&mut self.in_frame).is_ok() {
            if !self.pts_synced {
                let raw_pts = self
                    .in_frame
                    .timestamp()
                    .or_else(|| self.in_frame.pts())
                    .or(self.last_pkt_ts);
                if let Some(raw_pts) = raw_pts {
                    let t = Time(
                        crate::ts::ff_ts_to_time(raw_pts, self.time_base)
                            .0
                            .saturating_sub(self.pts_offset.0),
                    );
                    let frame_pos = (t.as_secs_f64() * self.target_rate as f64).round() as i64;
                    self.buf_start_frame = frame_pos;
                    self.covered_from_frame = self.covered_from_frame.min(frame_pos.max(0));
                } else {
                    // AV_NOPTS_VALUE: keep the initialized/post-seek buf_start_frame instead of
                    // overwriting it with 0.
                    self.covered_from_frame =
                        self.covered_from_frame.min(self.buf_start_frame.max(0));
                }
                self.pts_synced = true;
            }
            let frame_layout = if !self.in_frame.channel_layout().is_empty()
                && self.in_frame.channel_layout().channels() > 0
            {
                self.in_frame.channel_layout()
            } else if self.in_frame.channels() as i32 == self.in_layout.channels() {
                self.in_layout
            } else {
                ChannelLayout::default(self.in_frame.channels().max(1) as i32)
            };
            if self.in_frame.channel_layout() != frame_layout {
                self.in_frame.set_channel_layout(frame_layout);
            }
            let frame_rate = if self.in_frame.rate() > 0 {
                self.in_frame.rate()
            } else {
                self.in_frame.set_rate(self.in_rate);
                self.in_rate
            };
            let frame_fmt = self.in_frame.format();
            if (self.resampler.input().format != frame_fmt
                || self.resampler.input().channel_layout != frame_layout
                || self.resampler.input().rate != frame_rate)
                && let Ok(r) = software::resampling::Context::get(
                    frame_fmt,
                    frame_layout,
                    frame_rate,
                    format::Sample::F32(format::sample::Type::Packed),
                    ChannelLayout::STEREO,
                    self.target_rate,
                )
            {
                let buf = &mut self.buf;
                flush_resampler_into(
                    &mut self.resampler,
                    &mut self.dst_frame,
                    ChannelLayout::STEREO,
                    2,
                    self.target_rate,
                    None,
                    &mut |chunk| buf.extend_from_slice(chunk),
                );
                self.dst_cap = 0;
                self.in_format = frame_fmt;
                self.in_layout = frame_layout;
                self.in_rate = frame_rate;
                self.resampler = r;
            }
            {
                let buf = &mut self.buf;
                let mut emit = |chunk: &[f32]| buf.extend_from_slice(chunk);
                if try_emit_f32_passthrough(
                    &self.in_frame,
                    frame_fmt,
                    frame_rate,
                    self.target_rate,
                    2,
                    None,
                    &mut self.passthrough_buf,
                    &mut emit,
                ) {
                    continue;
                }
            }
            let est_samples = ((self.in_frame.samples() as u64 * self.target_rate as u64)
                / frame_rate as u64
                + 128) as usize;
            if self.dst_cap < est_samples {
                self.dst_frame = frame::Audio::new(
                    format::Sample::F32(format::sample::Type::Packed),
                    est_samples,
                    ChannelLayout::STEREO,
                );
                self.dst_cap = est_samples;
            } else {
                let rc = unsafe {
                    ffmpeg_next::ffi::av_frame_make_writable(self.dst_frame.as_mut_ptr())
                };
                if rc < 0 {
                    tracing::warn!("av_frame_make_writable failed in StreamingAudioDecoder: {rc}");
                    self.dst_frame = frame::Audio::new(
                        format::Sample::F32(format::sample::Type::Packed),
                        est_samples,
                        ChannelLayout::STEREO,
                    );
                    self.dst_cap = est_samples;
                } else {
                    self.dst_frame.set_samples(self.dst_cap);
                }
            }
            self.dst_frame.set_rate(self.target_rate);
            match self.resampler.run(&self.in_frame, &mut self.dst_frame) {
                Ok(_) => {
                    let n = self.dst_frame.samples();
                    if n > 0 {
                        let plane = self.dst_frame.plane::<f32>(0);
                        let end = (n * 2).min(plane.len());
                        self.buf.extend_from_slice(&plane[..end]);
                    }
                }
                Err(e) => {
                    tracing::warn!("streaming audio resampler.run failed: {e}");
                }
            }
        }
        if self.pts_synced && self.buf_start_frame < 0 {
            self.trim_before(0);
        }
    }

    fn trim_before(&mut self, keep_from_frame: i64) {
        if keep_from_frame <= self.buf_start_frame {
            return;
        }
        let drop_frames = (keep_from_frame - self.buf_start_frame).min(self.buffered_frames());
        self.buf_offset += (drop_frames as usize) * 2;
        self.buf_start_frame += drop_frames;
        if drop_frames > 0 {
            self.covered_from_frame = self.covered_from_frame.max(self.buf_start_frame);
        }
        if self.buf_offset >= self.buf.len() {
            self.buf.clear();
            self.buf_offset = 0;
        } else if self.buf_offset >= 32_768 {
            self.buf.copy_within(self.buf_offset.., 0);
            let rem = self.buf.len() - self.buf_offset;
            self.buf.truncate(rem);
            self.buf_offset = 0;
        }
    }

    /// Reads `frame_count` stereo `f32` frames starting at `start_frame` into `out[..frame_count*2]`.
    /// Samples past EOF are zero-filled.
    pub fn read_frames(&mut self, start_frame: u64, frame_count: usize, out: &mut [f32]) {
        let Some(needed_samples) = frame_count.checked_mul(2) else {
            out.fill(0.0);
            return;
        };
        if out.len() < needed_samples {
            out.fill(0.0);
            return;
        }
        out[..needed_samples].fill(0.0);
        if frame_count == 0 {
            return;
        }

        let start = start_frame as i64;
        if self.eof && start >= self.buf_end_frame() {
            return;
        }
        let end = start + frame_count as i64;
        let max_forward_skip = (self.target_rate as i64) * 4;
        if start < self.covered_from_frame || start > self.buf_end_frame() + max_forward_skip {
            self.seek_before(start_frame);
        }

        // Keep a 1.5 s lookbehind window and trim once after decoding completes.
        let keep_behind = (self.target_rate as i64 * 3) / 2; // 1.5 s lookbehind
        while !self.eof && (!self.pts_synced || self.buf_end_frame() < end) {
            self.decode_one_packet();
        }

        if self.pts_synced && end > self.buf_start_frame && start < self.buf_end_frame() {
            let copy_start = start.max(self.buf_start_frame);
            let copy_end = end.min(self.buf_end_frame());
            let copy_frames = (copy_end - copy_start) as usize;
            let src_idx = self.buf_offset + ((copy_start - self.buf_start_frame) as usize) * 2;
            let dst_idx = ((copy_start - start) as usize) * 2;
            out[dst_idx..dst_idx + copy_frames * 2]
                .copy_from_slice(&self.buf[src_idx..src_idx + copy_frames * 2]);
        }

        if self.pts_synced && start > keep_behind {
            self.trim_before(start - keep_behind);
        }
    }

    /// Decodes a single stereo `i16` chunk `[chunk_index * chunk_frames .. (chunk_index + 1) * chunk_frames)`.
    pub fn decode_chunk_i16(&mut self, chunk_index: u64, chunk_frames: usize) -> Vec<i16> {
        let mut tmp = vec![0.0_f32; chunk_frames * 2];
        self.read_frames(chunk_index * chunk_frames as u64, chunk_frames, &mut tmp);
        let mut out = Vec::with_capacity(tmp.len());
        for s in tmp {
            out.push((s.clamp(-1.0, 1.0) * 32767.0).round() as i16);
        }
        out
    }
}

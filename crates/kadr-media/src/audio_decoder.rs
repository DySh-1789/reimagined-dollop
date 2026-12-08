use crate::probe::MediaError;
use ffmpeg_next::{ChannelLayout, codec, format, frame, software};
use kadr_core::Time;
use std::path::Path;

/// Streams resampled interleaved stereo `f32` chunks at `target_rate` to `on_chunk` without
/// buffering the entire audio file in RAM.
pub fn decode_audio_streaming<F>(
    path: &Path,
    stream_index: usize,
    target_rate: u32,
    mut on_chunk: F,
) -> Result<(), MediaError>
where
    F: FnMut(&[f32]),
{
    crate::init();
    let mut ictx = format::input(path)?;
    let stream = ictx
        .stream(stream_index)
        .ok_or(MediaError::InvalidStream(stream_index))?;
    let mut decoder = codec::context::Context::from_parameters(stream.parameters())?
        .decoder()
        .audio()?;

    let in_layout = if decoder.channel_layout().channels() > 0 {
        decoder.channel_layout()
    } else {
        ChannelLayout::default(decoder.channels().max(1) as i32)
    };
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

    for (st, pkt) in ictx.packets() {
        if st.index() != stream_index {
            continue;
        }
        if decoder.send_packet(&pkt).is_err() {
            continue;
        }
        drain_audio_frames(
            &mut decoder,
            &mut resampler,
            &mut in_frame,
            &mut dst_frame,
            &mut dst_cap,
            in_rate,
            target_rate,
            &mut on_chunk,
        );
    }

    let _ = decoder.send_eof();
    drain_audio_frames(
        &mut decoder,
        &mut resampler,
        &mut in_frame,
        &mut dst_frame,
        &mut dst_cap,
        in_rate,
        target_rate,
        &mut on_chunk,
    );

    let mut flush_frame = frame::Audio::empty();
    loop {
        flush_frame.set_format(format::Sample::F32(format::sample::Type::Packed));
        flush_frame.set_channel_layout(ChannelLayout::STEREO);
        flush_frame.set_rate(target_rate);
        match resampler.flush(&mut flush_frame) {
            Ok(Some(_)) | Ok(None) => {
                let n = flush_frame.samples();
                if n == 0 {
                    break;
                }
                let plane = flush_frame.plane::<f32>(0);
                on_chunk(&plane[..n * 2]);
            }
            Err(_) => break,
        }
    }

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

#[allow(clippy::too_many_arguments)]
fn drain_audio_frames<F>(
    decoder: &mut codec::decoder::Audio,
    resampler: &mut software::resampling::Context,
    in_frame: &mut frame::Audio,
    dst_frame: &mut frame::Audio,
    dst_cap: &mut usize,
    in_rate: u32,
    target_rate: u32,
    on_chunk: &mut F,
) where
    F: FnMut(&[f32]),
{
    while decoder.receive_frame(in_frame).is_ok() {
        if in_frame.channel_layout().channels() == 0 {
            in_frame.set_channel_layout(ChannelLayout::default(in_frame.channels().max(1) as i32));
        }
        let est_samples =
            ((in_frame.samples() as u64 * target_rate as u64) / in_rate as u64 + 128) as usize;
        if *dst_cap < est_samples {
            *dst_frame = frame::Audio::new(
                format::Sample::F32(format::sample::Type::Packed),
                est_samples,
                ChannelLayout::STEREO,
            );
            dst_frame.set_rate(target_rate);
            *dst_cap = est_samples;
        }
        if resampler.run(in_frame, dst_frame).is_ok() {
            let n = dst_frame.samples();
            if n > 0 {
                let plane = dst_frame.plane::<f32>(0);
                on_chunk(&plane[..n * 2]);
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

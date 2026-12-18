use crate::audio_decoder::decode_audio_mono_native_streaming_cancellable;
use crate::probe::MediaError;
use crate::pts_index::{atomic_write_bytes, cache_file_for};
use kadr_audio::WaveformPeaks;
use kadr_core::MediaAsset;
use std::sync::atomic::{AtomicBool, Ordering};

pub const DEFAULT_SAMPLES_PER_PEAK: u32 = 480; // 10 ms at 48 kHz

const WAVE_CACHE_MAGIC: &[u8; 4] = b"KWAV";
const WAVE_CACHE_VERSION: u32 = 2;
const WAVE_HEADER_LEN: usize = 16;

fn encode_waveform_binary(peaks: &WaveformPeaks) -> Vec<u8> {
    let count = u32::try_from(peaks.peaks.len()).unwrap_or(u32::MAX);
    let write_len = count as usize;
    let mut out = Vec::with_capacity(WAVE_HEADER_LEN + write_len * 8);
    out.extend_from_slice(WAVE_CACHE_MAGIC);
    out.extend_from_slice(&WAVE_CACHE_VERSION.to_le_bytes());
    out.extend_from_slice(&peaks.samples_per_peak.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    for &(mn, mx) in &peaks.peaks[..write_len] {
        out.extend_from_slice(&mn.to_le_bytes());
        out.extend_from_slice(&mx.to_le_bytes());
    }
    out
}

fn decode_waveform_binary(bytes: &[u8]) -> Option<WaveformPeaks> {
    if bytes.len() < WAVE_HEADER_LEN || &bytes[0..4] != WAVE_CACHE_MAGIC {
        return None;
    }
    let version = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
    if version != WAVE_CACHE_VERSION {
        return None;
    }
    let spp = u32::from_le_bytes(bytes[8..12].try_into().ok()?);
    let count = u32::from_le_bytes(bytes[12..16].try_into().ok()?) as usize;
    let expected_len = WAVE_HEADER_LEN.checked_add(count.checked_mul(8)?)?;
    if bytes.len() != expected_len {
        return None;
    }
    let mut peaks = Vec::with_capacity(count);
    let mut pos = WAVE_HEADER_LEN;
    for _ in 0..count {
        let raw_mn = f32::from_le_bytes(bytes[pos..pos + 4].try_into().ok()?);
        let raw_mx = f32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().ok()?);
        let mn = if raw_mn.is_finite() { raw_mn } else { 0.0 };
        let mx = if raw_mx.is_finite() { raw_mx } else { 0.0 };
        peaks.push((mn, mx));
        pos += 8;
    }
    Some(WaveformPeaks::from_peaks(spp, peaks))
}

pub fn load_or_generate_waveform(
    asset: &MediaAsset,
    target_sample_rate: u32,
) -> Result<WaveformPeaks, MediaError> {
    let never = AtomicBool::new(false);
    load_or_generate_waveform_cancellable(asset, target_sample_rate, &never)
}

pub fn load_or_generate_waveform_cancellable(
    asset: &MediaAsset,
    target_sample_rate: u32,
    cancel: &AtomicBool,
) -> Result<WaveformPeaks, MediaError> {
    if cancel.load(Ordering::Acquire) {
        return Err(MediaError::Cancelled);
    }
    let Some(audio) = &asset.audio else {
        return Err(MediaError::NoAudioStream);
    };
    let cache_name = format!(
        "wave_v3_{}_{}.bin",
        audio.stream_index.0, target_sample_rate
    );
    if let Some(cache_path) = cache_file_for(&asset.path, &cache_name)
        && let Ok(raw) = std::fs::read(&cache_path)
        && let Some(peaks) = decode_waveform_binary(&raw)
    {
        return Ok(peaks);
    }

    let target_spp = DEFAULT_SAMPLES_PER_PEAK.max(1);
    let mut peaks_vec = Vec::new();
    let mut bucket_has_sample = false;
    let mut bucket_acc: f64 = 0.0;
    let mut min_v = 0.0_f32;
    let mut max_v = 0.0_f32;

    decode_audio_mono_native_streaming_cancellable(
        &asset.path,
        audio.stream_index.0,
        cancel,
        |native_rate, mono_chunk| {
            let spp_native = (target_spp as f64 * native_rate as f64
                / target_sample_rate.max(1) as f64)
                .max(1.0);
            for &mono in mono_chunk {
                if !bucket_has_sample {
                    min_v = mono;
                    max_v = mono;
                    bucket_has_sample = true;
                } else {
                    min_v = min_v.min(mono);
                    max_v = max_v.max(mono);
                }
                bucket_acc += 1.0;
                if bucket_acc >= spp_native {
                    peaks_vec.push((min_v, max_v));
                    bucket_acc -= spp_native;
                    bucket_has_sample = false;
                }
            }
        },
    )?;
    if bucket_has_sample {
        peaks_vec.push((min_v, max_v));
    }
    peaks_vec.shrink_to_fit();

    let peaks = WaveformPeaks::from_peaks(target_spp, peaks_vec);

    if let Some(cache_path) = cache_file_for(&asset.path, &cache_name) {
        let _ = atomic_write_bytes(&cache_path, &encode_waveform_binary(&peaks));
    }
    Ok(peaks)
}

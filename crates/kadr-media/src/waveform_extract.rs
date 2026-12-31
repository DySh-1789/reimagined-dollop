use crate::audio_decoder::decode_audio_mono_native_streaming_cancellable;
use crate::probe::MediaError;
use crate::pts_index::{atomic_write_bytes, cache_file_for};
use kadr_audio::WaveformPeaks;
use kadr_core::{MediaAsset, TICKS_PER_SECOND, Time};
use std::sync::atomic::{AtomicBool, Ordering};

pub const DEFAULT_SAMPLES_PER_PEAK: u32 = 480; // 10 ms at 48 kHz

const WAVE_CACHE_MAGIC: &[u8; 4] = b"KWAV";
const WAVE_CACHE_VERSION: u32 = 2;
const WAVE_HEADER_LEN: usize = 16;
const MAX_PREALLOC_PEAKS: usize = 250_000;

fn estimate_peak_capacity(duration: Time, target_sample_rate: u32, target_spp: u32) -> usize {
    if duration.0 <= 0 {
        return 0;
    }
    let ticks = u128::from(duration.0.unsigned_abs());
    let den = u128::from(TICKS_PER_SECOND as u64) * u128::from(target_spp.max(1));
    let est = ticks
        .saturating_mul(u128::from(target_sample_rate.max(1)))
        .div_ceil(den);
    est.min(MAX_PREALLOC_PEAKS as u128) as usize
}

/// Exact rational (`u128`) peak bucket accumulator to avoid floating-point phase drift
/// on long clips with non-integer sample-rate ratios (e.g. `48000 -> 44100`).
struct PeakAccumulator {
    peaks: Vec<(f32, f32)>,
    target_spp: u32,
    target_sample_rate: u32,
    acc_num: u128,
    bucket_has_sample: bool,
    min_v: f32,
    max_v: f32,
}

impl PeakAccumulator {
    fn new(target_spp: u32, target_sample_rate: u32, estimated_peaks: usize) -> Self {
        Self {
            peaks: Vec::with_capacity(estimated_peaks),
            target_spp: target_spp.max(1),
            target_sample_rate: target_sample_rate.max(1),
            acc_num: 0,
            bucket_has_sample: false,
            min_v: 0.0,
            max_v: 0.0,
        }
    }

    fn push_chunk(&mut self, native_rate: u32, mono_chunk: &[f32]) {
        let den = u128::from(self.target_sample_rate);
        let num = (u128::from(self.target_spp) * u128::from(native_rate.max(1))).max(den);
        let mut remaining = mono_chunk;
        while !remaining.is_empty() {
            let need = num.saturating_sub(self.acc_num).div_ceil(den).max(1);
            let take = need.min(remaining.len() as u128) as usize;
            let slice = &remaining[..take];

            let (mut mn, mut mx) = if self.bucket_has_sample {
                (self.min_v, self.max_v)
            } else {
                let first = slice[0];
                (first, first)
            };
            let mut mn0 = mn;
            let mut mx0 = mx;
            let mut mn1 = mn;
            let mut mx1 = mx;
            let mut mn2 = mn;
            let mut mx2 = mx;
            let mut mn3 = mn;
            let mut mx3 = mx;
            let (chunks, rem) = slice.as_chunks::<4>();
            for c in chunks {
                mn0 = mn0.min(c[0]);
                mx0 = mx0.max(c[0]);
                mn1 = mn1.min(c[1]);
                mx1 = mx1.max(c[1]);
                mn2 = mn2.min(c[2]);
                mx2 = mx2.max(c[2]);
                mn3 = mn3.min(c[3]);
                mx3 = mx3.max(c[3]);
            }
            mn = mn0.min(mn1).min(mn2.min(mn3));
            mx = mx0.max(mx1).max(mx2.max(mx3));
            for &sample in rem {
                mn = mn.min(sample);
                mx = mx.max(sample);
            }
            self.min_v = mn;
            self.max_v = mx;
            self.bucket_has_sample = true;

            self.acc_num += (take as u128) * den;
            if self.acc_num >= num {
                self.peaks.push((self.min_v, self.max_v));
                self.acc_num -= num;
                self.bucket_has_sample = false;
            }
            remaining = &remaining[take..];
        }
    }

    fn finish(mut self) -> Vec<(f32, f32)> {
        if self.bucket_has_sample {
            self.peaks.push((self.min_v, self.max_v));
        }
        self.peaks.shrink_to_fit();
        self.peaks
    }
}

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
    if spp == 0 {
        return None;
    }
    let count = u32::from_le_bytes(bytes[12..16].try_into().ok()?) as usize;
    let expected_len = WAVE_HEADER_LEN.checked_add(count.checked_mul(8)?)?;
    if bytes.len() != expected_len {
        return None;
    }
    let payload = &bytes[WAVE_HEADER_LEN..];
    let (chunks, rem) = payload.as_chunks::<8>();
    if !rem.is_empty() || chunks.len() != count {
        return None;
    }
    let mut peaks = Vec::with_capacity(count);
    for chunk in chunks {
        let raw_mn = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let raw_mx = f32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        let mn = if raw_mn.is_finite() { raw_mn } else { 0.0 };
        let mx = if raw_mx.is_finite() { raw_mx } else { 0.0 };
        peaks.push((mn, mx));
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
    let target_sample_rate = target_sample_rate.max(1);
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
    let est_peaks = estimate_peak_capacity(asset.duration, target_sample_rate, target_spp);
    let mut acc = PeakAccumulator::new(target_spp, target_sample_rate, est_peaks);

    decode_audio_mono_native_streaming_cancellable(
        &asset.path,
        audio.stream_index.0,
        cancel,
        |native_rate, mono_chunk| {
            acc.push_chunk(native_rate, mono_chunk);
        },
    )?;

    let peaks = WaveformPeaks::from_peaks(target_spp, acc.finish());

    if let Some(cache_path) = cache_file_for(&asset.path, &cache_name) {
        let _ = atomic_write_bytes(&cache_path, &encode_waveform_binary(&peaks));
    }
    Ok(peaks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rational_accumulator_exact_bucket_count_non_integer_ratio() {
        // 48000 Hz native -> 44100 Hz target with spp = 441 (exact ratio: 480 native samples/bucket)
        // Use a non-terminating ratio too: 48000 -> 44100 with spp = 480 (522.448979... samples/bucket)
        let native_rate = 48_000_u32;
        let target_rate = 44_100_u32;
        let spp = 480_u32;
        let total_samples = 48_000 * 60; // 1 minute at 48 kHz
        let chunk = vec![0.25_f32; 1024];

        let mut acc = PeakAccumulator::new(spp, target_rate, 0);
        let mut remaining = total_samples;
        while remaining > 0 {
            let n = remaining.min(chunk.len());
            acc.push_chunk(native_rate, &chunk[..n]);
            remaining -= n;
        }
        let peaks = acc.finish();

        // Exact expected bucket count: ceil(total_samples * target_rate / (spp * native_rate))
        let num = (total_samples as u128) * u128::from(target_rate);
        let den = u128::from(spp) * u128::from(native_rate);
        let expected_buckets = num.div_ceil(den) as usize;
        assert_eq!(peaks.len(), expected_buckets);
    }

    #[test]
    fn estimate_peak_capacity_bounds_bogus_duration() {
        assert_eq!(estimate_peak_capacity(Time::ZERO, 48_000, 480), 0);
        assert_eq!(
            estimate_peak_capacity(Time(10 * TICKS_PER_SECOND), 48_000, 480),
            1_000
        );
        assert_eq!(
            estimate_peak_capacity(Time(i64::MAX), 48_000, 480),
            MAX_PREALLOC_PEAKS
        );
    }
}

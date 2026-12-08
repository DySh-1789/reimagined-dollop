use crate::audio_decoder::decode_audio_streaming;
use crate::probe::MediaError;
use crate::pts_index::cache_file_for;
use kadr_audio::WaveformPeaks;
use kadr_core::MediaAsset;

pub const DEFAULT_SAMPLES_PER_PEAK: u32 = 480; // 10 ms at 48 kHz

pub fn load_or_generate_waveform(
    asset: &MediaAsset,
    target_sample_rate: u32,
) -> Result<WaveformPeaks, MediaError> {
    let Some(audio) = &asset.audio else {
        return Err(MediaError::NoAudioStream);
    };
    let cache_name = format!("wave_{}_{}.ron", audio.stream_index.0, target_sample_rate);
    if let Some(cache_path) = cache_file_for(&asset.path, &cache_name)
        && let Ok(raw) = std::fs::read_to_string(&cache_path)
        && let Ok(peaks) = ron::from_str::<WaveformPeaks>(&raw)
    {
        return Ok(peaks);
    }

    let spp = DEFAULT_SAMPLES_PER_PEAK.max(1) as usize;
    let mut peaks_vec = Vec::new();
    let mut bucket_count: usize = 0;
    let mut min_v = 0.0_f32;
    let mut max_v = 0.0_f32;

    decode_audio_streaming(
        &asset.path,
        audio.stream_index.0,
        target_sample_rate,
        |chunk| {
            let (frames, _) = chunk.as_chunks::<2>();
            for frame in frames {
                let mono = 0.5 * (frame[0] + frame[1]);
                if bucket_count == 0 {
                    min_v = mono;
                    max_v = mono;
                } else {
                    min_v = min_v.min(mono);
                    max_v = max_v.max(mono);
                }
                bucket_count += 1;
                if bucket_count == spp {
                    peaks_vec.push((min_v, max_v));
                    bucket_count = 0;
                }
            }
        },
    )?;
    if bucket_count > 0 {
        peaks_vec.push((min_v, max_v));
    }
    peaks_vec.shrink_to_fit();

    let peaks = WaveformPeaks {
        samples_per_peak: spp as u32,
        peaks: peaks_vec,
    };

    if let Some(cache_path) = cache_file_for(&asset.path, &cache_name) {
        if let Some(parent) = cache_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) = ron::to_string(&peaks) {
            let _ = std::fs::write(&cache_path, text);
        }
    }
    Ok(peaks)
}

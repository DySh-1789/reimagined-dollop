use crate::audio_decoder::decode_audio_full;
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

    let pcm = decode_audio_full(&asset.path, audio.stream_index.0, target_sample_rate)?;
    let peaks = WaveformPeaks::compute(&pcm, DEFAULT_SAMPLES_PER_PEAK);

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

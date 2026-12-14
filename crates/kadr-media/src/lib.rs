pub mod audio_decoder;
pub mod encoder;
pub mod frame_cache;
pub mod image_source;
pub mod probe;
pub mod pts_index;
pub mod thumbnails;
pub mod ts;
pub mod video_decoder;
pub mod waveform_extract;

use std::sync::Once;

static FFMPEG_INIT: Once = Once::new();

pub fn init() {
    FFMPEG_INIT.call_once(|| {
        if let Err(e) = ffmpeg_next::init() {
            tracing::error!("ffmpeg init failed: {e}");
        }
        ffmpeg_next::log::set_level(ffmpeg_next::log::Level::Error);
    });
}

pub use audio_decoder::{
    StreamingAudioDecoder, decode_audio_full, decode_audio_full_i16, decode_audio_streaming,
    slice_stereo_range,
};
pub use encoder::{
    ExportCodecConfig, Mp4Encoder, available_h264_encoders, recommended_bitrate_bps,
};
pub use frame_cache::{DEFAULT_CACHE_MAX_BYTES, FrameCache};
pub use image_source::{load_image_frame, load_image_frame_capped};
pub use probe::{MediaError, is_image_extension, probe};
pub use pts_index::{PtsEntry, PtsIndex};
pub use thumbnails::{THUMB_HEIGHT, THUMB_WIDTH, Thumbnail, load_or_generate_thumbnail};
pub use video_decoder::{
    DEFAULT_MAX_GOP_BYTES, DEFAULT_MAX_GOP_FRAMES, RepaintCallback, VideoDecoder,
    VideoDecoderWorker,
};
pub use waveform_extract::load_or_generate_waveform;

/// Pre-generates thumbnails in parallel using a bounded thread pool (max 4 threads).
pub fn warm_thumbnails(assets: &[kadr_core::MediaAsset]) -> Vec<(kadr_core::MediaId, Thumbnail)> {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    if assets.is_empty() {
        return Vec::new();
    }
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(1, 4))
        .unwrap_or(2)
        .min(assets.len());
    if threads <= 1 {
        return assets
            .iter()
            .filter_map(|a| load_or_generate_thumbnail(a).ok().map(|t| (a.id, t)))
            .collect();
    }

    let next_idx = AtomicUsize::new(0);
    let results = Mutex::new(Vec::with_capacity(assets.len()));
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let i = next_idx.fetch_add(1, Ordering::Relaxed);
                    if i >= assets.len() {
                        break;
                    }
                    let asset = &assets[i];
                    if let Ok(thumb) = load_or_generate_thumbnail(asset) {
                        results.lock().unwrap().push((asset.id, thumb));
                    }
                }
            });
        }
    });
    results.into_inner().unwrap()
}

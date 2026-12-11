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

/// Pre-generates thumbnails in parallel on `rayon`.
pub fn warm_thumbnails(assets: &[kadr_core::MediaAsset]) -> Vec<(kadr_core::MediaId, Thumbnail)> {
    use rayon::prelude::*;
    assets
        .par_iter()
        .filter_map(|a| load_or_generate_thumbnail(a).ok().map(|t| (a.id, t)))
        .collect()
}

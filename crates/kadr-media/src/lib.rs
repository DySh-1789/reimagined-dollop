pub mod audio_decoder;
pub mod encoder;
pub mod frame_cache;
pub mod hw_decode;
pub mod image_source;
pub mod probe;
pub mod proxy;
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

/// Reads the next demuxed packet into `pkt`, unreferencing any previously held buffer first.
///
/// `ffmpeg_next::Packet::read` invokes `av_read_frame` directly without `av_packet_unref`;
/// reusing a `Packet` across loop iterations without unreferencing leaks every prior packet's
/// `AVBufferRef` payload (gigabytes on 4K media).
#[inline]
pub(crate) fn read_packet(
    ictx: &mut ffmpeg_next::format::context::Input,
    pkt: &mut ffmpeg_next::Packet,
) -> Result<(), ffmpeg_next::Error> {
    use ffmpeg_next::packet::Mut as _;
    unsafe {
        ffmpeg_next::ffi::av_packet_unref(pkt.as_mut_ptr());
    }
    pkt.read(ictx)
}

/// Seeks `ictx` to `seek_us` (in `AV_TIME_BASE` microseconds) with progressive fallbacks:
/// 1. Backward seek (`..seek_us`) to land at or before the target keyframe.
/// 2. Unbounded seek (`..`) when containers reject strict backward range bounds.
/// 3. Rewind to the start of the stream (`i64::MIN, ..`) as a final fallback.
#[inline]
pub(crate) fn seek_with_fallback(ictx: &mut ffmpeg_next::format::context::Input, seek_us: i64) {
    if let Err(e1) = ictx.seek(seek_us, ..seek_us) {
        tracing::debug!("backward seek to {seek_us}us failed ({e1}), trying unbounded seek");
        if let Err(e2) = ictx.seek(seek_us, ..) {
            tracing::debug!("unbounded seek to {seek_us}us failed ({e2}), rewinding to start");
            if let Err(e3) = ictx.seek(i64::MIN, ..) {
                tracing::warn!("all seek fallbacks failed for target {seek_us}us: {e3}");
            }
        }
    }
}

pub use audio_decoder::{
    StreamingAudioDecoder, decode_audio_full, decode_audio_full_i16, decode_audio_streaming,
    decode_audio_streaming_cancellable, slice_stereo_range,
};
pub use encoder::{
    ExportCodecConfig, Mp4Encoder, available_h264_encoders, recommended_bitrate_bps,
};
pub use frame_cache::{DEFAULT_CACHE_MAX_BYTES, FrameCache};
pub use hw_decode::{HwDecodeBackend, probe_preferred_hw_backend};
pub use image_source::{load_image_frame, load_image_frame_capped};
pub use probe::{MediaError, is_image_extension, probe};
pub use proxy::{
    ProxyResolution, ProxyStatus, compute_proxy_dims, delete_proxies_for, find_existing_proxy,
    find_proxy_for_resolution, generate_proxy, generate_proxy_with_hw, proxy_cache_path,
};
pub use pts_index::{PtsEntry, PtsIndex};
pub use thumbnails::{
    SCRUB_STRIP_FRAMES, ScrubStrip, THUMB_HEIGHT, THUMB_WIDTH, Thumbnail,
    load_or_generate_scrub_strip, load_or_generate_scrub_strip_cancellable,
    load_or_generate_thumbnail,
};
pub use video_decoder::{
    DEFAULT_MAX_GOP_BYTES, DEFAULT_MAX_GOP_FRAMES, RepaintCallback, VideoDecoder,
    VideoDecoderWorker,
};
pub use waveform_extract::{load_or_generate_waveform, load_or_generate_waveform_cancellable};

/// Pre-generates thumbnails in parallel using a bounded thread pool (max 4 threads).
pub fn warm_thumbnails(assets: &[kadr_core::MediaAsset]) -> Vec<(kadr_core::MediaId, Thumbnail)> {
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
    let results = parking_lot::Mutex::new(Vec::with_capacity(assets.len()));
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
                        results.lock().push((asset.id, thumb));
                    }
                }
            });
        }
    });
    results.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ffmpeg_next::packet::{Mut as _, Ref as _};

    #[test]
    fn read_packet_unrefs_previous_buffer_before_overwriting() {
        init();
        let out =
            std::env::temp_dir().join(format!("kadr_read_packet_unref_{}.mp4", std::process::id()));
        let cfg = ExportCodecConfig {
            width: 64,
            height: 64,
            fps: kadr_core::Rational::fps(30, 1),
            sample_rate: 48_000,
            crf: 28,
            bitrate_kbps: None,
            preset: "ultrafast".into(),
            ..ExportCodecConfig::default()
        };
        let mut enc = Mp4Encoder::create(&out, &cfg).expect("create test mp4");
        let y = vec![128u8; 64 * 64];
        let uv = vec![128u8; 32 * 32];
        for i in 0..10 {
            enc.write_video_yuv420(&y, &uv, &uv, i).expect("encode");
        }
        enc.finish().expect("finish");

        let mut ictx = ffmpeg_next::format::input(&out).expect("open test mp4");
        let mut pkt = ffmpeg_next::Packet::empty();
        read_packet(&mut ictx, &mut pkt).expect("read first packet");

        let mut alias = ffmpeg_next::Packet::empty();
        let ref_rc = unsafe { ffmpeg_next::ffi::av_packet_ref(alias.as_mut_ptr(), pkt.as_ptr()) };
        assert_eq!(ref_rc, 0, "av_packet_ref failed");
        let buf = unsafe { (*alias.as_ptr()).buf };
        assert!(!buf.is_null(), "demuxed packet should be ref-counted");
        assert_eq!(unsafe { ffmpeg_next::ffi::av_buffer_get_ref_count(buf) }, 2);

        // Reading the next packet into the same Packet must release the prior reference.
        read_packet(&mut ictx, &mut pkt).expect("read second packet");
        assert_eq!(
            unsafe { ffmpeg_next::ffi::av_buffer_get_ref_count(buf) },
            1,
            "read_packet leaked the previous packet's AVBufferRef"
        );

        drop(alias);
        drop(pkt);
        drop(ictx);
        let _ = std::fs::remove_file(&out);
    }
}

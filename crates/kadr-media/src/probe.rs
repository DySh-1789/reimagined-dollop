use crate::ts::ff_rat_to_core;
use ffmpeg_next::{codec, color, ffi, format, media, packet::side_data};
use kadr_core::{
    AudioStreamInfo, ColorInfo, ColorRange, ColorSpace, MediaAsset, MediaId, Rational, StreamIndex,
    Time, VideoStreamInfo,
};
use std::path::Path;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum MediaError {
    #[error("ffmpeg error: {0}")]
    Ffmpeg(#[from] ffmpeg_next::Error),
    #[error("image error: {0}")]
    Image(#[from] image::ImageError),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("no video stream found in asset")]
    NoVideoStream,
    #[error("no audio stream found in asset")]
    NoAudioStream,
    #[error("invalid media stream index {0}")]
    InvalidStream(usize),
    #[error("no supported H.264 encoder found")]
    NoEncoder,
    #[error("failed to decode frame at requested timestamp")]
    FrameNotFound,
    #[error("invalid video dimensions {0}x{1} (must be even and >= 2)")]
    InvalidDimensions(u32, u32),
    #[error("invalid frame buffer size")]
    InvalidFrameBuffer,
    #[error("media operation cancelled")]
    Cancelled,
}

const DEFAULT_IMAGE_DURATION_SECS: f64 = 5.0;

pub fn is_image_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "bmp"
    )
}

pub fn probe(path: &Path) -> Result<MediaAsset, MediaError> {
    crate::init();
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("asset")
        .to_string();

    if is_image_extension(path) {
        let (w, h) = image::image_dimensions(path)?;
        return Ok(MediaAsset {
            id: MediaId::new(),
            name,
            path: path.to_path_buf(),
            duration: Time::from_secs_f64(DEFAULT_IMAGE_DURATION_SECS),
            is_image: true,
            video: Some(VideoStreamInfo {
                stream_index: StreamIndex(0),
                width: w,
                height: h,
                fps: Rational::fps(30, 1),
                is_vfr: false,
                color: ColorInfo {
                    space: ColorSpace::Bt709,
                    range: ColorRange::Full,
                },
                rotation_deg: 0,
            }),
            audio: None,
        });
    }

    let ictx = format::input(path)?;
    let container_dur_us = ictx.duration();
    let mut duration = if container_dur_us > 0 {
        Time::from_micros(container_dur_us)
    } else {
        Time::ZERO
    };

    // Ignore embedded album cover art (`ATTACHED_PIC`) so audio files with covers are not treated as video.
    let best_video = ictx
        .streams()
        .best(media::Type::Video)
        .filter(|s| {
            !s.disposition()
                .contains(format::stream::Disposition::ATTACHED_PIC)
        })
        .or_else(|| {
            ictx.streams().find(|s| {
                s.parameters().medium() == media::Type::Video
                    && !s
                        .disposition()
                        .contains(format::stream::Disposition::ATTACHED_PIC)
            })
        });

    let video = if let Some(vstream) = best_video {
        let params = vstream.parameters();
        let (width, height, space, range) = {
            let (pw, ph, pspace, prange, pfmt) = unsafe {
                let raw = params.as_ptr();
                (
                    (*raw).width,
                    (*raw).height,
                    color::Space::from((*raw).color_space),
                    color::Range::from((*raw).color_range),
                    (*raw).format,
                )
            };
            if pw > 0 && ph > 0 {
                let space = match pspace {
                    color::Space::BT470BG | color::Space::SMPTE170M | color::Space::FCC => {
                        ColorSpace::Bt601
                    }
                    _ => ColorSpace::Bt709,
                };
                let range = match prange {
                    color::Range::JPEG => ColorRange::Full,
                    _ => {
                        if pfmt == ffi::AVPixelFormat::AV_PIX_FMT_YUVJ420P as std::ffi::c_int
                            || pfmt == ffi::AVPixelFormat::AV_PIX_FMT_YUVJ422P as std::ffi::c_int
                            || pfmt == ffi::AVPixelFormat::AV_PIX_FMT_YUVJ444P as std::ffi::c_int
                            || pfmt == ffi::AVPixelFormat::AV_PIX_FMT_YUVJ440P as std::ffi::c_int
                        {
                            ColorRange::Full
                        } else {
                            ColorRange::Limited
                        }
                    }
                };
                (pw as u32, ph as u32, space, range)
            } else {
                let dec = codec::context::Context::from_parameters(params)?
                    .decoder()
                    .video()?;
                let space = match dec.color_space() {
                    color::Space::BT470BG | color::Space::SMPTE170M | color::Space::FCC => {
                        ColorSpace::Bt601
                    }
                    _ => ColorSpace::Bt709,
                };
                let range = match dec.color_range() {
                    color::Range::JPEG => ColorRange::Full,
                    _ => {
                        if matches!(
                            dec.format(),
                            format::Pixel::YUVJ420P
                                | format::Pixel::YUVJ422P
                                | format::Pixel::YUVJ444P
                                | format::Pixel::YUVJ440P
                        ) {
                            ColorRange::Full
                        } else {
                            ColorRange::Limited
                        }
                    }
                };
                (dec.width(), dec.height(), space, range)
            }
        };
        let avg = vstream.avg_frame_rate();
        let r = vstream.rate();
        let fps = if avg.numerator() > 0 && avg.denominator() > 0 {
            ff_rat_to_core(avg)
        } else {
            ff_rat_to_core(r)
        };
        let is_vfr = avg.numerator() > 0
            && avg.denominator() > 0
            && r.numerator() > 0
            && r.denominator() > 0
            && (ff_rat_to_core(avg).as_f64() - ff_rat_to_core(r).as_f64()).abs() > 0.5;

        if duration == Time::ZERO && vstream.duration() > 0 {
            duration = crate::ts::ff_ts_to_time(vstream.duration(), vstream.time_base());
        }

        let rotation_deg = extract_stream_rotation(&vstream);

        Some(VideoStreamInfo {
            stream_index: StreamIndex(vstream.index()),
            width,
            height,
            fps,
            is_vfr,
            color: ColorInfo { space, range },
            rotation_deg,
        })
    } else {
        None
    };

    let audio = if let Some(astream) = ictx.streams().best(media::Type::Audio) {
        let params = astream.parameters();
        let (sample_rate, channels) = {
            let (prate, pch) = unsafe {
                let raw = params.as_ptr();
                ((*raw).sample_rate, (*raw).ch_layout.nb_channels)
            };
            if prate > 0 && pch > 0 {
                (prate as u32, pch as u16)
            } else {
                let dec = codec::context::Context::from_parameters(params)?
                    .decoder()
                    .audio()?;
                (dec.rate(), dec.channels())
            }
        };
        if duration == Time::ZERO && astream.duration() > 0 {
            duration = crate::ts::ff_ts_to_time(astream.duration(), astream.time_base());
        }
        Some(AudioStreamInfo {
            stream_index: StreamIndex(astream.index()),
            sample_rate,
            channels,
        })
    } else {
        None
    };

    if video.is_none() && audio.is_none() {
        return Err(MediaError::NoVideoStream);
    }

    Ok(MediaAsset {
        id: MediaId::new(),
        name,
        path: path.to_path_buf(),
        duration,
        is_image: false,
        video,
        audio,
    })
}

fn extract_stream_rotation(stream: &format::stream::Stream<'_>) -> i32 {
    for side in stream.side_data() {
        if side.kind() == side_data::Type::DisplayMatrix {
            let bytes = side.data();
            if bytes.len() >= 36 {
                let m0 = i32::from_ne_bytes(bytes[0..4].try_into().unwrap_or([0; 4]));
                let m1 = i32::from_ne_bytes(bytes[4..8].try_into().unwrap_or([0; 4]));
                let a = m0 as f64 / 65536.0;
                let b = m1 as f64 / 65536.0;
                let deg = (-b.atan2(a).to_degrees()).round() as i32;
                return normalize_deg(deg);
            }
        }
    }
    if let Some(rot_str) = stream.metadata().get("rotate")
        && let Ok(deg) = rot_str.parse::<i32>()
    {
        return normalize_deg(deg);
    }
    0
}

fn normalize_deg(deg: i32) -> i32 {
    let mut d = deg % 360;
    if d < 0 {
        d += 360;
    }
    d
}

use kadr_core::{Rational, TICKS_PER_SECOND, Time, rescale_i128};

pub fn ff_ts_to_time(ts: i64, tb: ffmpeg_next::Rational) -> Time {
    if tb.denominator() == 0 || tb.numerator() == 0 {
        return Time::ZERO;
    }
    Time(rescale_i128(
        ts,
        tb.numerator() as i64,
        tb.denominator() as i64,
        1,
        TICKS_PER_SECOND,
    ))
}

pub fn time_to_ff_ts(t: Time, tb: ffmpeg_next::Rational) -> i64 {
    if tb.denominator() == 0 || tb.numerator() == 0 {
        return 0;
    }
    rescale_i128(
        t.0,
        1,
        TICKS_PER_SECOND,
        tb.numerator() as i64,
        tb.denominator() as i64,
    )
}

pub fn ff_rat_to_core(r: ffmpeg_next::Rational) -> Rational {
    if r.numerator() > 0 && r.denominator() > 0 {
        Rational::fps(r.numerator() as i64, r.denominator() as i64)
    } else {
        Rational::fps(30, 1)
    }
}

/// Returns the container's `start_time` as a `Time`, or `None` when `AV_NOPTS_VALUE`.
/// Used to normalize streams with non-zero initial timestamps (MPEG-TS, OBS, stream-copied clips)
/// consistently across `PtsIndex`, `VideoDecoder`, `StreamingAudioDecoder`, and proxy transcoding.
pub fn container_start_time(ictx: &ffmpeg_next::format::context::Input) -> Option<Time> {
    let st = unsafe { (*ictx.as_ptr()).start_time };
    if st == ffmpeg_next::ffi::AV_NOPTS_VALUE {
        None
    } else {
        Some(Time::from_micros(st))
    }
}

/// Returns an individual stream's `start_time` as a `Time`, or `None` when `AV_NOPTS_VALUE`.
pub fn stream_start_time(stream: &ffmpeg_next::Stream<'_>) -> Option<Time> {
    let st = stream.start_time();
    if st == ffmpeg_next::ffi::AV_NOPTS_VALUE {
        None
    } else {
        Some(ff_ts_to_time(st, stream.time_base()))
    }
}

/// Resolves a consistent container PTS origin even when `AVFormatContext.start_time` is
/// `AV_NOPTS_VALUE` (e.g. MKV/WebM/stream-copied files with non-zero initial timestamps).
///
/// Order:
/// 1. `container_start_time(ictx)` if present.
/// 2. Minimum valid `stream_start_time` across all video/audio streams in `ictx`.
/// 3. Earliest packet PTS/DTS from the first 32 packets of a temporary probe open of `path`.
/// 4. `Time::ZERO` if no timestamp can be determined.
pub fn resolve_container_origin(
    path: &std::path::Path,
    ictx: &ffmpeg_next::format::context::Input,
    _stream_index: usize,
) -> Time {
    if ictx.metadata().get("kadr_pts_normalized") == Some("1") {
        return Time::ZERO;
    }
    if let Some(st) = container_start_time(ictx) {
        return st;
    }
    let mut min_stream_st: Option<Time> = None;
    for s in ictx.streams() {
        let med = s.parameters().medium();
        if matches!(
            med,
            ffmpeg_next::media::Type::Video | ffmpeg_next::media::Type::Audio
        ) && let Some(st) = stream_start_time(&s)
        {
            min_stream_st = Some(match min_stream_st {
                Some(prev) => prev.min(st),
                None => st,
            });
        }
    }
    if let Some(st) = min_stream_st {
        return st;
    }

    // Rare fallback: both container and stream start_time are AV_NOPTS_VALUE.
    // Peek up to 32 packets on a separate handle so `ictx` stays positioned at byte 0.
    if let Ok(mut probe_ctx) = ffmpeg_next::format::input(path) {
        let stream_tbs: Vec<Option<ffmpeg_next::Rational>> = probe_ctx
            .streams()
            .map(|s| {
                matches!(
                    s.parameters().medium(),
                    ffmpeg_next::media::Type::Video | ffmpeg_next::media::Type::Audio
                )
                .then_some(s.time_base())
            })
            .collect();
        let mut pkt = ffmpeg_next::Packet::empty();
        let mut earliest: Option<Time> = None;
        for _ in 0..32 {
            if crate::read_packet(&mut probe_ctx, &mut pkt).is_err() {
                break;
            }
            if let Some(Some(tb)) = stream_tbs.get(pkt.stream())
                && let Some(raw) = pkt.pts().or_else(|| pkt.dts())
            {
                let t = ff_ts_to_time(raw, *tb);
                earliest = Some(match earliest {
                    Some(prev) => prev.min(t),
                    None => t,
                });
            }
        }
        if let Some(t) = earliest {
            return t;
        }
    }
    Time::ZERO
}

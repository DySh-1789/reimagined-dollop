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

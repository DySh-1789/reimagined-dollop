use kadr_core::Time;

/// Configuration for silence detection on interleaved stereo PCM buffers.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct SilenceConfig {
    /// RMS threshold in dBFS below which a 20 ms window is classified as silent.
    pub threshold_db: f32,
    /// Minimum contiguous silence duration in seconds required before trimming padding.
    pub min_duration_secs: f32,
    /// Padding in seconds preserved on both sides of each detected silent interval.
    pub padding_secs: f32,
}

impl Default for SilenceConfig {
    fn default() -> Self {
        Self {
            threshold_db: -40.0,
            min_duration_secs: 0.5,
            padding_secs: 0.08,
        }
    }
}

#[inline(always)]
fn sanitize(x: f32) -> f32 {
    if x.is_finite() { x } else { 0.0 }
}

/// Detects silent intervals in `stereo_interleaved` using 20 ms RMS analysis windows
/// with Schmitt-trigger dual-threshold hysteresis (`open_db = threshold_db`,
/// `close_db = (threshold_db + 3.0).min(0.0)`).
///
/// Ignores degenerate trailing partial windows shorter than 25% of the nominal window size,
/// merges contiguous silent windows whose total duration is at least `cfg.min_duration_secs`,
/// trims both edges inward by `cfg.padding_secs`, and returns a sorted list of `(start, end)`.
pub fn detect_silences(
    stereo_interleaved: &[f32],
    sample_rate: u32,
    cfg: SilenceConfig,
) -> Vec<(Time, Time)> {
    let total_frames = stereo_interleaved.len() / 2;
    if total_frames == 0 || sample_rate == 0 {
        return Vec::new();
    }

    let open_db = if cfg.threshold_db.is_finite() {
        cfg.threshold_db.clamp(-120.0, 0.0)
    } else {
        -40.0
    };
    let close_db = (open_db + 3.0).min(0.0);
    let open_lin = 10.0_f64.powf(open_db as f64 / 20.0);
    let close_lin = 10.0_f64.powf(close_db as f64 / 20.0);

    let min_dur = if cfg.min_duration_secs.is_finite() {
        cfg.min_duration_secs.max(0.0) as f64
    } else {
        0.5
    };
    let padding = if cfg.padding_secs.is_finite() {
        cfg.padding_secs.max(0.0) as f64
    } else {
        SilenceConfig::default().padding_secs as f64
    };

    let sr = sample_rate as f64;
    let win_frames = ((sample_rate as u64 * 20) / 1000).max(1) as usize;
    let min_partial_frames = (win_frames / 4).max(1);

    let mut intervals = Vec::new();
    let mut silent_start: Option<usize> = None;

    let mut pos = 0_usize;
    while pos < total_frames {
        let end = (pos + win_frames).min(total_frames);
        let count = end - pos;
        if count < min_partial_frames {
            break;
        }

        let mut sum_sq = 0.0_f64;
        for f in pos..end {
            let l = sanitize(stereo_interleaved[f * 2]) as f64;
            let r = sanitize(stereo_interleaved[f * 2 + 1]) as f64;
            sum_sq += l * l + r * r;
        }
        let rms = (sum_sq / (2 * count) as f64).sqrt();

        if let Some(start_f) = silent_start {
            if rms > close_lin {
                push_if_qualifies(start_f, pos, sr, min_dur, padding, &mut intervals);
                silent_start = None;
            }
        } else if rms <= open_lin {
            silent_start = Some(pos);
        }

        pos = end;
    }

    if let Some(start_f) = silent_start {
        push_if_qualifies(start_f, pos, sr, min_dur, padding, &mut intervals);
    }

    intervals
}

fn push_if_qualifies(
    start_frame: usize,
    end_frame: usize,
    sr: f64,
    min_dur: f64,
    padding: f64,
    out: &mut Vec<(Time, Time)>,
) {
    let start_s = start_frame as f64 / sr;
    let end_s = end_frame as f64 / sr;
    if end_s - start_s + 1e-9 < min_dur {
        return;
    }
    let trimmed_start = start_s + padding;
    let trimmed_end = end_s - padding;
    if trimmed_end > trimmed_start {
        let t_start = Time::from_secs_f64(trimmed_start);
        let t_end = Time::from_secs_f64(trimmed_end);
        if t_end > t_start {
            if let Some(&(_, prev_end)) = out.last()
                && t_start < prev_end
            {
                if t_end > prev_end {
                    out.push((prev_end, t_end));
                }
                return;
            }
            out.push((t_start, t_end));
        }
    }
}

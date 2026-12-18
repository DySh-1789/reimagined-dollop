use crate::dsp::{BiquadCoeffs, StereoBiquad};
use std::f64::consts::PI;

const SILENCE_FLOOR_LUFS: f32 = -120.0;
const SILENCE_FLOOR_DBTP: f32 = -120.0;
const ABSOLUTE_GATE_LUFS: f64 = -70.0;
const HIST_MIN_LUFS: f64 = -70.0;
const HIST_RES_LU: f64 = 0.1;
const HIST_BINS: usize = 900; // [-70.0, +20.0) LUFS at 0.1 LU resolution
const TP_PHASES: usize = 4;
const TP_TAPS: usize = 12;

/// Integrated loudness (ITU-R BS.1770 / EBU R128) and true-peak measurement summary.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct LoudnessStats {
    pub integrated_lufs: f32,
    pub true_peak_dbtp: f32,
    pub suggested_gain_db: f32,
}

impl Default for LoudnessStats {
    fn default() -> Self {
        Self {
            integrated_lufs: SILENCE_FLOOR_LUFS,
            true_peak_dbtp: SILENCE_FLOOR_DBTP,
            suggested_gain_db: 0.0,
        }
    }
}

#[inline(always)]
fn sanitize(x: f32) -> f32 {
    if x.is_finite() { x } else { 0.0 }
}

/// Builds a 4-phase × 12-tap (48-tap) Blackman-windowed sinc polyphase FIR bank
/// normalized to unity DC gain per phase (ITU-R BS.1770-4 style 4× oversampling).
fn build_true_peak_fir() -> [[f64; TP_TAPS]; TP_PHASES] {
    let mut bank = [[0.0_f64; TP_TAPS]; TP_PHASES];
    let center = (TP_TAPS / 2 - 1) as f64;
    let half = TP_TAPS as f64 * 0.5;

    for (p, taps) in bank.iter_mut().enumerate() {
        let frac = p as f64 / TP_PHASES as f64;
        let mut sum = 0.0_f64;
        for (k, tap) in taps.iter_mut().enumerate() {
            let x = (k as f64 - center) - frac;
            let sinc = if x.abs() < 1e-12 {
                1.0
            } else {
                (PI * x).sin() / (PI * x)
            };
            let window = if x.abs() < half {
                let u = PI * x / half;
                0.42 + 0.5 * u.cos() + 0.08 * (2.0 * u).cos()
            } else {
                0.0
            };
            let w = sinc * window;
            *tap = w;
            sum += w;
        }
        if sum.abs() > 1e-12 {
            let inv = 1.0 / sum;
            for tap in taps.iter_mut() {
                *tap *= inv;
            }
        }
    }
    bank
}

#[inline]
fn eval_polyphase_peak(hist: &[f32], fir: &[[f64; TP_TAPS]; TP_PHASES]) -> f32 {
    let mut max_p = 0.0_f32;
    for taps in fir.iter().skip(1) {
        let mut acc = 0.0_f64;
        for (&s, &h) in hist.iter().zip(taps.iter()) {
            acc += s as f64 * h;
        }
        let v = acc.abs() as f32;
        if v.is_finite() && v > max_p {
            max_p = v;
        }
    }
    max_p
}

/// Builds the two-stage ITU-R BS.1770 K-weighting biquad filter pair for `sample_rate`.
/// Uses exact BS.1770-4 coefficients at 48 kHz and bilinear-matched filters at other rates.
fn k_weighting_filters(sample_rate: u32) -> (StereoBiquad, StereoBiquad) {
    if sample_rate == 48_000 {
        let pre = BiquadCoeffs {
            b0: 1.535_124_9,
            b1: -2.691_696_2,
            b2: 1.198_392_9,
            a1: -1.690_659_3,
            a2: 0.732_480_8,
        };
        let rlb = BiquadCoeffs {
            b0: 1.0,
            b1: -2.0,
            b2: 1.0,
            a1: -1.990_047_5,
            a2: 0.990_072_26,
        };
        return (StereoBiquad::new(pre), StereoBiquad::new(rlb));
    }

    let sr = sample_rate as f64;

    // Stage 1: ITU-R BS.1770 acoustic shelf (~1681.97 Hz, +4.0 dB, Q = 0.707175).
    let pre = {
        let fc = 1_681.974_450_955_533_f64.min(sr * 0.45);
        let q = 0.707_175_236_955_419_6_f64;
        let db = 3.999_843_853_973_347_f64;
        let k = (PI * fc / sr).tan();
        let vh = 10.0_f64.powf(db / 20.0);
        let vb = vh.powf(0.499_666_774_154_541_6);
        let a0 = 1.0 + k / q + k * k;
        let b0 = (vh + vb * k / q + k * k) / a0;
        let b1 = 2.0 * (k * k - vh) / a0;
        let b2 = (vh - vb * k / q + k * k) / a0;
        let a1 = 2.0 * (k * k - 1.0) / a0;
        let a2 = (1.0 - k / q + k * k) / a0;
        BiquadCoeffs {
            b0: b0 as f32,
            b1: b1 as f32,
            b2: b2 as f32,
            a1: a1 as f32,
            a2: a2 as f32,
        }
    };

    // Stage 2: RLB high-pass (~38.135 Hz, Q = 0.500327).
    let rlb = {
        let fc = 38.135_470_876_024_44_f64.min(sr * 0.45);
        let q = 0.500_327_037_323_877_3_f64;
        let k = (PI * fc / sr).tan();
        let a0 = 1.0 + k / q + k * k;
        let b0 = 1.0;
        let b1 = -2.0;
        let b2 = 1.0;
        let a1 = 2.0 * (k * k - 1.0) / a0;
        let a2 = (1.0 - k / q + k * k) / a0;
        BiquadCoeffs {
            b0: (b0 / a0) as f32,
            b1: (b1 / a0) as f32,
            b2: (b2 / a0) as f32,
            a1: a1 as f32,
            a2: a2 as f32,
        }
    };

    (StereoBiquad::new(pre), StereoBiquad::new(rlb))
}

#[inline]
fn record_gated_block(
    z: f64,
    hist_count: &mut [u64; HIST_BINS],
    hist_energy: &mut [f64; HIST_BINS],
    abs_sum: &mut f64,
    abs_count: &mut u64,
) {
    if z <= 1e-12 || !z.is_finite() {
        return;
    }
    let lufs = -0.691 + 10.0 * z.log10();
    if lufs > ABSOLUTE_GATE_LUFS {
        *abs_sum += z;
        *abs_count += 1;
        let idx = (((lufs - HIST_MIN_LUFS) / HIST_RES_LU).floor() as isize)
            .clamp(0, (HIST_BINS - 1) as isize) as usize;
        hist_count[idx] += 1;
        hist_energy[idx] += z;
    }
}

/// Measures integrated loudness (LUFS via K-weighting + streaming O(1)-memory ITU-R BS.1770
/// 400 ms / 75% overlap gating using a fixed 900-bucket histogram), 4× 12-tap windowed-sinc
/// polyphase FIR true peak (dBTP), and recommended normalization gain towards `target_lufs`.
///
/// Strictly O(1) memory with zero heap allocations regardless of input length.
pub fn measure_loudness(
    stereo_interleaved: &[f32],
    sample_rate: u32,
    target_lufs: f32,
) -> LoudnessStats {
    let frames = stereo_interleaved.len() / 2;
    if frames == 0 || sample_rate < 1_000 {
        return LoudnessStats::default();
    }

    let (mut pre, mut rlb) = k_weighting_filters(sample_rate);
    let fir = build_true_peak_fir();

    // Doubled delay lines avoid rotate_left memmove per sample while keeping contiguous slices.
    let mut hl = [0.0_f32; TP_TAPS * 2];
    let mut hr = [0.0_f32; TP_TAPS * 2];
    let mut hpos = 0_usize;
    let mut peak_lin = 0.0_f32;

    let step_frames = ((sample_rate as u64 * 100) / 1000).max(1) as usize;
    let block_frames = step_frames * 4;
    let inv_block_frames = 1.0 / block_frames as f64;

    let mut slot_energy = [0.0_f64; 4];
    let mut slot_idx = 0_usize;
    let mut slot_fill = 0_usize;
    let mut slots_completed = 0_usize;
    let mut total_energy = 0.0_f64;

    let mut hist_count = [0_u64; HIST_BINS];
    let mut hist_energy = [0.0_f64; HIST_BINS];
    let mut abs_sum = 0.0_f64;
    let mut abs_count = 0_u64;

    for i in 0..frames {
        let l = sanitize(stereo_interleaved[i * 2]);
        let r = sanitize(stereo_interleaved[i * 2 + 1]);
        peak_lin = peak_lin.max(l.abs()).max(r.abs());

        hl[hpos] = l;
        hl[hpos + TP_TAPS] = l;
        hr[hpos] = r;
        hr[hpos + TP_TAPS] = r;
        hpos += 1;
        if hpos == TP_TAPS {
            hpos = 0;
        }

        peak_lin = peak_lin.max(eval_polyphase_peak(&hl[hpos..hpos + TP_TAPS], &fir));
        peak_lin = peak_lin.max(eval_polyphase_peak(&hr[hpos..hpos + TP_TAPS], &fir));

        let (pl, pr) = pre.process_frame(l, r);
        let (kl, kr) = rlb.process_frame(pl, pr);
        let e = (kl as f64) * (kl as f64) + (kr as f64) * (kr as f64);
        let e = if e.is_finite() { e } else { 0.0 };

        total_energy += e;
        slot_energy[slot_idx] += e;
        slot_fill += 1;

        if slot_fill == step_frames {
            slots_completed += 1;
            if slots_completed >= 4 {
                let sum_e = slot_energy[0] + slot_energy[1] + slot_energy[2] + slot_energy[3];
                record_gated_block(
                    sum_e * inv_block_frames,
                    &mut hist_count,
                    &mut hist_energy,
                    &mut abs_sum,
                    &mut abs_count,
                );
            }
            slot_idx = (slot_idx + 1) & 3;
            slot_energy[slot_idx] = 0.0;
            slot_fill = 0;
        }
    }

    // Exact tail padding: flush TP_TAPS - 1 zeros so final inter-sample peaks at EOF are never dropped.
    for _ in 0..(TP_TAPS - 1) {
        hl[hpos] = 0.0;
        hl[hpos + TP_TAPS] = 0.0;
        hr[hpos] = 0.0;
        hr[hpos + TP_TAPS] = 0.0;
        hpos += 1;
        if hpos == TP_TAPS {
            hpos = 0;
        }

        peak_lin = peak_lin.max(eval_polyphase_peak(&hl[hpos..hpos + TP_TAPS], &fir));
        peak_lin = peak_lin.max(eval_polyphase_peak(&hr[hpos..hpos + TP_TAPS], &fir));
    }

    let true_peak_dbtp = if peak_lin <= 1e-9 || !peak_lin.is_finite() {
        SILENCE_FLOOR_DBTP
    } else {
        (20.0 * peak_lin.log10()).max(SILENCE_FLOOR_DBTP)
    };

    // Short clip (< 400 ms): fall back to single full-clip mean-square block.
    if slots_completed < 4 {
        record_gated_block(
            total_energy / frames as f64,
            &mut hist_count,
            &mut hist_energy,
            &mut abs_sum,
            &mut abs_count,
        );
    }

    if abs_count == 0 {
        return LoudnessStats {
            integrated_lufs: SILENCE_FLOOR_LUFS,
            true_peak_dbtp,
            suggested_gain_db: 0.0,
        };
    }

    let ungated_mean = abs_sum / abs_count as f64;
    let rel_threshold = -0.691 + 10.0 * ungated_mean.log10() - 10.0;

    // Stage 2: Relative gate at (ungated_lufs - 10 LU) using the fixed 900-bucket histogram.
    let mut rel_sum = 0.0_f64;
    let mut rel_count = 0_u64;
    for b in 0..HIST_BINS {
        let count = hist_count[b];
        if count == 0 {
            continue;
        }
        let bin_center_lufs = HIST_MIN_LUFS + (b as f64 + 0.5) * HIST_RES_LU;
        if bin_center_lufs > rel_threshold {
            rel_sum += hist_energy[b];
            rel_count += count;
        }
    }

    let final_z = if rel_count > 0 {
        rel_sum / rel_count as f64
    } else {
        ungated_mean
    };

    let integrated_lufs = if final_z > 1e-12 && final_z.is_finite() {
        ((-0.691 + 10.0 * final_z.log10()) as f32).max(SILENCE_FLOOR_LUFS)
    } else {
        SILENCE_FLOOR_LUFS
    };

    let suggested_gain_db =
        if target_lufs.is_finite() && integrated_lufs.is_finite() && integrated_lufs > -70.0 {
            (target_lufs - integrated_lufs).clamp(-24.0, 24.0)
        } else {
            0.0
        };

    LoudnessStats {
        integrated_lufs,
        true_peak_dbtp,
        suggested_gain_db,
    }
}

use crate::dsp::{BiquadCoeffs, StereoBiquad};
use std::f64::consts::PI;

const SILENCE_FLOOR_LUFS: f32 = -120.0;
const SILENCE_FLOOR_DBTP: f32 = -120.0;
const ABSOLUTE_GATE_LUFS: f64 = -70.0;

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

/// Evaluates Catmull-Rom 4-point cubic interpolation at `t in (0, 1)` to estimate inter-sample peaks.
#[inline]
fn catmull_rom(y0: f32, y1: f32, y2: f32, y3: f32, t: f32) -> f32 {
    let t2 = t * t;
    let t3 = t2 * t;
    0.5 * ((2.0 * y1)
        + (-y0 + y2) * t
        + (2.0 * y0 - 5.0 * y1 + 4.0 * y2 - y3) * t2
        + (-y0 + 3.0 * y1 - 3.0 * y2 + y3) * t3)
}

/// Measures integrated loudness (LUFS via K-weighting + ITU-R BS.1770 400 ms / 75% overlap gating),
/// 4x interpolated true peak (dBTP), and recommended normalization gain towards `target_lufs`.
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
    let mut k_energy = Vec::with_capacity(frames);
    let mut peak_lin = 0.0_f32;

    // Track 4-sample history per channel for 4x inter-sample true-peak estimation.
    let mut hl = [0.0_f32; 4];
    let mut hr = [0.0_f32; 4];

    for i in 0..frames {
        let l = sanitize(stereo_interleaved[i * 2]);
        let r = sanitize(stereo_interleaved[i * 2 + 1]);
        peak_lin = peak_lin.max(l.abs()).max(r.abs());

        hl = [hl[1], hl[2], hl[3], l];
        hr = [hr[1], hr[2], hr[3], r];
        if i >= 3 {
            for t in [0.25_f32, 0.5_f32, 0.75_f32] {
                let pl = catmull_rom(hl[0], hl[1], hl[2], hl[3], t).abs();
                let pr = catmull_rom(hr[0], hr[1], hr[2], hr[3], t).abs();
                if pl.is_finite() {
                    peak_lin = peak_lin.max(pl);
                }
                if pr.is_finite() {
                    peak_lin = peak_lin.max(pr);
                }
            }
        }

        let (pl, pr) = pre.process_frame(l, r);
        let (kl, kr) = rlb.process_frame(pl, pr);
        let e = (kl as f64) * (kl as f64) + (kr as f64) * (kr as f64);
        k_energy.push(if e.is_finite() { e } else { 0.0 });
    }

    // Flush trailing 2 zero-padded samples so the final inter-sample intervals at EOF are evaluated.
    if frames >= 2 {
        for _ in 0..2 {
            hl = [hl[1], hl[2], hl[3], 0.0];
            hr = [hr[1], hr[2], hr[3], 0.0];
            for t in [0.25_f32, 0.5_f32, 0.75_f32] {
                let pl = catmull_rom(hl[0], hl[1], hl[2], hl[3], t).abs();
                let pr = catmull_rom(hr[0], hr[1], hr[2], hr[3], t).abs();
                if pl.is_finite() {
                    peak_lin = peak_lin.max(pl);
                }
                if pr.is_finite() {
                    peak_lin = peak_lin.max(pr);
                }
            }
        }
    }

    let true_peak_dbtp = if peak_lin <= 1e-9 || !peak_lin.is_finite() {
        SILENCE_FLOOR_DBTP
    } else {
        (20.0 * peak_lin.log10()).max(SILENCE_FLOOR_DBTP)
    };

    // Prefix sum for O(1) 400 ms gating block mean-square energy queries.
    let mut prefix = Vec::with_capacity(frames + 1);
    prefix.push(0.0_f64);
    let mut acc = 0.0_f64;
    for &e in &k_energy {
        acc += e;
        prefix.push(acc);
    }

    let block_frames = ((sample_rate as u64 * 400) / 1000).max(1) as usize;
    let step_frames = ((sample_rate as u64 * 100) / 1000).max(1) as usize;

    let mut block_z = Vec::new();
    if frames >= block_frames {
        let mut start = 0;
        while start + block_frames <= frames {
            let sum_e = (prefix[start + block_frames] - prefix[start]).max(0.0);
            let z = sum_e / block_frames as f64;
            block_z.push(z);
            start += step_frames;
        }
    } else {
        // Short clip (< 400 ms): fall back to single full-clip RMS block.
        let z = acc / frames as f64;
        block_z.push(z);
    }

    // Stage 1: Absolute gate at -70 LUFS.
    let mut abs_sum = 0.0_f64;
    let mut abs_count = 0_usize;
    for &z in &block_z {
        if z > 1e-12 {
            let lufs = -0.691 + 10.0 * z.log10();
            if lufs > ABSOLUTE_GATE_LUFS {
                abs_sum += z;
                abs_count += 1;
            }
        }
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

    // Stage 2: Relative gate at (ungated_lufs - 10 LU).
    let mut rel_sum = 0.0_f64;
    let mut rel_count = 0_usize;
    for &z in &block_z {
        if z > 1e-12 {
            let lufs = -0.691 + 10.0 * z.log10();
            if lufs > ABSOLUTE_GATE_LUFS && lufs > rel_threshold {
                rel_sum += z;
                rel_count += 1;
            }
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

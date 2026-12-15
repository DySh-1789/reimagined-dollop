use kadr_core::{ClipAudioDsp, Time};
use std::f64::consts::{PI, SQRT_2};

const MIN_FREQ_HZ: f64 = 10.0;
const DENORMAL_FLOOR: f32 = 1e-24;
const LINEAR_FLOOR: f32 = 1e-6;

#[inline(always)]
fn sanitize(x: f32) -> f32 {
    if x.is_finite() { x } else { 0.0 }
}

#[inline(always)]
fn flush_denormal(x: f32) -> f32 {
    if x.is_finite() && x.abs() >= DENORMAL_FLOOR {
        x
    } else {
        0.0
    }
}

/// Normalized second-order IIR (biquad) filter coefficients (`a0 = 1`).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct BiquadCoeffs {
    pub b0: f32,
    pub b1: f32,
    pub b2: f32,
    pub a1: f32,
    pub a2: f32,
}

impl BiquadCoeffs {
    pub const IDENTITY: Self = Self {
        b0: 1.0,
        b1: 0.0,
        b2: 0.0,
        a1: 0.0,
        a2: 0.0,
    };

    /// RBJ Audio EQ Cookbook low-shelf filter (`S = 1.0`).
    pub fn low_shelf(freq_hz: f32, sample_rate: u32, gain_db: f32) -> Self {
        if sample_rate == 0 || !freq_hz.is_finite() || !gain_db.is_finite() || gain_db.abs() < 1e-4
        {
            return Self::IDENTITY;
        }
        let sr = sample_rate as f64;
        let max_f = sr * 0.45;
        if max_f <= 0.0 {
            return Self::IDENTITY;
        }
        let f = (freq_hz as f64).clamp(MIN_FREQ_HZ.min(max_f), max_f);
        let db = (gain_db as f64).clamp(-24.0, 24.0);
        let a = 10.0_f64.powf(db / 40.0);
        let w0 = 2.0 * PI * f / sr;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let alpha = sin_w0 / SQRT_2;
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;

        let b0 = a * ((a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha);
        let b1 = 2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0);
        let b2 = a * ((a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha);
        let a0 = (a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha;
        let a1 = -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0);
        let a2 = (a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha;

        Self::from_unnormalized(b0, b1, b2, a0, a1, a2)
    }

    /// RBJ Audio EQ Cookbook peaking EQ filter.
    pub fn peaking(freq_hz: f32, sample_rate: u32, q: f32, gain_db: f32) -> Self {
        if sample_rate == 0
            || !freq_hz.is_finite()
            || !q.is_finite()
            || !gain_db.is_finite()
            || gain_db.abs() < 1e-4
        {
            return Self::IDENTITY;
        }
        let sr = sample_rate as f64;
        let max_f = sr * 0.45;
        if max_f <= 0.0 {
            return Self::IDENTITY;
        }
        let f = (freq_hz as f64).clamp(MIN_FREQ_HZ.min(max_f), max_f);
        let q_clamped = (q as f64).clamp(0.1, 20.0);
        let db = (gain_db as f64).clamp(-24.0, 24.0);
        let a = 10.0_f64.powf(db / 40.0);
        let w0 = 2.0 * PI * f / sr;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q_clamped);

        let b0 = 1.0 + alpha * a;
        let b1 = -2.0 * cos_w0;
        let b2 = 1.0 - alpha * a;
        let a0 = 1.0 + alpha / a;
        let a1 = -2.0 * cos_w0;
        let a2 = 1.0 - alpha / a;

        Self::from_unnormalized(b0, b1, b2, a0, a1, a2)
    }

    /// RBJ Audio EQ Cookbook high-shelf filter (`S = 1.0`).
    pub fn high_shelf(freq_hz: f32, sample_rate: u32, gain_db: f32) -> Self {
        if sample_rate == 0 || !freq_hz.is_finite() || !gain_db.is_finite() || gain_db.abs() < 1e-4
        {
            return Self::IDENTITY;
        }
        let sr = sample_rate as f64;
        let max_f = sr * 0.45;
        if max_f <= 0.0 {
            return Self::IDENTITY;
        }
        let f = (freq_hz as f64).clamp(MIN_FREQ_HZ.min(max_f), max_f);
        let db = (gain_db as f64).clamp(-24.0, 24.0);
        let a = 10.0_f64.powf(db / 40.0);
        let w0 = 2.0 * PI * f / sr;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let alpha = sin_w0 / SQRT_2;
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;

        let b0 = a * ((a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha);
        let b1 = -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0);
        let b2 = a * ((a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha);
        let a0 = (a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha;
        let a1 = 2.0 * ((a - 1.0) - (a + 1.0) * cos_w0);
        let a2 = (a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha;

        Self::from_unnormalized(b0, b1, b2, a0, a1, a2)
    }

    #[inline]
    fn from_unnormalized(b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) -> Self {
        if !a0.is_finite() || a0.abs() < 1e-12 {
            return Self::IDENTITY;
        }
        let inv = 1.0 / a0;
        let out = Self {
            b0: (b0 * inv) as f32,
            b1: (b1 * inv) as f32,
            b2: (b2 * inv) as f32,
            a1: (a1 * inv) as f32,
            a2: (a2 * inv) as f32,
        };
        if out.b0.is_finite()
            && out.b1.is_finite()
            && out.b2.is_finite()
            && out.a1.is_finite()
            && out.a2.is_finite()
        {
            out
        } else {
            Self::IDENTITY
        }
    }
}

impl Default for BiquadCoeffs {
    fn default() -> Self {
        Self::IDENTITY
    }
}

/// Real-time safe stereo biquad filter using Transposed Direct Form II (0 allocations).
#[derive(Copy, Clone, Debug)]
pub struct StereoBiquad {
    coeffs: BiquadCoeffs,
    z1_l: f32,
    z2_l: f32,
    z1_r: f32,
    z2_r: f32,
}

impl StereoBiquad {
    pub fn new(coeffs: BiquadCoeffs) -> Self {
        Self {
            coeffs,
            z1_l: 0.0,
            z2_l: 0.0,
            z1_r: 0.0,
            z2_r: 0.0,
        }
    }

    pub fn coeffs(&self) -> BiquadCoeffs {
        self.coeffs
    }

    pub fn set_coeffs(&mut self, coeffs: BiquadCoeffs) {
        self.coeffs = coeffs;
    }

    pub fn reset(&mut self) {
        self.z1_l = 0.0;
        self.z2_l = 0.0;
        self.z1_r = 0.0;
        self.z2_r = 0.0;
    }

    #[inline]
    pub fn process_frame(&mut self, l: f32, r: f32) -> (f32, f32) {
        let xl = sanitize(l);
        let xr = sanitize(r);
        let c = self.coeffs;

        let yl = c.b0 * xl + self.z1_l;
        self.z1_l = flush_denormal(c.b1 * xl - c.a1 * yl + self.z2_l);
        self.z2_l = flush_denormal(c.b2 * xl - c.a2 * yl);

        let yr = c.b0 * xr + self.z1_r;
        self.z1_r = flush_denormal(c.b1 * xr - c.a1 * yr + self.z2_r);
        self.z2_r = flush_denormal(c.b2 * xr - c.a2 * yr);

        (flush_denormal(yl), flush_denormal(yr))
    }

    /// Processes interleaved stereo `[L0, R0, L1, R1, ...]` in-place with zero allocations.
    pub fn process_interleaved(&mut self, buf: &mut [f32]) {
        for frame in buf.as_chunks_mut::<2>().0 {
            let (yl, yr) = self.process_frame(frame[0], frame[1]);
            frame[0] = yl;
            frame[1] = yr;
        }
    }
}

/// Evaluates smooth cosine S-curve (`0.5 - 0.5 * cos(pi * u)`) clip fade-in / fade-out gain.
/// Click-free at boundaries and safe when fade-in and fade-out overlap.
#[inline]
pub fn eval_fade_gain(local_t: Time, clip_duration: Time, fade_in: Time, fade_out: Time) -> f32 {
    if clip_duration <= Time::ZERO {
        return 1.0;
    }
    let mut gain = 1.0_f64;

    if fade_in > Time::ZERO && local_t < fade_in {
        let u = (local_t.as_secs_f64() / fade_in.as_secs_f64()).clamp(0.0, 1.0);
        gain *= 0.5 - 0.5 * (PI * u).cos();
    }

    if fade_out > Time::ZERO {
        let rem = Time(clip_duration.0.saturating_sub(local_t.0));
        if rem < fade_out {
            let u = (rem.as_secs_f64() / fade_out.as_secs_f64()).clamp(0.0, 1.0);
            gain *= 0.5 - 0.5 * (PI * u).cos();
        }
    }

    gain.clamp(0.0, 1.0) as f32
}

/// Applies clip-level 3-band EQ (if `dsp.has_eq()`) and Noise Gate + Compressor
/// (if `dsp.has_dynamics()`) in-place on interleaved stereo samples.
///
/// Strictly RT-safe: performs zero heap allocations.
pub fn process_block_dsp(buf: &mut [f32], sample_rate: u32, dsp: &ClipAudioDsp) {
    if buf.len() < 2 || sample_rate == 0 || dsp.is_default() {
        return;
    }

    if dsp.has_eq() {
        if dsp.low_db.is_finite() && dsp.low_db.abs() > 1e-3 {
            let mut low =
                StereoBiquad::new(BiquadCoeffs::low_shelf(120.0, sample_rate, dsp.low_db));
            low.process_interleaved(buf);
        }
        if dsp.mid_db.is_finite() && dsp.mid_db.abs() > 1e-3 {
            let mut mid =
                StereoBiquad::new(BiquadCoeffs::peaking(1000.0, sample_rate, 1.0, dsp.mid_db));
            mid.process_interleaved(buf);
        }
        if dsp.high_db.is_finite() && dsp.high_db.abs() > 1e-3 {
            let mut high =
                StereoBiquad::new(BiquadCoeffs::high_shelf(8000.0, sample_rate, dsp.high_db));
            high.process_interleaved(buf);
        }
    }

    if dsp.has_dynamics() {
        let sr = sample_rate as f32;
        let env_attack = (-1.0 / (0.005 * sr)).exp();
        let env_release = (-1.0 / (0.060 * sr)).exp();
        let gr_attack = (-1.0 / (0.004 * sr)).exp();
        let gr_release = (-1.0 / (0.080 * sr)).exp();

        let gate_active = dsp.gate_threshold_db.is_finite() && dsp.gate_threshold_db > -79.9;
        let gate_thresh = dsp.gate_threshold_db.clamp(-80.0, 0.0);

        let comp_active = dsp.comp_ratio.is_finite()
            && dsp.comp_ratio > 1.01
            && dsp.comp_threshold_db.is_finite();
        let comp_thresh = dsp.comp_threshold_db.clamp(-60.0, 0.0);
        let comp_ratio = dsp.comp_ratio.clamp(1.0, 20.0);

        if !gate_active && !comp_active {
            return;
        }

        // Seed envelope from first frame so steady signals above gate threshold do not dip at frame 0.
        let mut env = sanitize(buf[0]).abs().max(sanitize(buf[1]).abs());
        let mut gain = 1.0_f32;

        for frame in buf.as_chunks_mut::<2>().0 {
            let l = sanitize(frame[0]);
            let r = sanitize(frame[1]);
            let peak = l.abs().max(r.abs());

            let ec = if peak > env { env_attack } else { env_release };
            env = flush_denormal(ec * env + (1.0 - ec) * peak);

            let env_db = if env <= LINEAR_FLOOR {
                -120.0_f32
            } else {
                20.0 * env.log10()
            };

            let gate_target = if gate_active {
                if env_db >= gate_thresh {
                    1.0_f32
                } else if env_db <= gate_thresh - 6.0 {
                    0.0_f32
                } else {
                    let u = (env_db - (gate_thresh - 6.0)) / 6.0;
                    u * u
                }
            } else {
                1.0_f32
            };

            let comp_target = if comp_active && env_db > comp_thresh {
                let excess = env_db - comp_thresh;
                let reduced = comp_thresh + excess / comp_ratio;
                let gr_db = reduced - env_db;
                10.0_f32.powf(gr_db / 20.0)
            } else {
                1.0_f32
            };

            let target_gain = (gate_target * comp_target).clamp(0.0, 1.0);
            let gc = if target_gain < gain {
                gr_attack
            } else {
                gr_release
            };
            gain = flush_denormal(gc * gain + (1.0 - gc) * target_gain).clamp(0.0, 1.0);

            frame[0] = flush_denormal(l * gain);
            frame[1] = flush_denormal(r * gain);
        }
    }
}

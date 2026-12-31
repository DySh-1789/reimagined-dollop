use kadr_core::{ClipAudioDsp, Time};
use std::f64::consts::{PI, SQRT_2};

const MIN_FREQ_HZ: f64 = 10.0;
const DENORMAL_FLOOR: f32 = 1e-24;
const DENORMAL_FLOOR_F64: f64 = 1e-24;
const LINEAR_FLOOR: f32 = 1e-6;
const DB_PER_LOG2: f32 = 6.020_6;
const LOG2_OF_10_DIV_20: f32 = 0.166_096_4;

/// RAII guard enabling Flush-To-Zero (FTZ) and Denormals-Are-Zero (DAZ) on x86_64.
/// No-op on other architectures.
#[cfg(target_arch = "x86_64")]
struct FtzDazGuard {
    prev_mxcsr: u32,
}

#[cfg(target_arch = "x86_64")]
#[allow(deprecated)]
impl FtzDazGuard {
    #[inline(always)]
    fn new() -> Self {
        // SAFETY: MXCSR is a thread-local control register on x86_64 where SSE is baseline.
        let prev_mxcsr = unsafe { std::arch::x86_64::_mm_getcsr() };
        let desired = prev_mxcsr | 0x8040;
        if desired != prev_mxcsr {
            unsafe { std::arch::x86_64::_mm_setcsr(desired) };
        }
        Self { prev_mxcsr }
    }
}

#[cfg(target_arch = "x86_64")]
#[allow(deprecated)]
impl Drop for FtzDazGuard {
    #[inline(always)]
    fn drop(&mut self) {
        // SAFETY: Restores the exact MXCSR value captured in `new()`.
        let cur = unsafe { std::arch::x86_64::_mm_getcsr() };
        if cur != self.prev_mxcsr {
            unsafe { std::arch::x86_64::_mm_setcsr(self.prev_mxcsr) };
        }
    }
}

#[cfg(not(target_arch = "x86_64"))]
struct FtzDazGuard;

#[cfg(not(target_arch = "x86_64"))]
impl FtzDazGuard {
    #[inline(always)]
    fn new() -> Self {
        Self
    }
}

/// Fast IEEE-754 bit-trick base-2 logarithm (`error < 0.001 dB`).
/// Safely clamps zero, subnormal, and non-finite inputs.
#[inline(always)]
fn fast_log2(x: f32) -> f32 {
    if !x.is_finite() || x <= LINEAR_FLOOR {
        return -19.931_568;
    }
    let bits = x.to_bits();
    let mut e = ((bits >> 23) as i32) - 127;
    let mut m = f32::from_bits((bits & 0x007F_FFFF) | 0x3F80_0000);
    if m > std::f32::consts::SQRT_2 {
        m *= 0.5;
        e += 1;
    }
    let t = (m - 1.0) / (m + 1.0);
    let t2 = t * t;
    let p = (((1.0 / 7.0) * t2 + (1.0 / 5.0)) * t2 + (1.0 / 3.0)) * t2 + 1.0;
    e as f32 + (2.0 * std::f32::consts::LOG2_E) * t * p
}

/// Fast IEEE-754 bit-trick base-2 exponential (`error < 0.001 dB`).
/// Clamps exponent to `[-126.0, 126.0]` to prevent NaN, Inf, and subnormals.
#[inline(always)]
fn fast_exp2(y: f32) -> f32 {
    if !y.is_finite() {
        return if y.is_sign_negative() { 0.0 } else { 1.0 };
    }
    let yc = y.clamp(-126.0, 126.0);
    let k = yc.round_ties_even();
    let ki = k as i32;
    let u = (yc - k) * std::f32::consts::LN_2;
    let p =
        (((((1.0 / 120.0) * u + (1.0 / 24.0)) * u + (1.0 / 6.0)) * u + 0.5) * u + 1.0) * u + 1.0;
    let scale = f32::from_bits(((ki + 127) as u32) << 23);
    p * scale
}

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

#[inline(always)]
fn flush_denormal_f64(x: f64) -> f64 {
    if x.is_finite() && x.abs() >= DENORMAL_FLOOR_F64 {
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
/// Uses `f64` internally for coefficients and delay state to preserve low-frequency precision
/// at high sample rates (96–192 kHz).
#[derive(Copy, Clone, Debug)]
pub struct StereoBiquad {
    coeffs: BiquadCoeffs,
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1_l: f64,
    z2_l: f64,
    z1_r: f64,
    z2_r: f64,
}

impl StereoBiquad {
    pub fn new(coeffs: BiquadCoeffs) -> Self {
        Self {
            coeffs,
            b0: coeffs.b0 as f64,
            b1: coeffs.b1 as f64,
            b2: coeffs.b2 as f64,
            a1: coeffs.a1 as f64,
            a2: coeffs.a2 as f64,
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
        self.b0 = coeffs.b0 as f64;
        self.b1 = coeffs.b1 as f64;
        self.b2 = coeffs.b2 as f64;
        self.a1 = coeffs.a1 as f64;
        self.a2 = coeffs.a2 as f64;
    }

    pub fn reset(&mut self) {
        self.z1_l = 0.0;
        self.z2_l = 0.0;
        self.z1_r = 0.0;
        self.z2_r = 0.0;
    }

    #[inline]
    pub fn process_frame(&mut self, l: f32, r: f32) -> (f32, f32) {
        let xl = sanitize(l) as f64;
        let xr = sanitize(r) as f64;

        let yl = self.b0 * xl + self.z1_l;
        self.z1_l = flush_denormal_f64(self.b1 * xl - self.a1 * yl + self.z2_l);
        self.z2_l = flush_denormal_f64(self.b2 * xl - self.a2 * yl);

        let yr = self.b0 * xr + self.z1_r;
        self.z1_r = flush_denormal_f64(self.b1 * xr - self.a1 * yr + self.z2_r);
        self.z2_r = flush_denormal_f64(self.b2 * xr - self.a2 * yr);

        (flush_denormal(yl as f32), flush_denormal(yr as f32))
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

/// Stateful per-clip DSP processor that persists 3-band biquad filter state and dynamics
/// envelope/gain across consecutive audio blocks for click-free streaming playback.
#[derive(Clone, Debug)]
pub struct ClipDspState {
    low: StereoBiquad,
    mid: StereoBiquad,
    high: StereoBiquad,
    env: f32,
    gain: f32,
    seeded: bool,
    last_sr: u32,
    last_low_db: f32,
    last_mid_db: f32,
    last_high_db: f32,
}

impl ClipDspState {
    /// Initializes persistent filter coefficients and dynamics state for `sample_rate` and `dsp`.
    pub fn new(sample_rate: u32, dsp: &ClipAudioDsp) -> Self {
        let low = if sample_rate > 0 && dsp.low_db.is_finite() && dsp.low_db.abs() > 1e-3 {
            StereoBiquad::new(BiquadCoeffs::low_shelf(120.0, sample_rate, dsp.low_db))
        } else {
            StereoBiquad::new(BiquadCoeffs::IDENTITY)
        };
        let mid = if sample_rate > 0 && dsp.mid_db.is_finite() && dsp.mid_db.abs() > 1e-3 {
            StereoBiquad::new(BiquadCoeffs::peaking(1000.0, sample_rate, 1.0, dsp.mid_db))
        } else {
            StereoBiquad::new(BiquadCoeffs::IDENTITY)
        };
        let high = if sample_rate > 0 && dsp.high_db.is_finite() && dsp.high_db.abs() > 1e-3 {
            StereoBiquad::new(BiquadCoeffs::high_shelf(8000.0, sample_rate, dsp.high_db))
        } else {
            StereoBiquad::new(BiquadCoeffs::IDENTITY)
        };
        Self {
            low,
            mid,
            high,
            env: 0.0,
            gain: 1.0,
            seeded: false,
            last_sr: sample_rate,
            last_low_db: dsp.low_db,
            last_mid_db: dsp.mid_db,
            last_high_db: dsp.high_db,
        }
    }

    fn sync_coeffs(&mut self, sample_rate: u32, dsp: &ClipAudioDsp) {
        let sr_changed = self.last_sr != sample_rate;
        if sr_changed {
            self.seeded = false;
            self.env = 0.0;
            self.gain = 1.0;
        }
        if sr_changed || self.last_low_db.to_bits() != dsp.low_db.to_bits() {
            let coeffs = if dsp.low_db.is_finite() && dsp.low_db.abs() > 1e-3 {
                BiquadCoeffs::low_shelf(120.0, sample_rate, dsp.low_db)
            } else {
                BiquadCoeffs::IDENTITY
            };
            self.low.set_coeffs(coeffs);
            if sr_changed {
                self.low.reset();
            }
            self.last_low_db = dsp.low_db;
        }
        if sr_changed || self.last_mid_db.to_bits() != dsp.mid_db.to_bits() {
            let coeffs = if dsp.mid_db.is_finite() && dsp.mid_db.abs() > 1e-3 {
                BiquadCoeffs::peaking(1000.0, sample_rate, 1.0, dsp.mid_db)
            } else {
                BiquadCoeffs::IDENTITY
            };
            self.mid.set_coeffs(coeffs);
            if sr_changed {
                self.mid.reset();
            }
            self.last_mid_db = dsp.mid_db;
        }
        if sr_changed || self.last_high_db.to_bits() != dsp.high_db.to_bits() {
            let coeffs = if dsp.high_db.is_finite() && dsp.high_db.abs() > 1e-3 {
                BiquadCoeffs::high_shelf(8000.0, sample_rate, dsp.high_db)
            } else {
                BiquadCoeffs::IDENTITY
            };
            self.high.set_coeffs(coeffs);
            if sr_changed {
                self.high.reset();
            }
            self.last_high_db = dsp.high_db;
        }
        self.last_sr = sample_rate;
    }

    /// Resets filter delay lines and dynamics envelope state without reallocating.
    pub fn reset(&mut self) {
        self.low.reset();
        self.mid.reset();
        self.high.reset();
        self.env = 0.0;
        self.gain = 1.0;
        self.seeded = false;
    }

    /// Processes an interleaved stereo block in-place, preserving filter and dynamics state
    /// across calls. Strictly RT-safe (zero heap allocations).
    pub fn process_interleaved(&mut self, buf: &mut [f32], sample_rate: u32, dsp: &ClipAudioDsp) {
        if dsp.is_default() {
            self.reset();
            return;
        }
        if buf.len() < 2 || sample_rate == 0 {
            return;
        }
        let _ftz = FtzDazGuard::new();
        self.sync_coeffs(sample_rate, dsp);

        if dsp.has_eq() {
            if dsp.low_db.is_finite() && dsp.low_db.abs() > 1e-3 {
                self.low.process_interleaved(buf);
            } else {
                self.low.reset();
            }
            if dsp.mid_db.is_finite() && dsp.mid_db.abs() > 1e-3 {
                self.mid.process_interleaved(buf);
            } else {
                self.mid.reset();
            }
            if dsp.high_db.is_finite() && dsp.high_db.abs() > 1e-3 {
                self.high.process_interleaved(buf);
            } else {
                self.high.reset();
            }
        } else {
            self.low.reset();
            self.mid.reset();
            self.high.reset();
        }

        if dsp.has_dynamics() {
            let sr = sample_rate as f64;
            let env_attack = (-1.0 / (0.005 * sr).max(1e-6)).exp() as f32;
            let env_release = (-1.0 / (0.060 * sr).max(1e-6)).exp() as f32;
            let gr_attack = (-1.0 / (0.004 * sr).max(1e-6)).exp() as f32;
            let gr_release = (-1.0 / (0.080 * sr).max(1e-6)).exp() as f32;

            let gate_active = dsp.gate_threshold_db.is_finite() && dsp.gate_threshold_db > -79.9;
            let gate_thresh = dsp.gate_threshold_db.clamp(-80.0, 0.0);

            let comp_active = dsp.comp_ratio.is_finite()
                && dsp.comp_ratio > 1.01
                && dsp.comp_threshold_db.is_finite();
            let comp_thresh = dsp.comp_threshold_db.clamp(-60.0, 0.0);
            let comp_ratio = dsp.comp_ratio.clamp(1.0, 20.0);

            if !gate_active && !comp_active {
                self.env = 0.0;
                self.gain = 1.0;
                self.seeded = false;
                return;
            }

            if !self.seeded {
                self.env = sanitize(buf[0]).abs().max(sanitize(buf[1]).abs());
                self.gain = 1.0;
                self.seeded = true;
            }

            let mut env = self.env;
            let mut gain = self.gain;

            for frame in buf.as_chunks_mut::<2>().0 {
                let l = sanitize(frame[0]);
                let r = sanitize(frame[1]);
                let peak = l.abs().max(r.abs());

                let ec = if peak > env { env_attack } else { env_release };
                env = flush_denormal(ec * env + (1.0 - ec) * peak);

                let env_db = if env <= LINEAR_FLOOR {
                    -120.0_f32
                } else {
                    DB_PER_LOG2 * fast_log2(env)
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
                    fast_exp2(gr_db * LOG2_OF_10_DIV_20)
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

            self.env = env;
            self.gain = gain;
        } else {
            self.env = 0.0;
            self.gain = 1.0;
            self.seeded = false;
        }
    }
}

/// Applies stateless per-block clip-level 3-band EQ (if `dsp.has_eq()`) and Noise Gate +
/// Compressor (if `dsp.has_dynamics()`) in-place on interleaved stereo samples.
///
/// Handles extreme sample rates safely by computing smoothing coefficients in `f64` and clamping
/// denominator terms. For click-free consecutive streaming blocks, use [`ClipDspState`] instead.
///
/// Strictly RT-safe: performs zero heap allocations.
pub fn process_block_dsp(buf: &mut [f32], sample_rate: u32, dsp: &ClipAudioDsp) {
    if buf.len() < 2 || sample_rate == 0 || dsp.is_default() {
        return;
    }
    let _ftz = FtzDazGuard::new();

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
        let sr = sample_rate as f64;
        let env_attack = (-1.0 / (0.005 * sr).max(1e-6)).exp() as f32;
        let env_release = (-1.0 / (0.060 * sr).max(1e-6)).exp() as f32;
        let gr_attack = (-1.0 / (0.004 * sr).max(1e-6)).exp() as f32;
        let gr_release = (-1.0 / (0.080 * sr).max(1e-6)).exp() as f32;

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
                DB_PER_LOG2 * fast_log2(env)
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
                fast_exp2(gr_db * LOG2_OF_10_DIV_20)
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

const LIMITER_MAX_DELAY_FRAMES: usize = 256;

/// Real-time safe, zero-allocation stereo lookahead peak limiter for master-bus limiting.
/// Uses a fixed 256-frame ring buffer (~5 ms at 48 kHz) with smooth attack/release gain
/// ballistics and an exact safety clamp guaranteeing output never exceeds `ceiling_db`.
#[derive(Clone, Debug)]
pub struct LookaheadLimiter {
    ring_l: [f32; LIMITER_MAX_DELAY_FRAMES],
    ring_r: [f32; LIMITER_MAX_DELAY_FRAMES],
    write_idx: usize,
    delay_frames: usize,
    ceiling_lin: f32,
    gain: f32,
    attack_coeff: f32,
    release_coeff: f32,
}

impl LookaheadLimiter {
    /// Creates a new lookahead limiter targeting `ceiling_db` (clamped to `[-24.0, 0.0]`)
    /// at `sample_rate`.
    pub fn new(sample_rate: u32, ceiling_db: f32) -> Self {
        let sr = (sample_rate.max(1)) as f64;
        let delay_frames =
            ((sample_rate as usize).saturating_mul(5) / 1000).clamp(1, LIMITER_MAX_DELAY_FRAMES);
        let db = if ceiling_db.is_finite() {
            ceiling_db.clamp(-24.0, 0.0)
        } else {
            -1.0
        };
        let ceiling_lin = 10.0_f32.powf(db / 20.0);
        let attack_coeff = (-1.0 / (0.001 * sr).max(1e-6)).exp() as f32;
        let release_coeff = (-1.0 / (0.050 * sr).max(1e-6)).exp() as f32;

        Self {
            ring_l: [0.0; LIMITER_MAX_DELAY_FRAMES],
            ring_r: [0.0; LIMITER_MAX_DELAY_FRAMES],
            write_idx: 0,
            delay_frames,
            ceiling_lin,
            gain: 1.0,
            attack_coeff,
            release_coeff,
        }
    }

    /// Clears the lookahead delay line and resets gain reduction to unity.
    pub fn reset(&mut self) {
        self.ring_l = [0.0; LIMITER_MAX_DELAY_FRAMES];
        self.ring_r = [0.0; LIMITER_MAX_DELAY_FRAMES];
        self.write_idx = 0;
        self.gain = 1.0;
    }

    /// Processes an interleaved stereo block `[L0, R0, L1, R1, ...]` in-place with zero
    /// heap allocations.
    pub fn process_block(&mut self, buf: &mut [f32]) {
        let _ftz = FtzDazGuard::new();
        for frame in buf.as_chunks_mut::<2>().0 {
            let in_l = sanitize(frame[0]);
            let in_r = sanitize(frame[1]);
            let in_peak = in_l.abs().max(in_r.abs());

            let target_gain = if in_peak > self.ceiling_lin {
                self.ceiling_lin / in_peak
            } else {
                1.0
            };
            let coeff = if target_gain < self.gain {
                self.attack_coeff
            } else {
                self.release_coeff
            };
            self.gain = flush_denormal(coeff * self.gain + (1.0 - coeff) * target_gain).min(1.0);

            let read_idx = (self.write_idx + LIMITER_MAX_DELAY_FRAMES - self.delay_frames)
                % LIMITER_MAX_DELAY_FRAMES;
            let del_l = self.ring_l[read_idx];
            let del_r = self.ring_r[read_idx];

            self.ring_l[self.write_idx] = in_l;
            self.ring_r[self.write_idx] = in_r;
            self.write_idx = (self.write_idx + 1) % LIMITER_MAX_DELAY_FRAMES;

            let mut out_l = del_l * self.gain;
            let mut out_r = del_r * self.gain;
            let out_peak = out_l.abs().max(out_r.abs());
            if out_peak > self.ceiling_lin && out_peak.is_finite() {
                let clamp_gain = self.ceiling_lin / out_peak;
                out_l *= clamp_gain;
                out_r *= clamp_gain;
                self.gain = self.gain.min(clamp_gain);
            }

            frame[0] = flush_denormal(out_l);
            frame[1] = flush_denormal(out_r);
        }
    }
}

/// Suppresses center-panned vocals in an interleaved stereo `f32` buffer using
/// mid/side subtraction (`L' = L - R`, `R' = R - L`). Zero-allocation fallback
/// that requires no external models; also attenuates center-panned bass/kick.
pub fn remove_center_vocal_stereo(interleaved: &mut [f32]) {
    for frame in interleaved.as_chunks_mut::<2>().0.iter_mut() {
        let l = if frame[0].is_finite() { frame[0] } else { 0.0 };
        let r = if frame[1].is_finite() { frame[1] } else { 0.0 };
        let diff = ((l - r) * 0.5).clamp(-1.0, 1.0);
        frame[0] = flush_denormal(diff);
        frame[1] = flush_denormal(-diff);
    }
}

/// Isolates center-panned speech/vocals in an interleaved stereo `f32` buffer using
/// mid extraction (`mid = (L + R) * 0.5`). Zero-allocation fallback requiring no model.
pub fn isolate_center_vocal_stereo(interleaved: &mut [f32]) {
    for frame in interleaved.as_chunks_mut::<2>().0.iter_mut() {
        let l = if frame[0].is_finite() { frame[0] } else { 0.0 };
        let r = if frame[1].is_finite() { frame[1] } else { 0.0 };
        let mid = flush_denormal(((l + r) * 0.5).clamp(-1.0, 1.0));
        frame[0] = mid;
        frame[1] = mid;
    }
}

#[cfg(test)]
mod vocal_isolate_dsp_tests {
    use super::isolate_center_vocal_stereo;

    #[test]
    fn side_content_is_cancelled_while_center_survives() {
        let mut buf = [0.6_f32, 0.6, 0.8, -0.8, 0.4, 0.2];
        isolate_center_vocal_stereo(&mut buf);
        assert!((buf[0] - 0.6).abs() < 1e-6 && (buf[1] - 0.6).abs() < 1e-6);
        assert!(buf[2].abs() < 1e-6 && buf[3].abs() < 1e-6);
        assert!((buf[4] - 0.3).abs() < 1e-6 && (buf[5] - 0.3).abs() < 1e-6);
    }
}

#[cfg(test)]
mod vocal_dsp_tests {
    use super::remove_center_vocal_stereo;

    #[test]
    fn center_vocal_is_cancelled_while_side_survives() {
        let mut buf = [0.6_f32, 0.6, 0.8, 0.2, -0.5, 0.5];
        remove_center_vocal_stereo(&mut buf);
        assert!(buf[0].abs() < 1e-6 && buf[1].abs() < 1e-6);
        assert!((buf[2] - 0.3).abs() < 1e-6 && (buf[3] + 0.3).abs() < 1e-6);
        assert!((buf[4] + 0.5).abs() < 1e-6 && (buf[5] - 0.5).abs() < 1e-6);
    }
}

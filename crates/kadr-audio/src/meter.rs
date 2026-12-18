use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Floor of the dBFS meter display.
pub const METER_MIN_DB: f32 = -60.0;
/// Linear threshold considered clipping (`~0 dBFS`).
pub const CLIP_THRESHOLD: f32 = 0.999;

/// Bit 31 (IEEE-754 sign bit) stores the latched clip flag alongside non-negative `f32` hold levels.
const CLIP_BIT: u32 = 0x8000_0000;
const MAG_MASK: u32 = !CLIP_BIT;

#[inline]
fn pack_hold_and_clip(hold_l: f32, hold_r: f32, clipped_l: bool, clipped_r: bool) -> u64 {
    let lo = (sanitize_level(hold_l).to_bits() & MAG_MASK) | if clipped_l { CLIP_BIT } else { 0 };
    let hi = (sanitize_level(hold_r).to_bits() & MAG_MASK) | if clipped_r { CLIP_BIT } else { 0 };
    (lo as u64) | ((hi as u64) << 32)
}

#[inline]
fn unpack_hold_and_clip(packed: u64) -> (f32, f32, bool, bool) {
    let lo = packed as u32;
    let hi = (packed >> 32) as u32;
    let hl = sanitize_level(f32::from_bits(lo & MAG_MASK));
    let hr = sanitize_level(f32::from_bits(hi & MAG_MASK));
    let cl = (lo & CLIP_BIT) != 0;
    let cr = (hi & CLIP_BIT) != 0;
    (hl, hr, cl, cr)
}

/// Converts linear amplitude (`>= 0.0`) to dBFS, clamped to `[METER_MIN_DB, 6.0]`.
#[inline]
pub fn linear_to_dbfs(linear: f32) -> f32 {
    if !linear.is_finite() || linear <= 1e-6 {
        METER_MIN_DB
    } else {
        (20.0 * linear.log10()).clamp(METER_MIN_DB, 6.0)
    }
}

/// Snapshot of stereo audio levels read by the UI thread.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct MeterSnapshot {
    /// Instantaneous block peak amplitude (`0.0..=1.0+`).
    pub peak_l: f32,
    pub peak_r: f32,
    /// Instantaneous block RMS amplitude (`0.0..=1.0+`).
    pub rms_l: f32,
    pub rms_r: f32,
    /// Decaying peak-hold amplitude (`0.0..=1.0+`).
    pub hold_l: f32,
    pub hold_r: f32,
    /// Latched clip indicators (`>= 0 dBFS`), cleared via [`AudioMeterState::reset_clip`].
    pub clipped_l: bool,
    pub clipped_r: bool,
}

impl MeterSnapshot {
    pub fn peak_l_db(self) -> f32 {
        linear_to_dbfs(self.peak_l)
    }

    pub fn peak_r_db(self) -> f32 {
        linear_to_dbfs(self.peak_r)
    }

    pub fn rms_l_db(self) -> f32 {
        linear_to_dbfs(self.rms_l)
    }

    pub fn rms_r_db(self) -> f32 {
        linear_to_dbfs(self.rms_r)
    }

    pub fn hold_l_db(self) -> f32 {
        linear_to_dbfs(self.hold_l)
    }

    pub fn hold_r_db(self) -> f32 {
        linear_to_dbfs(self.hold_r)
    }
}

/// Threshold below which decayed levels flush straight to `0.0` (~-66 dBFS, just below the
/// `-60 dBFS` meter display floor) to avoid subnormal floats (denormals) on silence and allow
/// idle UI repaint timers to sleep cleanly once the bar drops out of sight.
const SILENCE_CUTOFF: f32 = 5e-4;
const DEFAULT_BLOCK_DT: f32 = 1024.0 / 48_000.0;
const PEAK_TAU_SECS: f32 = 0.085;
const RMS_TAU_SECS: f32 = 0.120;
const HOLD_TAU_SECS: f32 = 0.850;

#[inline]
fn sanitize_level(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

#[inline]
fn flush_denormal(v: f32) -> f32 {
    if v.is_finite() && v >= SILENCE_CUTOFF {
        v
    } else {
        0.0
    }
}

#[repr(align(64))]
struct CachePaddedAtomicU64(AtomicU64);

/// Lock-free, allocation-free real-time stereo VU / Peak meter shared between the audio
/// output callback and the UI thread.
pub struct AudioMeterState {
    peak_l: AtomicU32,
    peak_r: AtomicU32,
    rms_l: AtomicU32,
    rms_r: AtomicU32,
    /// Packed `(hold_l | clip_l << 31, hold_r | clip_r << 31)` updated by the RT callback
    /// with a plain `store(Relaxed)` (no CAS loop).
    hold_and_clip: AtomicU64,
    /// Last reset epoch acknowledged by the RT callback.
    rt_seen_epoch: AtomicU64,
    /// Monotonic reset epoch incremented by the UI thread, isolated on its own cache line
    /// to avoid false sharing with RT meter writes.
    reset_epoch: CachePaddedAtomicU64,
}

impl Default for AudioMeterState {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioMeterState {
    pub fn new() -> Self {
        let zero = 0.0_f32.to_bits();
        Self {
            peak_l: AtomicU32::new(zero),
            peak_r: AtomicU32::new(zero),
            rms_l: AtomicU32::new(zero),
            rms_r: AtomicU32::new(zero),
            hold_and_clip: AtomicU64::new(0),
            rt_seen_epoch: AtomicU64::new(0),
            reset_epoch: CachePaddedAtomicU64(AtomicU64::new(0)),
        }
    }

    /// Updates peak, RMS, peak-hold, and clip latches from an interleaved stereo block
    /// (`[L0, R0, L1, R1, ...]`). Strictly RT-safe (zero allocations, zero locks).
    #[inline]
    pub fn push_stereo_interleaved(&self, interleaved: &[f32]) {
        self.push_stereo_interleaved_sr(interleaved, 48_000);
    }

    /// Updates levels from an interleaved stereo block using its exact sample rate for
    /// buffer-size-independent ballistics.
    #[inline]
    pub fn push_stereo_interleaved_sr(&self, interleaved: &[f32], sample_rate: u32) {
        let frames = interleaved.len() / 2;
        if frames == 0 {
            return;
        }
        let mut pk_l = 0.0_f32;
        let mut pk_r = 0.0_f32;
        let mut sum_sq_l = 0.0_f32;
        let mut sum_sq_r = 0.0_f32;

        let chunks = interleaved.as_chunks::<2>().0;
        for pair in chunks {
            let l = pair[0].abs();
            let r = pair[1].abs();
            if l > pk_l {
                pk_l = l;
            }
            if r > pk_r {
                pk_r = r;
            }
            sum_sq_l += l * l;
            sum_sq_r += r * r;
        }

        if !sum_sq_l.is_finite() || !sum_sq_r.is_finite() {
            pk_l = 0.0;
            pk_r = 0.0;
            sum_sq_l = 0.0;
            sum_sq_r = 0.0;
            for pair in chunks {
                let l = if pair[0].is_finite() {
                    pair[0].abs()
                } else {
                    0.0
                };
                let r = if pair[1].is_finite() {
                    pair[1].abs()
                } else {
                    0.0
                };
                if l > pk_l {
                    pk_l = l;
                }
                if r > pk_r {
                    pk_r = r;
                }
                sum_sq_l += l * l;
                sum_sq_r += r * r;
            }
        }

        let inv_n = 1.0 / frames as f32;
        let rms_l = (sum_sq_l * inv_n).sqrt();
        let rms_r = (sum_sq_r * inv_n).sqrt();
        let dt = frames as f32 / sample_rate.max(1) as f32;
        self.record_block_dt(pk_l, pk_r, rms_l, rms_r, dt);
    }

    /// Records precomputed block peak and RMS levels with default block duration (~21 ms).
    #[inline]
    pub fn record_block(&self, pk_l: f32, pk_r: f32, rms_l: f32, rms_r: f32) {
        self.record_block_dt(pk_l, pk_r, rms_l, rms_r, DEFAULT_BLOCK_DT);
    }

    /// Records precomputed block peak and RMS levels directly from the audio callback using
    /// time-based exponential ballistics (`dt_secs`) so decay speed is identical across OS buffer sizes.
    #[inline]
    pub fn record_block_dt(&self, pk_l: f32, pk_r: f32, rms_l: f32, rms_r: f32, dt_secs: f32) {
        let pk_l = sanitize_level(pk_l);
        let pk_r = sanitize_level(pk_r);
        let rms_l = sanitize_level(rms_l);
        let rms_r = sanitize_level(rms_r);
        let dt = if dt_secs.is_finite() && dt_secs > 0.0 {
            dt_secs.clamp(0.0005, 1.0)
        } else {
            DEFAULT_BLOCK_DT
        };

        let peak_decay = (-dt / PEAK_TAU_SECS).exp();
        let rms_decay = (-dt / RMS_TAU_SECS).exp();
        let rms_alpha = 1.0 - rms_decay;
        let hold_decay = (-dt / HOLD_TAU_SECS).exp();

        let prev_pl = sanitize_level(f32::from_bits(self.peak_l.load(Ordering::Relaxed)));
        let prev_pr = sanitize_level(f32::from_bits(self.peak_r.load(Ordering::Relaxed)));
        let next_pl = flush_denormal(pk_l.max(prev_pl * peak_decay));
        let next_pr = flush_denormal(pk_r.max(prev_pr * peak_decay));

        let prev_rl = sanitize_level(f32::from_bits(self.rms_l.load(Ordering::Relaxed)));
        let prev_rr = sanitize_level(f32::from_bits(self.rms_r.load(Ordering::Relaxed)));
        let next_rl = flush_denormal(rms_l * rms_alpha + prev_rl * rms_decay);
        let next_rr = flush_denormal(rms_r * rms_alpha + prev_rr * rms_decay);

        self.peak_l.store(next_pl.to_bits(), Ordering::Relaxed);
        self.peak_r.store(next_pr.to_bits(), Ordering::Relaxed);
        self.rms_l.store(next_rl.to_bits(), Ordering::Relaxed);
        self.rms_r.store(next_rr.to_bits(), Ordering::Relaxed);

        let cur_epoch = self.reset_epoch.0.load(Ordering::Acquire);
        let seen_epoch = self.rt_seen_epoch.load(Ordering::Relaxed);
        let reset_pending = cur_epoch != seen_epoch;
        let (prev_hl, prev_hr, prev_cl, prev_cr) = if reset_pending {
            (0.0, 0.0, false, false)
        } else {
            unpack_hold_and_clip(self.hold_and_clip.load(Ordering::Relaxed))
        };
        let next_hl = flush_denormal(pk_l.max(prev_hl * hold_decay));
        let next_hr = flush_denormal(pk_r.max(prev_hr * hold_decay));
        let next_cl = prev_cl || pk_l >= CLIP_THRESHOLD;
        let next_cr = prev_cr || pk_r >= CLIP_THRESHOLD;
        let next = pack_hold_and_clip(next_hl, next_hr, next_cl, next_cr);
        self.hold_and_clip.store(next, Ordering::Relaxed);
        if reset_pending {
            self.rt_seen_epoch.store(cur_epoch, Ordering::Release);
        }
    }

    /// Decays active levels smoothly toward zero using default block duration.
    #[inline]
    pub fn decay_silence(&self) {
        self.decay_silence_dt(DEFAULT_BLOCK_DT);
    }

    /// Decays active levels smoothly toward zero over `dt_secs`, flushing to exact `0.0`
    /// once below [`SILENCE_CUTOFF`].
    #[inline]
    pub fn decay_silence_dt(&self, dt_secs: f32) {
        self.record_block_dt(0.0, 0.0, 0.0, 0.0, dt_secs);
    }

    /// Reads the latest meter snapshot for UI rendering.
    pub fn snapshot(&self) -> MeterSnapshot {
        let cur_epoch = self.reset_epoch.0.load(Ordering::Acquire);
        let seen_epoch = self.rt_seen_epoch.load(Ordering::Acquire);
        let (hold_l, hold_r, clipped_l, clipped_r) = if cur_epoch != seen_epoch {
            (0.0, 0.0, false, false)
        } else {
            unpack_hold_and_clip(self.hold_and_clip.load(Ordering::Relaxed))
        };
        MeterSnapshot {
            peak_l: sanitize_level(f32::from_bits(self.peak_l.load(Ordering::Relaxed))),
            peak_r: sanitize_level(f32::from_bits(self.peak_r.load(Ordering::Relaxed))),
            rms_l: sanitize_level(f32::from_bits(self.rms_l.load(Ordering::Relaxed))),
            rms_r: sanitize_level(f32::from_bits(self.rms_r.load(Ordering::Relaxed))),
            hold_l,
            hold_r,
            clipped_l,
            clipped_r,
        }
    }

    /// Resets the latched clip LEDs and peak hold bars atomically against concurrent RT updates.
    pub fn reset_clip(&self) {
        self.reset_epoch.0.fetch_add(1, Ordering::Release);
    }
}

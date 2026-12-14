use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// Floor of the dBFS meter display.
pub const METER_MIN_DB: f32 = -60.0;
/// Linear threshold considered clipping (`~0 dBFS`).
pub const CLIP_THRESHOLD: f32 = 0.999;

/// Converts linear amplitude (`>= 0.0`) to dBFS, clamped to `[METER_MIN_DB, 0.0]`.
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

/// Lock-free, allocation-free real-time stereo VU / Peak meter shared between the audio
/// output callback and the UI thread.
pub struct AudioMeterState {
    peak_l: AtomicU32,
    peak_r: AtomicU32,
    rms_l: AtomicU32,
    rms_r: AtomicU32,
    hold_l: AtomicU32,
    hold_r: AtomicU32,
    clipped_l: AtomicBool,
    clipped_r: AtomicBool,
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
            hold_l: AtomicU32::new(zero),
            hold_r: AtomicU32::new(zero),
            clipped_l: AtomicBool::new(false),
            clipped_r: AtomicBool::new(false),
        }
    }

    /// Updates peak, RMS, peak-hold, and clip latches from an interleaved stereo block
    /// (`[L0, R0, L1, R1, ...]`). Strictly RT-safe (zero allocations, zero locks).
    #[inline]
    pub fn push_stereo_interleaved(&self, interleaved: &[f32]) {
        let frames = interleaved.len() / 2;
        if frames == 0 {
            return;
        }
        let mut pk_l = 0.0_f32;
        let mut pk_r = 0.0_f32;
        let mut sum_sq_l = 0.0_f32;
        let mut sum_sq_r = 0.0_f32;

        for pair in interleaved.as_chunks::<2>().0 {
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

        let inv_n = 1.0 / frames as f32;
        let rms_l = (sum_sq_l * inv_n).sqrt();
        let rms_r = (sum_sq_r * inv_n).sqrt();
        self.record_block(pk_l, pk_r, rms_l, rms_r);
    }

    /// Records precomputed block peak and RMS levels directly from the audio callback.
    #[inline]
    pub fn record_block(&self, pk_l: f32, pk_r: f32, rms_l: f32, rms_r: f32) {
        let prev_pl = f32::from_bits(self.peak_l.load(Ordering::Relaxed));
        let prev_pr = f32::from_bits(self.peak_r.load(Ordering::Relaxed));
        // Smooth ballistics: fast attack, moderate decay (~0.88 per callback block)
        let next_pl = pk_l.max(prev_pl * 0.85);
        let next_pr = pk_r.max(prev_pr * 0.85);

        let prev_rl = f32::from_bits(self.rms_l.load(Ordering::Relaxed));
        let prev_rr = f32::from_bits(self.rms_r.load(Ordering::Relaxed));
        let next_rl = rms_l * 0.45 + prev_rl * 0.55;
        let next_rr = rms_r * 0.45 + prev_rr * 0.55;

        let prev_hl = f32::from_bits(self.hold_l.load(Ordering::Relaxed));
        let prev_hr = f32::from_bits(self.hold_r.load(Ordering::Relaxed));
        let next_hl = pk_l.max(prev_hl * 0.992);
        let next_hr = pk_r.max(prev_hr * 0.992);

        self.peak_l.store(next_pl.to_bits(), Ordering::Relaxed);
        self.peak_r.store(next_pr.to_bits(), Ordering::Relaxed);
        self.rms_l.store(next_rl.to_bits(), Ordering::Relaxed);
        self.rms_r.store(next_rr.to_bits(), Ordering::Relaxed);
        self.hold_l.store(next_hl.to_bits(), Ordering::Relaxed);
        self.hold_r.store(next_hr.to_bits(), Ordering::Relaxed);

        if pk_l >= CLIP_THRESHOLD {
            self.clipped_l.store(true, Ordering::Relaxed);
        }
        if pk_r >= CLIP_THRESHOLD {
            self.clipped_r.store(true, Ordering::Relaxed);
        }
    }

    /// Decays active levels smoothly toward zero when playback is paused or silent.
    #[inline]
    pub fn decay_silence(&self) {
        self.record_block(0.0, 0.0, 0.0, 0.0);
    }

    /// Reads the latest meter snapshot for UI rendering.
    pub fn snapshot(&self) -> MeterSnapshot {
        MeterSnapshot {
            peak_l: f32::from_bits(self.peak_l.load(Ordering::Relaxed)),
            peak_r: f32::from_bits(self.peak_r.load(Ordering::Relaxed)),
            rms_l: f32::from_bits(self.rms_l.load(Ordering::Relaxed)),
            rms_r: f32::from_bits(self.rms_r.load(Ordering::Relaxed)),
            hold_l: f32::from_bits(self.hold_l.load(Ordering::Relaxed)),
            hold_r: f32::from_bits(self.hold_r.load(Ordering::Relaxed)),
            clipped_l: self.clipped_l.load(Ordering::Relaxed),
            clipped_r: self.clipped_r.load(Ordering::Relaxed),
        }
    }

    /// Resets the latched clip LEDs and peak hold bars.
    pub fn reset_clip(&self) {
        self.clipped_l.store(false, Ordering::Relaxed);
        self.clipped_r.store(false, Ordering::Relaxed);
        let zero = 0.0_f32.to_bits();
        self.hold_l.store(zero, Ordering::Relaxed);
        self.hold_r.store(zero, Ordering::Relaxed);
    }
}

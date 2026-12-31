use kadr_core::MediaId;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WaveformPeaks {
    pub samples_per_peak: u32,
    pub peaks: Vec<(f32, f32)>,
    /// Precomputed 4x/16x/64x/256x downsampled min/max mipmap pyramid (`levels[k]` has stride `4^(k+1)`).
    #[serde(skip)]
    levels: Vec<Vec<(f32, f32)>>,
}

impl PartialEq for WaveformPeaks {
    fn eq(&self, other: &Self) -> bool {
        self.samples_per_peak == other.samples_per_peak && self.peaks == other.peaks
    }
}

impl WaveformPeaks {
    const MIP_FACTOR: usize = 4;
    const MAX_MIP_LEVELS: usize = 4;

    /// Creates a `WaveformPeaks` from raw peak pairs and builds the mipmap pyramid.
    pub fn from_peaks(samples_per_peak: u32, peaks: Vec<(f32, f32)>) -> Self {
        let mut out = Self {
            samples_per_peak,
            peaks,
            levels: Vec::new(),
        };
        out.rebuild_mipmaps();
        out
    }

    /// Rebuilds the 4x/16x/64x/256x min/max mipmap pyramid (call after deserialization if needed).
    pub fn rebuild_mipmaps(&mut self) {
        self.levels.clear();
        if self.peaks.len() < Self::MIP_FACTOR * 4 {
            return;
        }
        for _ in 0..Self::MAX_MIP_LEVELS {
            let prev: &[(f32, f32)] = self
                .levels
                .last()
                .map_or(self.peaks.as_slice(), Vec::as_slice);
            if prev.len() < Self::MIP_FACTOR * 4 {
                break;
            }
            let mut next = Vec::with_capacity(prev.len().div_ceil(Self::MIP_FACTOR));
            for chunk in prev.chunks(Self::MIP_FACTOR) {
                let mut lo = f32::MAX;
                let mut hi = f32::MIN;
                for &(mn, mx) in chunk {
                    let mn = if mn.is_finite() { mn } else { 0.0 };
                    let mx = if mx.is_finite() { mx } else { 0.0 };
                    lo = lo.min(mn);
                    hi = hi.max(mx);
                }
                next.push((lo, hi));
            }
            self.levels.push(next);
        }
    }

    pub fn compute(interleaved_stereo: &[f32], samples_per_peak: u32) -> Self {
        let spp = samples_per_peak.max(1) as usize;
        let total_frames = interleaved_stereo.len() / 2;
        let mut peaks = Vec::with_capacity(total_frames.div_ceil(spp));

        for chunk in interleaved_stereo[..total_frames * 2].chunks(spp * 2) {
            let mut min_v = 0.0_f32;
            let mut max_v = 0.0_f32;
            let mut first = true;
            let (frames, _) = chunk.as_chunks::<2>();
            for frame in frames {
                let l = if frame[0].is_finite() { frame[0] } else { 0.0 };
                let r = if frame[1].is_finite() { frame[1] } else { 0.0 };
                let mono = if l.abs() >= r.abs() { l } else { r };
                if first {
                    min_v = mono;
                    max_v = mono;
                    first = false;
                } else {
                    min_v = min_v.min(mono);
                    max_v = max_v.max(mono);
                }
            }
            peaks.push((min_v, max_v));
        }

        Self::from_peaks(spp as u32, peaks)
    }

    /// Downsamples peak bins for `[start_sec, end_sec)` into `out` (reusing allocation).
    /// Automatically selects the coarsest mipmap level with `stride <= peaks_per_bin / 2`
    /// so queries stay `O(bins)` even for multi-hour audio files.
    pub fn query_range_into(
        &self,
        start_sec: f64,
        end_sec: f64,
        sample_rate: u32,
        bins: usize,
        out: &mut Vec<(f32, f32)>,
    ) {
        out.clear();
        if bins == 0 {
            return;
        }
        if self.peaks.is_empty()
            || !start_sec.is_finite()
            || !end_sec.is_finite()
            || end_sec <= start_sec
            || sample_rate == 0
            || self.samples_per_peak == 0
        {
            out.resize(bins, (0.0, 0.0));
            return;
        }
        out.reserve(bins);

        let peaks_per_sec = sample_rate as f64 / self.samples_per_peak as f64;
        let peaks_per_bin = (end_sec - start_sec) * peaks_per_sec / bins as f64;

        // Pick coarsest mip level with stride <= peaks_per_bin * 0.5 (caps inner work at <= ~8 items/bin).
        let mut src: &[(f32, f32)] = &self.peaks;
        let mut stride: usize = 1;
        let mut next_stride = Self::MIP_FACTOR;
        for level in &self.levels {
            if (next_stride as f64) <= peaks_per_bin * 0.5 && !level.is_empty() {
                src = level;
                stride = next_stride;
                next_stride *= Self::MIP_FACTOR;
            } else {
                break;
            }
        }

        let level_per_sec = peaks_per_sec / stride as f64;
        let src_len = src.len();
        let span = end_sec - start_sec;
        let inv_bins = 1.0 / bins as f64;

        for i in 0..bins {
            let t0 = start_sec + span * (i as f64 * inv_bins);
            let t1 = start_sec + span * ((i + 1) as f64 * inv_bins);
            if t1 <= 0.0 {
                out.push((0.0, 0.0));
                continue;
            }
            let p0 = ((t0 * level_per_sec).floor().max(0.0) as usize).min(src_len);
            let p1 = ((t1 * level_per_sec).ceil().max(0.0) as usize)
                .clamp(p0.saturating_add(1).min(src_len), src_len);
            if p0 >= p1 {
                out.push((0.0, 0.0));
                continue;
            }
            let mut lo = f32::MAX;
            let mut hi = f32::MIN;
            for &(mn, mx) in &src[p0..p1] {
                let mn = if mn.is_finite() { mn } else { 0.0 };
                let mx = if mx.is_finite() { mx } else { 0.0 };
                lo = lo.min(mn);
                hi = hi.max(mx);
            }
            out.push((lo, hi));
        }
    }

    /// Downsamples peak bins for `[start_sec, end_sec)` into `bins` display columns.
    pub fn query_range(
        &self,
        start_sec: f64,
        end_sec: f64,
        sample_rate: u32,
        bins: usize,
    ) -> Vec<(f32, f32)> {
        let mut out = Vec::with_capacity(bins);
        self.query_range_into(start_sec, end_sec, sample_rate, bins, &mut out);
        out
    }

    /// Detects audio onset timestamps (in seconds) over `self.peaks` using positive
    /// half-wave rectified energy delta with an adaptive local-average threshold and
    /// `min_gap_secs` debounce. Assumes the standard 48 kHz sample rate because
    /// `WaveformPeaks` does not store a sample rate field; prefer
    /// [`Self::detect_onsets_at_sample_rate`] when the source sample rate is known.
    pub fn detect_onsets(&self, sensitivity: f32, min_gap_secs: f32) -> Vec<f64> {
        self.detect_onsets_at_sample_rate(48_000, sensitivity, min_gap_secs)
    }

    /// Detects audio onset timestamps (in seconds) over `self.peaks` using the caller-provided
    /// `sample_rate` (Hz), positive half-wave rectified energy delta, adaptive local-average
    /// threshold, and `min_gap_secs` debounce.
    pub fn detect_onsets_at_sample_rate(
        &self,
        sample_rate: u32,
        sensitivity: f32,
        min_gap_secs: f32,
    ) -> Vec<f64> {
        const WINDOW_RADIUS: usize = 8;
        const NOISE_FLOOR: f32 = 1e-4;

        if self.peaks.len() < 2 || self.samples_per_peak == 0 || sample_rate == 0 {
            return Vec::new();
        }

        let sens = if sensitivity.is_finite() {
            sensitivity.clamp(0.0, 1.0)
        } else {
            0.5
        };
        let min_gap = if min_gap_secs.is_finite() {
            min_gap_secs.max(0.0) as f64
        } else {
            0.0
        };

        // Higher sensitivity lowers the adaptive threshold multiplier.
        let threshold_mult = 3.0 - 1.8 * sens;
        let peak_dt_secs = self.samples_per_peak as f64 / sample_rate as f64;

        // Positive half-wave rectified energy delta (onset strength envelope).
        let n = self.peaks.len();
        let mut flux = Vec::with_capacity(n);
        flux.push(0.0_f32);
        let mut prev_energy = {
            let (mn, mx) = self.peaks[0];
            let mn = if mn.is_finite() { mn.abs() } else { 0.0 };
            let mx = if mx.is_finite() { mx.abs() } else { 0.0 };
            let amp = mn.max(mx).min(1e6);
            amp * amp
        };
        for &(mn, mx) in &self.peaks[1..] {
            let mn = if mn.is_finite() { mn.abs() } else { 0.0 };
            let mx = if mx.is_finite() { mx.abs() } else { 0.0 };
            let amp = mn.max(mx).min(1e6);
            let energy = amp * amp;
            flux.push((energy - prev_energy).max(0.0));
            prev_energy = energy;
        }

        // Prefix sum for O(n) adaptive local average threshold.
        let mut prefix = Vec::with_capacity(n + 1);
        prefix.push(0.0_f64);
        for &f in &flux {
            prefix.push(prefix.last().copied().unwrap_or(0.0) + f as f64);
        }

        let mut onsets = Vec::new();
        let mut last_onset_sec = f64::NEG_INFINITY;

        for i in 1..n {
            let val = flux[i];
            if val <= NOISE_FLOOR {
                continue;
            }
            let lo = i.saturating_sub(WINDOW_RADIUS);
            let hi = (i + WINDOW_RADIUS + 1).min(n);
            let count = (hi - lo) as f64;
            let local_avg = ((prefix[hi] - prefix[lo]) / count) as f32;
            let adaptive_thresh = (local_avg * threshold_mult).max(NOISE_FLOOR);

            // Require local maximum against immediate neighbors to avoid double-triggering on slopes.
            let prev = flux[i - 1];
            let next = if i + 1 < n { flux[i + 1] } else { 0.0 };
            if val >= adaptive_thresh && val > prev && val >= next {
                let t = i as f64 * peak_dt_secs;
                if t - last_onset_sec >= min_gap {
                    onsets.push(t);
                    last_onset_sec = t;
                }
            }
        }

        onsets
    }
}

#[derive(Debug, Default)]
pub struct WaveformCache {
    pub entries: HashMap<MediaId, WaveformPeaks>,
}

impl WaveformCache {
    pub fn retain_media(&mut self, keep: &std::collections::HashSet<MediaId>) {
        self.entries.retain(|id, _| keep.contains(id));
    }

    pub fn enforce_cap(&mut self, max_entries: usize) {
        if self.entries.len() <= max_entries {
            return;
        }
        let excess = self.entries.len() - max_entries;
        let to_remove: Vec<MediaId> = self.entries.keys().take(excess).copied().collect();
        for id in to_remove {
            self.entries.remove(&id);
        }
    }
}

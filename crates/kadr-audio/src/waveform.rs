use kadr_core::MediaId;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WaveformPeaks {
    pub samples_per_peak: u32,
    pub peaks: Vec<(f32, f32)>,
}

impl WaveformPeaks {
    pub fn compute(interleaved_stereo: &[f32], samples_per_peak: u32) -> Self {
        let spp = samples_per_peak.max(1) as usize;
        let total_frames = interleaved_stereo.len() / 2;
        let mut peaks = Vec::with_capacity(total_frames.div_ceil(spp));

        for chunk in interleaved_stereo.chunks(spp * 2) {
            let mut min_v = 0.0_f32;
            let mut max_v = 0.0_f32;
            let mut first = true;
            let (frames, _) = chunk.as_chunks::<2>();
            for frame in frames {
                let mono = 0.5 * (frame[0] + frame[1]);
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

        Self {
            samples_per_peak: spp as u32,
            peaks,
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
        if bins == 0
            || self.peaks.is_empty()
            || end_sec <= start_sec
            || sample_rate == 0
            || self.samples_per_peak == 0
        {
            return vec![(0.0, 0.0); bins];
        }
        let peaks_per_sec = sample_rate as f64 / self.samples_per_peak as f64;
        let mut out = Vec::with_capacity(bins);
        for i in 0..bins {
            let t0 = start_sec + (end_sec - start_sec) * (i as f64 / bins as f64);
            let t1 = start_sec + (end_sec - start_sec) * ((i + 1) as f64 / bins as f64);
            let p0 = ((t0 * peaks_per_sec).floor().max(0.0) as usize).min(self.peaks.len());
            let p1 = ((t1 * peaks_per_sec).ceil().max(0.0) as usize)
                .clamp(p0.saturating_add(1).min(self.peaks.len()), self.peaks.len());
            if p0 >= p1 {
                out.push((0.0, 0.0));
                continue;
            }
            let mut lo = f32::MAX;
            let mut hi = f32::MIN;
            for &(mn, mx) in &self.peaks[p0..p1] {
                lo = lo.min(mn);
                hi = hi.max(mx);
            }
            out.push((lo, hi));
        }
        out
    }
}

#[derive(Debug, Default)]
pub struct WaveformCache {
    pub entries: HashMap<MediaId, WaveformPeaks>,
}

use std::f32::consts::{FRAC_PI_4, SQRT_2};

pub const MIN_DB: f32 = -96.0;
const MAX_WIN_FRAMES: usize = 65_536;

#[inline]
pub fn db_to_linear(db: f32) -> f32 {
    if !db.is_finite() || db <= MIN_DB {
        0.0
    } else {
        10.0_f32.powf(db.min(24.0) / 20.0)
    }
}

/// Constant-power stereo balance gains `(left, right)` for `pan` in `-1.0..=1.0`.
/// At `pan = 0.0`, returns `(1.0, 1.0)`.
#[inline]
pub fn pan_gains(pan: f32) -> (f32, f32) {
    let p = if pan.is_finite() {
        pan.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let theta = (p + 1.0) * FRAC_PI_4;
    let (s, c) = theta.sin_cos();
    (c * SQRT_2, s * SQRT_2)
}

#[derive(Copy, Clone, Debug)]
pub struct MixInput<'a> {
    /// Interleaved stereo `f32` samples (`[L0, R0, L1, R1, ...]`).
    pub samples: &'a [f32],
    pub gain_db: f32,
    pub pan: f32,
    pub fade_start_gain: f32,
    pub fade_end_gain: f32,
}

#[inline]
fn soft_limit(x: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    const THRESH: f32 = 0.95;
    let ax = x.abs();
    if ax <= THRESH {
        x
    } else {
        // Branchless Padé [5/4] rational approximation for tanh(excess), clamped to <= 3.5.
        let excess = ((ax - THRESH) * (1.0 / (1.0 - THRESH))).min(3.5);
        let x2 = excess * excess;
        let x4 = x2 * x2;
        let t = excess * (945.0 + 105.0 * x2 + x4) / (945.0 + 420.0 * x2 + 15.0 * x4);
        let limited = THRESH + (1.0 - THRESH) * t;
        x.signum() * limited.clamp(0.0, 1.0)
    }
}

/// Computes a single-step smoothed sidechain ducking gain multiplier in `[min_gain, 1.0]`.
/// Pure and zero-allocation with finite/range guards for real-time audio threads.
#[inline]
pub fn compute_sidechain_duck_gain(
    key_rms: f32,
    threshold: f32,
    max_duck_linear: f32,
    current_gain: f32,
    attack_coeff: f32,
    release_coeff: f32,
) -> f32 {
    let min_gain = if max_duck_linear.is_finite() {
        max_duck_linear.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let cur = if current_gain.is_finite() {
        current_gain.clamp(min_gain, 1.0)
    } else {
        1.0
    };
    let rms = if key_rms.is_finite() {
        key_rms.max(0.0)
    } else {
        0.0
    };
    let thresh = if threshold.is_finite() {
        threshold.max(0.0)
    } else {
        f32::INFINITY
    };

    let target = if rms > thresh { min_gain } else { 1.0 };
    let coeff = if target < cur {
        if attack_coeff.is_finite() {
            attack_coeff.clamp(0.0, 1.0)
        } else {
            1.0
        }
    } else if release_coeff.is_finite() {
        release_coeff.clamp(0.0, 1.0)
    } else {
        1.0
    };

    let next = cur + (target - cur) * coeff;
    if next.is_finite() {
        next.clamp(min_gain, 1.0)
    } else {
        cur
    }
}

#[inline]
fn soft_limit_block(buf: &mut [f32]) {
    const THRESH: f32 = 0.95;
    if let Some(first) = buf.iter().position(|&s| {
        let a = s.abs();
        !a.is_finite() || a > THRESH
    }) {
        for dst in &mut buf[first..] {
            *dst = soft_limit(*dst);
        }
    }
}

thread_local! {
    static STREAMING_DSP_SCRATCH: std::cell::RefCell<Vec<f32>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

struct ThreadLocalScratchGuard(Vec<f32>);

impl ThreadLocalScratchGuard {
    #[inline]
    fn take() -> Self {
        let buf = STREAMING_DSP_SCRATCH
            .try_with(|cell| {
                cell.try_borrow_mut()
                    .map(|mut b| std::mem::take(&mut *b))
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        Self(buf)
    }
}

impl Drop for ThreadLocalScratchGuard {
    fn drop(&mut self) {
        if self.0.capacity() == 0 {
            return;
        }
        const MAX_TLS_SCRATCH_CAP: usize = 8_192;
        let mut buf = std::mem::take(&mut self.0);
        if buf.capacity() > MAX_TLS_SCRATCH_CAP {
            buf.clear();
            buf.shrink_to(MAX_TLS_SCRATCH_CAP);
        }
        let _ = STREAMING_DSP_SCRATCH.try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut()
                && buf.capacity() > slot.capacity()
            {
                *slot = buf;
            }
        });
    }
}

#[inline(always)]
fn sanitize_sample(s: f32) -> f32 {
    if s.is_finite() { s } else { 0.0 }
}

/// Real-time safe stereo mixer with zero heap allocations.
/// `out` must have even length (interleaved `[L, R, ...]`).
pub fn mix_stereo_block(inputs: &[MixInput<'_>], out: &mut [f32]) {
    out.fill(0.0);
    let frames = out.len() / 2;
    if frames == 0 {
        return;
    }
    let inv_frames = if frames > 1 {
        1.0 / (frames - 1) as f32
    } else {
        0.0
    };

    for input in inputs {
        let base_gain = db_to_linear(input.gain_db);
        if base_gain <= 0.0 {
            continue;
        }
        let (pan_l, pan_r) = pan_gains(input.pan);
        let input_frames = (input.samples.len() / 2).min(frames);
        let fade_start = sanitize_sample(input.fade_start_gain);
        let fade_end = sanitize_sample(input.fade_end_gain);
        let fade_delta = fade_end - fade_start;

        for i in 0..input_frames {
            let t = i as f32 * inv_frames;
            let fade = fade_start + fade_delta * t;
            let g_l = base_gain * fade * pan_l;
            let g_r = base_gain * fade * pan_r;
            let idx = i * 2;
            let sl = sanitize_sample(input.samples[idx]);
            let sr = sanitize_sample(input.samples[idx + 1]);
            out[idx] += sl * g_l;
            out[idx + 1] += sr * g_r;
        }
    }

    soft_limit_block(out);
}

/// Sample storage format accepted by [`render_timeline_audio_block`] (`f32` for full-precision
/// export, `i16` for half-memory preview cache).
pub trait PcmSample: Copy {
    fn to_f32(self) -> f32;
}

impl PcmSample for f32 {
    #[inline(always)]
    fn to_f32(self) -> f32 {
        if self.is_finite() { self } else { 0.0 }
    }
}

impl PcmSample for i16 {
    #[inline(always)]
    fn to_f32(self) -> f32 {
        self as f32 * (1.0 / 32768.0)
    }
}

/// Reads a stereo sample at fractional frame `src_f`, applying a box-filter anti-aliasing average
/// across `[src_f, src_f + src_step)` when downsampling (`src_step > 1.05`) and linear
/// interpolation otherwise. All source samples are sanitized against `NaN`/`Inf`.
#[inline]
fn sample_resampled_stereo<S: PcmSample>(
    pcm: &[S],
    pcm_frames: usize,
    src_f: f64,
    src_step: f64,
) -> (f32, f32) {
    if pcm_frames == 0 || !src_f.is_finite() || src_f < 0.0 {
        return (0.0, 0.0);
    }
    if src_step <= 1.05 {
        let s0 = src_f.floor() as usize;
        if s0 >= pcm_frames {
            return (0.0, 0.0);
        }
        let s1 = (s0 + 1).min(pcm_frames - 1);
        let frac = (src_f - s0 as f64) as f32;
        let l = pcm[s0 * 2].to_f32() * (1.0 - frac) + pcm[s1 * 2].to_f32() * frac;
        let r = pcm[s0 * 2 + 1].to_f32() * (1.0 - frac) + pcm[s1 * 2 + 1].to_f32() * frac;
        return (l, r);
    }

    let a = src_f;
    let b = (src_f + src_step).min(pcm_frames as f64);
    let span = b - a;
    if span <= 1e-6 {
        let s0 = (a.floor() as usize).min(pcm_frames - 1);
        return (pcm[s0 * 2].to_f32(), pcm[s0 * 2 + 1].to_f32());
    }

    if span <= 32.0 {
        let k_start = (a.floor() as usize).min(pcm_frames - 1);
        let k_end = (b.ceil() as usize).min(pcm_frames);
        let mut sum_l = 0.0_f64;
        let mut sum_r = 0.0_f64;
        let mut sum_w = 0.0_f64;
        for k in k_start..k_end {
            let lo = (k as f64).max(a);
            let hi = ((k + 1) as f64).min(b);
            let w = (hi - lo).max(0.0);
            if w > 0.0 {
                sum_l += pcm[k * 2].to_f32() as f64 * w;
                sum_r += pcm[k * 2 + 1].to_f32() as f64 * w;
                sum_w += w;
            }
        }
        if sum_w > 0.0 {
            ((sum_l / sum_w) as f32, (sum_r / sum_w) as f32)
        } else {
            (0.0, 0.0)
        }
    } else {
        // Cap per-sample work to 32 uniformly spaced taps for extreme fast-forward ratios.
        const TAPS: usize = 32;
        let step = span / TAPS as f64;
        let mut sum_l = 0.0_f64;
        let mut sum_r = 0.0_f64;
        for t in 0..TAPS {
            let idx = ((a + (t as f64 + 0.5) * step).floor() as usize).min(pcm_frames - 1);
            sum_l += pcm[idx * 2].to_f32() as f64;
            sum_r += pcm[idx * 2 + 1].to_f32() as f64;
        }
        let inv = 1.0 / TAPS as f64;
        ((sum_l * inv) as f32, (sum_r * inv) as f32)
    }
}

#[inline]
fn eval_transition_fade_gain(
    sample_pos: f64,
    left_fade: Option<(f64, f64, f64)>,
    right_fade: Option<(f64, f64, f64)>,
) -> f32 {
    let mut xfade = 1.0_f32;
    if let Some((ls_s, le_s, inv_ld)) = left_fade
        && sample_pos >= ls_s
        && sample_pos < le_s
    {
        let p = ((sample_pos - ls_s) * inv_ld).clamp(0.0, 1.0) as f32;
        xfade *= p.sqrt();
    }
    if let Some((rs_s, re_s, inv_rd)) = right_fade
        && sample_pos >= rs_s
        && sample_pos < re_s
    {
        let p = ((sample_pos - rs_s) * inv_rd).clamp(0.0, 1.0) as f32;
        xfade *= (1.0 - p).sqrt();
    }
    xfade
}

/// Mixes a single clip slice at `speed == 1.0` with no per-sample `f64`/`floor` math.
/// When `fade_endpoints` is `None`, applies constant `(gain_l, gain_r)` (SIMD-friendly).
/// When `fade_endpoints` is `Some((g0, g1))`, linearly ramps the fade gain across `[i_lo..i_hi)`.
#[allow(clippy::too_many_arguments)]
fn mix_clip_unit_speed<S: PcmSample>(
    pcm: &[S],
    pcm_frames: usize,
    src_f_at_lo: f64,
    i_lo: usize,
    i_hi: usize,
    gain_l: f32,
    gain_r: f32,
    fade_endpoints: Option<(f32, f32)>,
    out_interleaved: &mut [f32],
) {
    if i_lo >= i_hi || pcm_frames == 0 {
        return;
    }
    let skip_neg = if src_f_at_lo < 0.0 {
        (-src_f_at_lo).ceil() as usize
    } else {
        0
    };
    let i_start = i_lo.saturating_add(skip_neg);
    if i_start >= i_hi {
        return;
    }
    let src_f0 = src_f_at_lo + skip_neg as f64;
    let s0_start = src_f0.floor() as usize;
    if s0_start >= pcm_frames {
        return;
    }
    let max_count = (pcm_frames - s0_start).min(i_hi - i_start);
    if max_count == 0 {
        return;
    }
    let frac = (src_f0 - s0_start as f64) as f32;
    let near_int = frac < 1e-5;
    let total_span = (i_hi - i_lo).saturating_sub(1).max(1) as f32;

    match fade_endpoints {
        None if near_int => {
            let src_slice = &pcm[s0_start * 2..(s0_start + max_count) * 2];
            let dst_slice = &mut out_interleaved[i_start * 2..(i_start + max_count) * 2];
            for (dst_pair, src_pair) in dst_slice
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .zip(src_slice.as_chunks::<2>().0)
            {
                dst_pair[0] += src_pair[0].to_f32() * gain_l;
                dst_pair[1] += src_pair[1].to_f32() * gain_r;
            }
        }
        None => {
            let w0 = 1.0 - frac;
            let w1 = frac;
            let full_interp = max_count.min(pcm_frames.saturating_sub(1).saturating_sub(s0_start));
            for k in 0..full_interp {
                let s0 = (s0_start + k) * 2;
                let l = pcm[s0].to_f32() * w0 + pcm[s0 + 2].to_f32() * w1;
                let r = pcm[s0 + 1].to_f32() * w0 + pcm[s0 + 3].to_f32() * w1;
                let o = (i_start + k) * 2;
                out_interleaved[o] += l * gain_l;
                out_interleaved[o + 1] += r * gain_r;
            }
            for k in full_interp..max_count {
                let s0 = (s0_start + k) * 2;
                let o = (i_start + k) * 2;
                out_interleaved[o] += pcm[s0].to_f32() * gain_l;
                out_interleaved[o + 1] += pcm[s0 + 1].to_f32() * gain_r;
            }
        }
        Some((g0, g1)) => {
            let dg = (g1 - g0) / total_span;
            let mut xfade = g0 + dg * (i_start - i_lo) as f32;
            if near_int {
                for k in 0..max_count {
                    let s0 = (s0_start + k) * 2;
                    let o = (i_start + k) * 2;
                    out_interleaved[o] += pcm[s0].to_f32() * gain_l * xfade;
                    out_interleaved[o + 1] += pcm[s0 + 1].to_f32() * gain_r * xfade;
                    xfade += dg;
                }
            } else {
                let w0 = 1.0 - frac;
                let w1 = frac;
                let last_idx = pcm_frames - 1;
                for k in 0..max_count {
                    let s0 = s0_start + k;
                    let s1 = (s0 + 1).min(last_idx);
                    let l = pcm[s0 * 2].to_f32() * w0 + pcm[s1 * 2].to_f32() * w1;
                    let r = pcm[s0 * 2 + 1].to_f32() * w0 + pcm[s1 * 2 + 1].to_f32() * w1;
                    let o = (i_start + k) * 2;
                    out_interleaved[o] += l * gain_l * xfade;
                    out_interleaved[o + 1] += r * gain_r * xfade;
                    xfade += dg;
                }
            }
        }
    }
}

/// Returns `Some((g0, g1))` if the active fades cover `[block_s0, block_s1)` cleanly (so linear
/// ramp across the short audio block accurately replaces per-sample `sqrt()`), or `None` if a
/// fade boundary falls strictly inside the block.
#[inline]
fn try_linearize_fades(
    block_s0: f64,
    block_s1_last: f64,
    left_fade: Option<(f64, f64, f64)>,
    right_fade: Option<(f64, f64, f64)>,
) -> Option<(f32, f32)> {
    if let Some((ls, le, _)) = left_fade
        && !(block_s0 >= ls && block_s1_last < le)
    {
        return None;
    }
    if let Some((rs, re, _)) = right_fade
        && !(block_s0 >= rs && block_s1_last < re)
    {
        return None;
    }
    let g0 = eval_transition_fade_gain(block_s0, left_fade, right_fade);
    let g1 = eval_transition_fade_gain(block_s1_last, left_fade, right_fade);
    Some((g0, g1))
}

/// Evaluates clip linear gain endpoints `(gain_start, gain_end, has_gain_ramp)` over
/// `[block_t0, block_t1)` with zero heap allocations. Uses a constant fast-path when no
/// `volume_db` keyframes exist or when the gain is flat across the block.
#[inline]
fn eval_clip_block_gain(
    clip: &kadr_core::Clip,
    block_t0: kadr_core::Time,
    block_t1: kadr_core::Time,
) -> (f32, f32, bool) {
    if clip.keyframes.volume_db.is_empty() {
        let g = db_to_linear(clip.audio.gain_db);
        (g, g, false)
    } else {
        let g0 = db_to_linear(clip.eval_gain_db(block_t0 - clip.timeline_start));
        let g1 = db_to_linear(clip.eval_gain_db(block_t1 - clip.timeline_start));
        let ramps = (g1 - g0).abs() >= 1e-6;
        (g0, g1, ramps)
    }
}

/// Returns `true` when clip-level fade-in or fade-out overlaps `[i_lo..i_hi)`.
#[inline]
fn clip_fade_overlaps_range(
    clip: &kadr_core::Clip,
    dsp: &kadr_core::ClipAudioDsp,
    start_frame: u64,
    i_lo: usize,
    i_hi: usize,
    sr: f64,
) -> bool {
    if !dsp.has_fades() || i_lo >= i_hi {
        return false;
    }
    let t_lo = kadr_core::Time::from_secs_f64((start_frame + i_lo as u64) as f64 / sr);
    let t_hi = kadr_core::Time::from_secs_f64((start_frame + (i_hi - 1) as u64) as f64 / sr);
    let local_lo = t_lo - clip.timeline_start;
    let local_hi = t_hi - clip.timeline_start;
    let in_fade_in = dsp.fade_in > kadr_core::Time::ZERO && local_lo < dsp.fade_in;
    let in_fade_out = dsp.fade_out > kadr_core::Time::ZERO
        && kadr_core::Time(clip.duration.0.saturating_sub(local_hi.0)) < dsp.fade_out;
    in_fade_in || in_fade_out
}

/// Mixes `[start_frame .. start_frame + frame_count)` of `timeline` into `out_interleaved`
/// (`len == frame_count * 2`) with sample-accurate clip bounds, gain/pan, clip DSP (EQ,
/// dynamics, cosine fade-in/out), and transition crossfades.
pub fn render_timeline_audio_block<'a, S, F>(
    timeline: &kadr_core::Timeline,
    sample_rate: u32,
    start_frame: u64,
    frame_count: usize,
    mut pcm_lookup: F,
    out_interleaved: &mut [f32],
) where
    S: PcmSample + 'a,
    F: FnMut(kadr_core::MediaId) -> Option<&'a [S]>,
{
    out_interleaved.fill(0.0);
    let Some(needed_out) = frame_count.checked_mul(2) else {
        return;
    };
    if frame_count == 0 || sample_rate == 0 || out_interleaved.len() < needed_out {
        return;
    }

    let sr = sample_rate as f64;
    let block_t0 = kadr_core::Time::from_secs_f64(start_frame as f64 / sr);
    let block_t1 = kadr_core::Time::from_secs_f64((start_frame + frame_count as u64) as f64 / sr);
    let inv_n = 1.0 / (frame_count - 1).max(1) as f32;

    // Lazily allocated only if at least one active clip has EQ or dynamics enabled (0 allocs on fast path).
    let mut dsp_scratch: Vec<f32> = Vec::new();

    for trk in timeline.audible_audio_tracks() {
        let max_tr_pad = trk
            .transitions
            .iter()
            .map(|tr| tr.duration)
            .max()
            .unwrap_or(kadr_core::Time::ZERO);
        let search_t0 = kadr_core::Time(block_t0.0.saturating_sub(max_tr_pad.0));
        let search_t1 = kadr_core::Time(block_t1.0.saturating_add(max_tr_pad.0));
        let clip_range = trk.visible_clip_range(search_t0, search_t1);

        for idx in clip_range {
            let clip = &trk.clips[idx];

            // Check if adjacent transitions extend clip's effective span via handles
            let left_tr = if idx > 0 && !trk.transitions.is_empty() {
                let prev = &trk.clips[idx - 1];
                trk.transitions
                    .iter()
                    .find(|tr| tr.left == prev.id && tr.right == clip.id)
                    .map(|tr| tr.span_at_junction(prev.timeline_end()))
            } else {
                None
            };
            let right_tr = if !trk.transitions.is_empty() {
                trk.clips.get(idx + 1).and_then(|next| {
                    trk.transitions
                        .iter()
                        .find(|tr| tr.left == clip.id && tr.right == next.id)
                        .map(|tr| tr.span_at_junction(clip.timeline_end()))
                })
            } else {
                None
            };

            let eff_start = left_tr.map(|(s, _)| s).unwrap_or(clip.timeline_start);
            let eff_end = right_tr.map(|(_, e)| e).unwrap_or(clip.timeline_end());

            if eff_end <= block_t0 || eff_start >= block_t1 {
                continue;
            }

            let (gain_start, gain_end, has_gain_ramp) =
                eval_clip_block_gain(clip, block_t0, block_t1);
            if gain_start <= 0.0 && gain_end <= 0.0 {
                continue;
            }

            let Some(pcm) = pcm_lookup(clip.source) else {
                continue;
            };
            let pcm_frames = pcm.len() / 2;
            if pcm_frames == 0 {
                continue;
            }

            let (pan_l, pan_r) = pan_gains(clip.audio.pan);
            let gain_l = gain_start * pan_l;
            let gain_r = gain_start * pan_r;
            let gain_delta = gain_end - gain_start;

            let eff_start_s = eff_start.as_secs_f64();
            let eff_end_s = eff_end.as_secs_f64();
            if !eff_start_s.is_finite() || !eff_end_s.is_finite() {
                continue;
            }
            let start_f64 = start_frame as f64;
            let fc_f64 = frame_count as f64;
            let mut i_lo = ((eff_start_s * sr).floor() - start_f64).clamp(0.0, fc_f64) as usize;
            while i_lo < frame_count
                && kadr_core::Time::from_secs_f64((start_frame + i_lo as u64) as f64 / sr)
                    < eff_start
            {
                i_lo += 1;
            }
            let mut i_hi =
                ((eff_end_s * sr).ceil() - start_f64).clamp(i_lo as f64, fc_f64) as usize;
            while i_hi > i_lo
                && kadr_core::Time::from_secs_f64((start_frame + (i_hi - 1) as u64) as f64 / sr)
                    >= eff_end
            {
                i_hi -= 1;
            }
            if i_lo >= i_hi {
                continue;
            }

            let src_step = clip.speed.as_f64();
            // Reverse playback (negative speed) is not yet supported in audio mixing; output silence.
            if !src_step.is_finite() || src_step <= 0.0 {
                continue;
            }
            let clip_start_sample = clip.timeline_start.as_secs_f64() * sr;
            let source_in_frames = clip.source_in.as_secs_f64() * sr;

            let block_s0 = (start_frame + i_lo as u64) as f64;
            let block_s1 = (start_frame + i_hi as u64) as f64;
            let left_fade = left_tr
                .map(|(ls, le)| {
                    let ls_s = ls.as_secs_f64() * sr;
                    let le_s = le.as_secs_f64() * sr;
                    let inv = 1.0 / (le_s - ls_s).max(1e-9);
                    (ls_s, le_s, inv)
                })
                .filter(|&(ls, le, _)| block_s1 > ls && block_s0 < le);
            let right_fade = right_tr
                .map(|(rs, re)| {
                    let rs_s = rs.as_secs_f64() * sr;
                    let re_s = re.as_secs_f64() * sr;
                    let inv = 1.0 / (re_s - rs_s).max(1e-9);
                    (rs_s, re_s, inv)
                })
                .filter(|&(rs, re, _)| block_s1 > rs && block_s0 < re);

            let dsp = clip.audio_dsp();
            let needs_dsp = dsp.has_eq() || dsp.has_dynamics();
            let clip_fade_active =
                clip_fade_overlaps_range(clip, &dsp, start_frame, i_lo, i_hi, sr);

            {
                let dst: &mut [f32] = if needs_dsp {
                    let needed_out = frame_count * 2;
                    if dsp_scratch.len() < needed_out {
                        dsp_scratch.resize(needed_out, 0.0);
                    }
                    dsp_scratch[i_lo * 2..i_hi * 2].fill(0.0);
                    &mut dsp_scratch[..needed_out]
                } else {
                    &mut out_interleaved[..frame_count * 2]
                };

                let mut mixed_fast = false;
                if !clip_fade_active && (src_step - 1.0).abs() < 1e-9 {
                    if !has_gain_ramp {
                        if left_fade.is_none() && right_fade.is_none() {
                            mix_clip_unit_speed(
                                pcm,
                                pcm_frames,
                                source_in_frames
                                    + ((start_frame + i_lo as u64) as f64 - clip_start_sample),
                                i_lo,
                                i_hi,
                                gain_l,
                                gain_r,
                                None,
                                dst,
                            );
                            mixed_fast = true;
                        } else if let Some(endpoints) = try_linearize_fades(
                            block_s0,
                            (start_frame + (i_hi - 1) as u64) as f64,
                            left_fade,
                            right_fade,
                        ) {
                            mix_clip_unit_speed(
                                pcm,
                                pcm_frames,
                                source_in_frames
                                    + ((start_frame + i_lo as u64) as f64 - clip_start_sample),
                                i_lo,
                                i_hi,
                                gain_l,
                                gain_r,
                                Some(endpoints),
                                dst,
                            );
                            mixed_fast = true;
                        }
                    } else if left_fade.is_none() && right_fade.is_none() {
                        let g_lo = gain_start + gain_delta * (i_lo as f32 * inv_n);
                        let g_hi = gain_start + gain_delta * ((i_hi - 1) as f32 * inv_n);
                        mix_clip_unit_speed(
                            pcm,
                            pcm_frames,
                            source_in_frames
                                + ((start_frame + i_lo as u64) as f64 - clip_start_sample),
                            i_lo,
                            i_hi,
                            pan_l,
                            pan_r,
                            Some((g_lo, g_hi)),
                            dst,
                        );
                        mixed_fast = true;
                    }
                }

                if !mixed_fast {
                    if has_gain_ramp || clip_fade_active {
                        for i in i_lo..i_hi {
                            let sample_pos = (start_frame + i as u64) as f64;
                            let src_f =
                                source_in_frames + (sample_pos - clip_start_sample) * src_step;
                            if src_f < 0.0 || src_f >= pcm_frames as f64 {
                                continue;
                            }
                            let g = if has_gain_ramp {
                                gain_start + gain_delta * (i as f32 * inv_n)
                            } else {
                                gain_start
                            };
                            let clip_fade = if clip_fade_active {
                                let local_t = kadr_core::Time::from_secs_f64(sample_pos / sr)
                                    - clip.timeline_start;
                                crate::dsp::eval_fade_gain(
                                    local_t,
                                    clip.duration,
                                    dsp.fade_in,
                                    dsp.fade_out,
                                )
                            } else {
                                1.0
                            };
                            let scale = g
                                * clip_fade
                                * eval_transition_fade_gain(sample_pos, left_fade, right_fade);
                            let (l, r) = sample_resampled_stereo(pcm, pcm_frames, src_f, src_step);

                            let out_i = i * 2;
                            dst[out_i] += l * pan_l * scale;
                            dst[out_i + 1] += r * pan_r * scale;
                        }
                    } else {
                        for i in i_lo..i_hi {
                            let sample_pos = (start_frame + i as u64) as f64;
                            let src_f =
                                source_in_frames + (sample_pos - clip_start_sample) * src_step;
                            if src_f < 0.0 || src_f >= pcm_frames as f64 {
                                continue;
                            }
                            let xfade =
                                eval_transition_fade_gain(sample_pos, left_fade, right_fade);
                            let (l, r) = sample_resampled_stereo(pcm, pcm_frames, src_f, src_step);

                            let out_i = i * 2;
                            dst[out_i] += l * gain_l * xfade;
                            dst[out_i + 1] += r * gain_r * xfade;
                        }
                    }
                }
            }

            if needs_dsp {
                let slice = &mut dsp_scratch[i_lo * 2..i_hi * 2];
                crate::dsp::process_block_dsp(slice, sample_rate, &dsp);
                for (out_s, &dsp_s) in out_interleaved[i_lo * 2..i_hi * 2]
                    .iter_mut()
                    .zip(slice.iter())
                {
                    *out_s += dsp_s;
                }
            }
        }
    }

    soft_limit_block(&mut out_interleaved[..frame_count * 2]);
}

/// Mixes `[start_frame .. start_frame + frame_count)` of `timeline` into `out_interleaved`
/// (`len == frame_count * 2`) by requesting only the narrow source sample window needed for each
/// active clip via `fill_source_window(clip_id, media_id, src_start_frame, src_frame_count, dst)`.
///
/// This enables constant-memory streaming audio playback (chunked LRU) and streaming export
/// without buffering entire audio files in RAM.
pub fn render_timeline_audio_block_streaming<F>(
    timeline: &kadr_core::Timeline,
    sample_rate: u32,
    start_frame: u64,
    frame_count: usize,
    clip_scratch: &mut Vec<f32>,
    fill_source_window: F,
    out_interleaved: &mut [f32],
) where
    F: FnMut(kadr_core::ClipId, kadr_core::MediaId, u64, usize, &mut [f32]) -> bool,
{
    render_timeline_audio_block_streaming_with_dsp(
        timeline,
        sample_rate,
        start_frame,
        frame_count,
        clip_scratch,
        fill_source_window,
        None,
        out_interleaved,
    );
}

/// Same as [`render_timeline_audio_block_streaming`], but accepts an optional map of persistent
/// per-clip [`crate::dsp::ClipDspState`] instances so EQ biquads and dynamics envelopes carry
/// cleanly across consecutive audio blocks without clicks.
#[allow(clippy::too_many_arguments)]
pub fn render_timeline_audio_block_streaming_with_dsp<F>(
    timeline: &kadr_core::Timeline,
    sample_rate: u32,
    start_frame: u64,
    frame_count: usize,
    clip_scratch: &mut Vec<f32>,
    mut fill_source_window: F,
    mut dsp_states: Option<
        &mut std::collections::HashMap<kadr_core::ClipId, crate::dsp::ClipDspState>,
    >,
    out_interleaved: &mut [f32],
) where
    F: FnMut(kadr_core::ClipId, kadr_core::MediaId, u64, usize, &mut [f32]) -> bool,
{
    out_interleaved.fill(0.0);
    let Some(needed_out) = frame_count.checked_mul(2) else {
        return;
    };
    if frame_count == 0 || sample_rate == 0 || out_interleaved.len() < needed_out {
        return;
    }

    let sr = sample_rate as f64;
    let block_t0 = kadr_core::Time::from_secs_f64(start_frame as f64 / sr);
    let block_t1 = kadr_core::Time::from_secs_f64((start_frame + frame_count as u64) as f64 / sr);
    let inv_n = 1.0 / (frame_count - 1).max(1) as f32;

    // Lazily borrows a thread-local scratch buffer only if at least one active clip has EQ or dynamics enabled.
    let mut dsp_guard: Option<ThreadLocalScratchGuard> = None;

    for trk in timeline.audible_audio_tracks() {
        let max_tr_pad = trk
            .transitions
            .iter()
            .map(|tr| tr.duration)
            .max()
            .unwrap_or(kadr_core::Time::ZERO);
        let search_t0 = kadr_core::Time(block_t0.0.saturating_sub(max_tr_pad.0));
        let search_t1 = kadr_core::Time(block_t1.0.saturating_add(max_tr_pad.0));
        let clip_range = trk.visible_clip_range(search_t0, search_t1);

        for idx in clip_range {
            let clip = &trk.clips[idx];

            let left_tr = if idx > 0 && !trk.transitions.is_empty() {
                let prev = &trk.clips[idx - 1];
                trk.transitions
                    .iter()
                    .find(|tr| tr.left == prev.id && tr.right == clip.id)
                    .map(|tr| tr.span_at_junction(prev.timeline_end()))
            } else {
                None
            };
            let right_tr = if !trk.transitions.is_empty() {
                trk.clips.get(idx + 1).and_then(|next| {
                    trk.transitions
                        .iter()
                        .find(|tr| tr.left == clip.id && tr.right == next.id)
                        .map(|tr| tr.span_at_junction(clip.timeline_end()))
                })
            } else {
                None
            };

            let eff_start = left_tr.map(|(s, _)| s).unwrap_or(clip.timeline_start);
            let eff_end = right_tr.map(|(_, e)| e).unwrap_or(clip.timeline_end());

            if eff_end <= block_t0 || eff_start >= block_t1 {
                continue;
            }

            let (gain_start, gain_end, has_gain_ramp) =
                eval_clip_block_gain(clip, block_t0, block_t1);
            if gain_start <= 0.0 && gain_end <= 0.0 {
                continue;
            }
            let (pan_l, pan_r) = pan_gains(clip.audio.pan);
            let gain_l = gain_start * pan_l;
            let gain_r = gain_start * pan_r;
            let gain_delta = gain_end - gain_start;

            let eff_start_s = eff_start.as_secs_f64();
            let eff_end_s = eff_end.as_secs_f64();
            if !eff_start_s.is_finite() || !eff_end_s.is_finite() {
                continue;
            }
            let start_f64 = start_frame as f64;
            let fc_f64 = frame_count as f64;
            let mut i_lo = ((eff_start_s * sr).floor() - start_f64).clamp(0.0, fc_f64) as usize;
            while i_lo < frame_count
                && kadr_core::Time::from_secs_f64((start_frame + i_lo as u64) as f64 / sr)
                    < eff_start
            {
                i_lo += 1;
            }
            let mut i_hi =
                ((eff_end_s * sr).ceil() - start_f64).clamp(i_lo as f64, fc_f64) as usize;
            while i_hi > i_lo
                && kadr_core::Time::from_secs_f64((start_frame + (i_hi - 1) as u64) as f64 / sr)
                    >= eff_end
            {
                i_hi -= 1;
            }
            if i_lo >= i_hi {
                continue;
            }

            let src_step = clip.speed.as_f64();
            // Reverse playback (negative speed) is not yet supported in audio mixing; output silence.
            if !src_step.is_finite() || src_step <= 0.0 {
                continue;
            }
            let clip_start_sample = clip.timeline_start.as_secs_f64() * sr;
            let source_in_frames = clip.source_in.as_secs_f64() * sr;

            let src_f_lo = source_in_frames
                + ((start_frame + i_lo as u64) as f64 - clip_start_sample) * src_step;
            let src_f_hi = source_in_frames
                + ((start_frame + (i_hi - 1) as u64) as f64 - clip_start_sample) * src_step;
            if src_f_hi + src_step < 0.0 {
                continue;
            }
            let s_min = src_f_lo.max(0.0).floor() as u64;
            let s_max = (src_f_hi + src_step.max(1.0)).max(0.0).ceil() as u64;
            let raw_win_frames = s_max.saturating_sub(s_min).saturating_add(1);
            let win_frames = if raw_win_frames > MAX_WIN_FRAMES as u64 {
                tracing::warn!(
                    clip_id = ?clip.id,
                    requested_frames = raw_win_frames,
                    max_frames = MAX_WIN_FRAMES,
                    src_step,
                    "streaming audio window exceeds MAX_WIN_FRAMES; clamping read window"
                );
                MAX_WIN_FRAMES
            } else {
                raw_win_frames as usize
            };
            if win_frames == 0 {
                continue;
            }
            let Some(needed_samples) = win_frames.checked_mul(2) else {
                continue;
            };
            if clip_scratch.len() < needed_samples {
                clip_scratch.resize(needed_samples, 0.0);
            }
            let win_buf = &mut clip_scratch[..needed_samples];
            win_buf.fill(0.0);
            if !fill_source_window(clip.id, clip.source, s_min, win_frames, win_buf) {
                continue;
            }

            let block_s0 = (start_frame + i_lo as u64) as f64;
            let block_s1 = (start_frame + i_hi as u64) as f64;
            let left_fade = left_tr
                .map(|(ls, le)| {
                    let ls_s = ls.as_secs_f64() * sr;
                    let le_s = le.as_secs_f64() * sr;
                    let inv = 1.0 / (le_s - ls_s).max(1e-9);
                    (ls_s, le_s, inv)
                })
                .filter(|&(ls, le, _)| block_s1 > ls && block_s0 < le);
            let right_fade = right_tr
                .map(|(rs, re)| {
                    let rs_s = rs.as_secs_f64() * sr;
                    let re_s = re.as_secs_f64() * sr;
                    let inv = 1.0 / (re_s - rs_s).max(1e-9);
                    (rs_s, re_s, inv)
                })
                .filter(|&(rs, re, _)| block_s1 > rs && block_s0 < re);

            let dsp = clip.audio_dsp();
            let needs_dsp = dsp.has_eq() || dsp.has_dynamics();
            let clip_fade_active =
                clip_fade_overlaps_range(clip, &dsp, start_frame, i_lo, i_hi, sr);

            {
                let dst: &mut [f32] = if needs_dsp {
                    let dsp_scratch = &mut dsp_guard
                        .get_or_insert_with(ThreadLocalScratchGuard::take)
                        .0;
                    let needed_out = frame_count * 2;
                    if dsp_scratch.len() < needed_out {
                        dsp_scratch.resize(needed_out, 0.0);
                    }
                    dsp_scratch[i_lo * 2..i_hi * 2].fill(0.0);
                    &mut dsp_scratch[..needed_out]
                } else {
                    &mut out_interleaved[..frame_count * 2]
                };

                let mut mixed_fast = false;
                if !clip_fade_active && (src_step - 1.0).abs() < 1e-9 {
                    let src_f_at_lo = (source_in_frames - s_min as f64)
                        + ((start_frame + i_lo as u64) as f64 - clip_start_sample);
                    if !has_gain_ramp {
                        if left_fade.is_none() && right_fade.is_none() {
                            mix_clip_unit_speed(
                                win_buf,
                                win_frames,
                                src_f_at_lo,
                                i_lo,
                                i_hi,
                                gain_l,
                                gain_r,
                                None,
                                dst,
                            );
                            mixed_fast = true;
                        } else if let Some(endpoints) = try_linearize_fades(
                            block_s0,
                            (start_frame + (i_hi - 1) as u64) as f64,
                            left_fade,
                            right_fade,
                        ) {
                            mix_clip_unit_speed(
                                win_buf,
                                win_frames,
                                src_f_at_lo,
                                i_lo,
                                i_hi,
                                gain_l,
                                gain_r,
                                Some(endpoints),
                                dst,
                            );
                            mixed_fast = true;
                        }
                    } else if left_fade.is_none() && right_fade.is_none() {
                        let g_lo = gain_start + gain_delta * (i_lo as f32 * inv_n);
                        let g_hi = gain_start + gain_delta * ((i_hi - 1) as f32 * inv_n);
                        mix_clip_unit_speed(
                            win_buf,
                            win_frames,
                            src_f_at_lo,
                            i_lo,
                            i_hi,
                            pan_l,
                            pan_r,
                            Some((g_lo, g_hi)),
                            dst,
                        );
                        mixed_fast = true;
                    }
                }

                if !mixed_fast {
                    if has_gain_ramp || clip_fade_active {
                        for i in i_lo..i_hi {
                            let sample_pos = (start_frame + i as u64) as f64;
                            let src_f =
                                source_in_frames + (sample_pos - clip_start_sample) * src_step;
                            let rel_f = src_f - s_min as f64;
                            if rel_f < 0.0 || rel_f >= win_frames as f64 {
                                continue;
                            }
                            let g = if has_gain_ramp {
                                gain_start + gain_delta * (i as f32 * inv_n)
                            } else {
                                gain_start
                            };
                            let clip_fade = if clip_fade_active {
                                let local_t = kadr_core::Time::from_secs_f64(sample_pos / sr)
                                    - clip.timeline_start;
                                crate::dsp::eval_fade_gain(
                                    local_t,
                                    clip.duration,
                                    dsp.fade_in,
                                    dsp.fade_out,
                                )
                            } else {
                                1.0
                            };
                            let scale = g
                                * clip_fade
                                * eval_transition_fade_gain(sample_pos, left_fade, right_fade);
                            let (l, r) =
                                sample_resampled_stereo(win_buf, win_frames, rel_f, src_step);

                            let out_i = i * 2;
                            dst[out_i] += l * pan_l * scale;
                            dst[out_i + 1] += r * pan_r * scale;
                        }
                    } else {
                        for i in i_lo..i_hi {
                            let sample_pos = (start_frame + i as u64) as f64;
                            let src_f =
                                source_in_frames + (sample_pos - clip_start_sample) * src_step;
                            let rel_f = src_f - s_min as f64;
                            if rel_f < 0.0 || rel_f >= win_frames as f64 {
                                continue;
                            }
                            let xfade =
                                eval_transition_fade_gain(sample_pos, left_fade, right_fade);
                            let (l, r) =
                                sample_resampled_stereo(win_buf, win_frames, rel_f, src_step);

                            let out_i = i * 2;
                            dst[out_i] += l * gain_l * xfade;
                            dst[out_i + 1] += r * gain_r * xfade;
                        }
                    }
                }
            }

            if needs_dsp {
                let dsp_scratch = &mut dsp_guard
                    .get_or_insert_with(ThreadLocalScratchGuard::take)
                    .0;
                let slice = &mut dsp_scratch[i_lo * 2..i_hi * 2];
                if let Some(states) = dsp_states.as_deref_mut() {
                    let state = states
                        .entry(clip.id)
                        .or_insert_with(|| crate::dsp::ClipDspState::new(sample_rate, &dsp));
                    state.process_interleaved(slice, sample_rate, &dsp);
                } else {
                    crate::dsp::process_block_dsp(slice, sample_rate, &dsp);
                }
                for (out_s, &dsp_s) in out_interleaved[i_lo * 2..i_hi * 2]
                    .iter_mut()
                    .zip(slice.iter())
                {
                    *out_s += dsp_s;
                }
            }
        }
    }

    soft_limit_block(&mut out_interleaved[..frame_count * 2]);
}

pub mod meter;
pub mod mixer;
pub mod sink;
pub mod waveform;

pub use meter::{AudioMeterState, CLIP_THRESHOLD, METER_MIN_DB, MeterSnapshot, linear_to_dbfs};
pub use mixer::{
    MixInput, PcmSample, db_to_linear, mix_stereo_block, pan_gains, render_timeline_audio_block,
    render_timeline_audio_block_streaming,
};
pub use sink::{AudioError, AudioSink, CpalSink, NullSink};
pub use waveform::{WaveformCache, WaveformPeaks};

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn db_and_pan_math() {
        assert!((db_to_linear(0.0) - 1.0).abs() < 1e-6);
        assert!((db_to_linear(-6.0206) - 0.5).abs() < 1e-3);
        assert_eq!(db_to_linear(-100.0), 0.0);

        let (l, r) = pan_gains(0.0);
        assert!((l - 1.0).abs() < 1e-5 && (r - 1.0).abs() < 1e-5);
        let (l_left, r_left) = pan_gains(-1.0);
        assert!(l_left > 1.3 && r_left.abs() < 1e-5);
    }

    #[test]
    fn mix_and_soft_limiter_clamp() {
        let a = [0.8_f32; 8];
        let b = [0.8_f32; 8];
        let mut out = [0.0_f32; 8];
        mix_stereo_block(
            &[
                MixInput {
                    samples: &a,
                    gain_db: 0.0,
                    pan: 0.0,
                    fade_start_gain: 1.0,
                    fade_end_gain: 1.0,
                },
                MixInput {
                    samples: &b,
                    gain_db: 0.0,
                    pan: 0.0,
                    fade_start_gain: 1.0,
                    fade_end_gain: 1.0,
                },
            ],
            &mut out,
        );
        for s in out {
            assert!((-1.0..=1.0).contains(&s), "out of range: {s}");
            assert!(s > 0.95, "expected soft limit above 0.95, got {s}");
        }
    }

    #[test]
    fn null_sink_clock_play_pause_reset() {
        let mut sink = NullSink::new(48_000);
        let mut prod = sink.take_producer().unwrap();
        assert_eq!(sink.played_samples(), 0);
        sink.set_playing(true);
        thread::sleep(Duration::from_millis(25));
        sink.set_playing(false);
        let advanced = sink.played_samples();
        assert!(advanced >= 400, "expected clock to advance, got {advanced}");

        prod.push(0.5).unwrap();
        sink.advance();
        sink.reset_clock(12_345);
        assert_eq!(sink.played_samples(), 12_345);
    }

    #[test]
    fn waveform_compute_and_query() {
        // 4800 frames of 1kHz-ish ramp
        let mut buf = vec![0.0_f32; 4800 * 2];
        for i in 0..4800 {
            let v = (i as f32 / 100.0).sin() * 0.75;
            buf[i * 2] = v;
            buf[i * 2 + 1] = v;
        }
        let peaks = WaveformPeaks::compute(&buf, 240);
        assert_eq!(peaks.peaks.len(), 20);
        let cols = peaks.query_range(0.0, 0.1, 48_000, 10);
        assert_eq!(cols.len(), 10);
        assert!(cols.iter().any(|&(mn, mx)| mn < -0.2 && mx > 0.2));
    }

    #[test]
    fn waveform_mipmap_query_range_into_preserves_envelope() {
        // 10_000 peaks (~50s at 48kHz / 240 spp) with a sharp impulse in the middle
        let mut raw = vec![(-0.05_f32, 0.05_f32); 10_000];
        raw[5_123] = (-0.95, 0.92);
        let peaks = WaveformPeaks::from_peaks(240, raw);
        let mut scratch = Vec::new();
        peaks.query_range_into(0.0, 50.0, 48_000, 50, &mut scratch);
        assert_eq!(scratch.len(), 50);
        // The bin covering peak 5123 (around index 25) must preserve the impulse min/max
        let max_hi = scratch.iter().map(|&(_, hi)| hi).fold(f32::MIN, f32::max);
        let min_lo = scratch.iter().map(|&(lo, _)| lo).fold(f32::MAX, f32::min);
        assert!((max_hi - 0.92).abs() < 1e-5, "max_hi={max_hi}");
        assert!((min_lo - (-0.95)).abs() < 1e-5, "min_lo={min_lo}");
    }

    #[test]
    fn render_timeline_audio_with_speed_and_crossfade() {
        use kadr_core::{
            Clip, MediaId, Rational, StreamIndex, Time, Timeline, Track, TrackKind, Transition,
        };

        let m_left = MediaId::new();
        let m_right = MediaId::new();
        // Speed 2x over 1.2s effective span reaches source_t = 0.25 + 2.4 = 2.65s; allocate 3s.
        let pcm_left = vec![0.4_f32; 48_000 * 3 * 2];
        let pcm_right = vec![-0.4_f32; 48_000 * 2 * 2];

        let mut c1 = Clip::new(
            m_left,
            StreamIndex(0),
            Time::ZERO,
            Time::from_secs_f64(0.25),
            Time::from_secs_f64(1.0),
        );
        c1.speed = Rational::new(2, 1);
        let c1_id = c1.id;

        let c2 = Clip::new(
            m_right,
            StreamIndex(0),
            Time::from_secs_f64(1.0),
            Time::from_secs_f64(0.5),
            Time::from_secs_f64(1.0),
        );
        let c2_id = c2.id;

        let mut a1 = Track::new("A1", TrackKind::Audio);
        a1.clips.push(c1);
        a1.clips.push(c2);
        a1.transitions
            .push(Transition::new(c1_id, c2_id, Time::from_secs_f64(0.4)));

        let timeline = Timeline {
            video_tracks: vec![],
            audio_tracks: vec![a1],
            markers: vec![],
            captions: vec![],
        };

        let mut out = vec![0.0_f32; 512 * 2];
        // Left-only region at 0.2s -> +0.4
        render_timeline_audio_block(
            &timeline,
            48_000,
            (0.2_f64 * 48_000.0) as u64,
            512,
            |id| {
                if id == m_left {
                    Some(&pcm_left)
                } else if id == m_right {
                    Some(&pcm_right)
                } else {
                    None
                }
            },
            &mut out,
        );
        assert!((out[0] - 0.4).abs() < 1e-4, "left sample={}", out[0]);

        // Mid-crossfade at t = 1.0s -> equal-power sqrt(0.5)*(+0.4 - 0.4) ~= 0.0
        render_timeline_audio_block(
            &timeline,
            48_000,
            48_000,
            512,
            |id| {
                if id == m_left {
                    Some(&pcm_left)
                } else if id == m_right {
                    Some(&pcm_right)
                } else {
                    None
                }
            },
            &mut out,
        );
        assert!(out[0].abs() < 0.05, "crossfade midpoint={}", out[0]);
    }

    #[test]
    fn audio_meter_peaks_clip_and_decay() {
        let meter = AudioMeterState::new();
        let snap0 = meter.snapshot();
        assert_eq!(snap0.peak_l, 0.0);
        assert!(!snap0.clipped_l);

        // Push stereo block with L=0.5, R=1.0 (R clips at >= 0.999)
        let block = [0.5_f32, 1.0_f32, -0.5_f32, -1.0_f32];
        meter.push_stereo_interleaved(&block);
        let snap1 = meter.snapshot();
        assert!((snap1.peak_l - 0.5).abs() < 1e-4);
        assert!((snap1.peak_r - 1.0).abs() < 1e-4);
        assert!(!snap1.clipped_l);
        assert!(snap1.clipped_r);
        assert!((snap1.peak_r_db() - 0.0).abs() < 0.1);

        // Reset clip clears latch & peak hold
        meter.reset_clip();
        let snap2 = meter.snapshot();
        assert!(!snap2.clipped_r);
        assert_eq!(snap2.hold_r, 0.0);

        // Silence decay brings peak down smoothly
        for _ in 0..20 {
            meter.decay_silence();
        }
        let snap3 = meter.snapshot();
        assert!(snap3.peak_r < 0.1);
    }

    #[test]
    fn audit_meter_denormal_flush_nan_guard_and_dt_ballistics() {
        let meter = AudioMeterState::new();
        // NaN / Inf inputs must not poison peak/rms/hold
        meter.record_block_dt(f32::NAN, f32::INFINITY, f32::NAN, f32::NEG_INFINITY, 0.01);
        let snap_nan = meter.snapshot();
        assert_eq!(snap_nan.peak_l, 0.0);
        assert_eq!(snap_nan.peak_r, 0.0);
        assert_eq!(snap_nan.rms_l, 0.0);
        assert_eq!(snap_nan.rms_r, 0.0);

        // Push a full-scale signal, then decay with explicit dt until exact 0.0 (no subnormals)
        meter.record_block_dt(0.8, 0.8, 0.6, 0.6, 0.02);
        for _ in 0..200 {
            meter.decay_silence_dt(0.033);
        }
        let snap_zero = meter.snapshot();
        assert_eq!(snap_zero.peak_l, 0.0);
        assert_eq!(snap_zero.peak_r, 0.0);
        assert_eq!(snap_zero.rms_l, 0.0);
        assert_eq!(snap_zero.rms_r, 0.0);
        assert_eq!(snap_zero.hold_l, 0.0);
        assert_eq!(snap_zero.hold_r, 0.0);

        // Buffer-size invariance: 10 x 10ms silence decays == 1 x 100ms silence decay
        let m_small = AudioMeterState::new();
        let m_large = AudioMeterState::new();
        m_small.record_block_dt(0.9, 0.9, 0.5, 0.5, 0.01);
        m_large.record_block_dt(0.9, 0.9, 0.5, 0.5, 0.01);
        for _ in 0..10 {
            m_small.decay_silence_dt(0.01);
        }
        m_large.decay_silence_dt(0.10);
        assert!((m_small.snapshot().peak_l - m_large.snapshot().peak_l).abs() < 1e-4);
        assert!((m_small.snapshot().rms_l - m_large.snapshot().rms_l).abs() < 1e-4);
    }

    #[test]
    fn v023_nan_isolation_antialiasing_waveform_and_meter_cas() {
        use kadr_core::{Clip, MediaId, Rational, StreamIndex, Time, Timeline, Track, TrackKind};

        // 1. A NaN/Inf sample in one track must not poison clean audio from another track.
        let bad = [f32::NAN, f32::INFINITY, 0.2, 0.2];
        let good = [0.5_f32, -0.5, 0.3, -0.3];
        let mut out = [0.0_f32; 4];
        mix_stereo_block(
            &[
                MixInput {
                    samples: &bad,
                    gain_db: 0.0,
                    pan: 0.0,
                    fade_start_gain: 1.0,
                    fade_end_gain: 1.0,
                },
                MixInput {
                    samples: &good,
                    gain_db: 0.0,
                    pan: 0.0,
                    fade_start_gain: 1.0,
                    fade_end_gain: 1.0,
                },
            ],
            &mut out,
        );
        assert!(out.iter().all(|s| s.is_finite()));
        assert!((out[0] - 0.5).abs() < 1e-4, "out[0]={}", out[0]);
        assert!((out[1] - (-0.5)).abs() < 1e-4, "out[1]={}", out[1]);

        // 2. Speed 2x anti-aliasing suppresses Nyquist (+1, -1, +1, -1) oscillation instead of aliasing to +1.
        let mid = MediaId::new();
        let mut nyquist = vec![0.0_f32; 2048 * 2];
        for i in 0..2048 {
            let v = if i % 2 == 0 { 0.8_f32 } else { -0.8_f32 };
            nyquist[i * 2] = v;
            nyquist[i * 2 + 1] = v;
        }
        let mut c = Clip::new(
            mid,
            StreamIndex(0),
            Time::ZERO,
            Time::ZERO,
            Time::from_secs_f64(0.02),
        );
        c.speed = Rational::new(2, 1);
        let mut a1 = Track::new("A1", TrackKind::Audio);
        a1.clips.push(c);
        let tl = Timeline {
            video_tracks: vec![],
            audio_tracks: vec![a1],
            markers: vec![],
            captions: vec![],
        };
        let mut out2 = vec![0.0_f32; 256 * 2];
        render_timeline_audio_block(
            &tl,
            48_000,
            0,
            256,
            |id| (id == mid).then_some(nyquist.as_slice()),
            &mut out2,
        );
        let max_abs = out2.iter().map(|v| v.abs()).fold(0.0_f32, f32::max);
        assert!(
            max_abs < 0.05,
            "2x box-filter decimation should cancel Nyquist oscillation, got max_abs={max_abs}"
        );

        // 3. WaveformPeaks handles NaN samples and NaN query bounds without poisoning.
        let wf_pcm = [f32::NAN, 0.5, -0.4, f32::INFINITY, 0.6, 0.6, -0.2, -0.2];
        let wf = WaveformPeaks::compute(&wf_pcm, 2);
        assert!(
            wf.peaks
                .iter()
                .all(|&(mn, mx)| mn.is_finite() && mx.is_finite())
        );
        let nan_q = wf.query_range(f64::NAN, 1.0, 48_000, 4);
        assert_eq!(nan_q, vec![(0.0, 0.0); 4]);

        // 4. AudioMeterState packed CAS reset_clip cleanly clears clip + hold under concurrency.
        let meter = std::sync::Arc::new(AudioMeterState::new());
        meter.record_block_dt(1.0, 1.0, 0.8, 0.8, 0.01);
        assert!(meter.snapshot().clipped_l && meter.snapshot().clipped_r);
        meter.reset_clip();
        let snap = meter.snapshot();
        assert!(!snap.clipped_l && !snap.clipped_r);
        assert_eq!(snap.hold_l, 0.0);
        assert_eq!(snap.hold_r, 0.0);
    }

    #[test]
    fn keyframed_volume_db_modulates_mixed_audio_blocks() {
        use kadr_core::{Clip, Easing, MediaId, StreamIndex, Time, Timeline, Track, TrackKind};

        let mid = MediaId::new();
        let pcm = vec![0.5_f32; 48_000 * 2 * 2];
        let mut c = Clip::new(
            mid,
            StreamIndex(0),
            Time::ZERO,
            Time::ZERO,
            Time::from_secs_f64(2.0),
        );
        // Ramp from -12 dB at t=0s to 0 dB at t=1s
        c.keyframes.volume_db.set(Time::ZERO, -12.0, Easing::Linear);
        c.keyframes
            .volume_db
            .set(Time::from_secs_f64(1.0), 0.0, Easing::Linear);

        let mut a1 = Track::new("A1", TrackKind::Audio);
        a1.clips.push(c);
        let tl = Timeline {
            video_tracks: vec![],
            audio_tracks: vec![a1],
            markers: vec![],
            captions: vec![],
        };

        let mut out_start = vec![0.0_f32; 256 * 2];
        let mut out_end = vec![0.0_f32; 256 * 2];
        render_timeline_audio_block(
            &tl,
            48_000,
            0,
            256,
            |id| (id == mid).then_some(pcm.as_slice()),
            &mut out_start,
        );
        render_timeline_audio_block(
            &tl,
            48_000,
            48_000,
            256,
            |id| (id == mid).then_some(pcm.as_slice()),
            &mut out_end,
        );
        // At t=0s (-12 dB ~= 0.251x): 0.5 * 0.251 ~= 0.126; at t>=1s (0 dB = 1.0x): 0.5
        assert!(
            out_start[0] < 0.16 && out_start[0] > 0.10,
            "out_start={}",
            out_start[0]
        );
        assert!((out_end[0] - 0.5).abs() < 1e-4, "out_end={}", out_end[0]);
        // Intra-block gain ramps smoothly sample-by-sample (no zipper step)
        assert!(
            out_start[255 * 2] > out_start[0],
            "expected smooth intra-block ramp: start={} end={}",
            out_start[0],
            out_start[255 * 2]
        );
        for i in 0..255 {
            let diff = out_start[(i + 1) * 2] - out_start[i * 2];
            assert!((0.0..1e-4).contains(&diff), "step[{i}]={diff}");
        }

        // Verify streaming path produces identical ramped block
        let mut scratch = Vec::new();
        let mut out_stream = vec![0.0_f32; 256 * 2];
        render_timeline_audio_block_streaming(
            &tl,
            48_000,
            0,
            256,
            &mut scratch,
            |_cid, id, s0, n, dst| {
                if id != mid {
                    return false;
                }
                let start = (s0 as usize) * 2;
                let end = (start + n * 2).min(pcm.len());
                if start < end {
                    dst[..end - start].copy_from_slice(&pcm[start..end]);
                }
                true
            },
            &mut out_stream,
        );
        for (i, (&s, &d)) in out_stream.iter().zip(&out_start).enumerate() {
            assert!(
                (s - d).abs() < 1e-5,
                "sample {i}: streaming={s} vs direct={d}"
            );
        }

        // Fade-in from -96 dB (0.0 linear) must not be skipped when gain_end > 0.0
        let mut c_fade = Clip::new(
            mid,
            StreamIndex(0),
            Time::ZERO,
            Time::ZERO,
            Time::from_secs_f64(1.0),
        );
        c_fade
            .keyframes
            .volume_db
            .set(Time::ZERO, -96.0, Easing::Linear);
        c_fade
            .keyframes
            .volume_db
            .set(Time::from_secs_f64(0.5), 0.0, Easing::Linear);
        let mut a_fade = Track::new("A1", TrackKind::Audio);
        a_fade.clips.push(c_fade);
        let tl_fade = Timeline {
            video_tracks: vec![],
            audio_tracks: vec![a_fade],
            markers: vec![],
            captions: vec![],
        };
        let mut out_fade = vec![0.0_f32; 256 * 2];
        render_timeline_audio_block(
            &tl_fade,
            48_000,
            0,
            256,
            |id| (id == mid).then_some(pcm.as_slice()),
            &mut out_fade,
        );
        assert_eq!(out_fade[0], 0.0);
        assert!(
            out_fade[255 * 2] > 0.0,
            "fade-in tail={}",
            out_fade[255 * 2]
        );
    }
}

pub mod dsp;
pub mod loudness;
pub mod meter;
pub mod mixer;
pub mod silence;
pub mod sink;
pub mod waveform;

pub use dsp::{ClipDspState, LookaheadLimiter};
pub use loudness::{LoudnessStats, measure_loudness};
pub use meter::{AudioMeterState, CLIP_THRESHOLD, METER_MIN_DB, MeterSnapshot, linear_to_dbfs};
pub use mixer::{
    MixInput, PcmSample, db_to_linear, mix_stereo_block, pan_gains, render_timeline_audio_block,
    render_timeline_audio_block_streaming, render_timeline_audio_block_streaming_with_dsp,
};
pub use silence::{SilenceConfig, detect_silences};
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
            caption_style: Default::default(),
            caption_appearance: Default::default(),
            captions_hidden: false,
            captions_locked: false,
            titles: Vec::new(),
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
        for i in 0..2048_usize {
            let v = if i.is_multiple_of(2) {
                0.8_f32
            } else {
                -0.8_f32
            };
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
            caption_style: Default::default(),
            caption_appearance: Default::default(),
            captions_hidden: false,
            captions_locked: false,
            titles: Vec::new(),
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
            caption_style: Default::default(),
            caption_appearance: Default::default(),
            captions_hidden: false,
            captions_locked: false,
            titles: Vec::new(),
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
            caption_style: Default::default(),
            caption_appearance: Default::default(),
            captions_hidden: false,
            captions_locked: false,
            titles: Vec::new(),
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

    #[test]
    fn dsp_three_band_eq_boosts_and_cuts() {
        use kadr_core::ClipAudioDsp;
        use std::f32::consts::TAU;

        let sr = 48_000_u32;
        let frames = 4800_usize;
        let mut sine_1k = vec![0.0_f32; frames * 2];
        for i in 0..frames {
            let s = (TAU * 1000.0 * i as f32 / sr as f32).sin() * 0.25;
            sine_1k[i * 2] = s;
            sine_1k[i * 2 + 1] = s;
        }
        let rms = |buf: &[f32]| -> f32 {
            // Skip initial filter transient (first 200 frames)
            let tail = &buf[400..];
            let sum: f32 = tail.iter().map(|&x| x * x).sum();
            (sum / tail.len() as f32).sqrt()
        };
        let base_rms = rms(&sine_1k);

        let mut boosted = sine_1k.clone();
        let dsp_boost = ClipAudioDsp {
            mid_db: 6.0,
            ..ClipAudioDsp::default()
        };
        dsp::process_block_dsp(&mut boosted, sr, &dsp_boost);
        let boosted_rms = rms(&boosted);
        assert!(
            boosted_rms > base_rms * 1.7,
            "expected ~+6 dB mid boost: base={base_rms}, boosted={boosted_rms}"
        );

        let mut cut = sine_1k;
        let dsp_cut = ClipAudioDsp {
            mid_db: -6.0,
            ..ClipAudioDsp::default()
        };
        dsp::process_block_dsp(&mut cut, sr, &dsp_cut);
        let cut_rms = rms(&cut);
        assert!(
            cut_rms < base_rms * 0.6,
            "expected ~-6 dB mid cut: base={base_rms}, cut={cut_rms}"
        );
    }

    #[test]
    fn dsp_noise_gate_and_compressor_attenuate_smoothly() {
        use kadr_core::ClipAudioDsp;

        let sr = 48_000_u32;
        let frames = 9600_usize; // 200 ms

        // Noise gate: -46 dBFS quiet signal with -30 dB gate threshold -> heavily attenuated
        let quiet_amp = 0.005_f32;
        let mut quiet = vec![quiet_amp; frames * 2];
        let gate_dsp = ClipAudioDsp {
            gate_threshold_db: -30.0,
            ..ClipAudioDsp::default()
        };
        dsp::process_block_dsp(&mut quiet, sr, &gate_dsp);
        let tail_quiet = quiet[(frames - 1) * 2].abs();
        assert!(
            tail_quiet < quiet_amp * 0.1,
            "expected gate attenuation: tail={tail_quiet}, orig={quiet_amp}"
        );

        // Compressor: -2 dBFS loud signal with -12 dB threshold and 4:1 ratio -> gain reduced
        let loud_amp = 0.8_f32;
        let mut loud = vec![loud_amp; frames * 2];
        let comp_dsp = ClipAudioDsp {
            comp_threshold_db: -12.0,
            comp_ratio: 4.0,
            ..ClipAudioDsp::default()
        };
        dsp::process_block_dsp(&mut loud, sr, &comp_dsp);
        let tail_loud = loud[(frames - 1) * 2].abs();
        assert!(
            tail_loud < loud_amp * 0.65 && tail_loud > loud_amp * 0.2,
            "expected 4:1 compression: tail={tail_loud}, orig={loud_amp}"
        );
        assert!(loud.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn dsp_cosine_fade_in_and_out_curve() {
        use kadr_core::Time;

        let dur = Time::from_secs_f64(2.0);
        let fi = Time::from_secs_f64(0.5);
        let fo = Time::from_secs_f64(0.5);

        assert_eq!(dsp::eval_fade_gain(Time::ZERO, dur, fi, fo), 0.0);
        assert!((dsp::eval_fade_gain(Time::from_secs_f64(0.25), dur, fi, fo) - 0.5).abs() < 1e-5);
        assert!((dsp::eval_fade_gain(Time::from_secs_f64(0.5), dur, fi, fo) - 1.0).abs() < 1e-5);
        assert!((dsp::eval_fade_gain(Time::from_secs_f64(1.0), dur, fi, fo) - 1.0).abs() < 1e-5);
        assert!((dsp::eval_fade_gain(Time::from_secs_f64(1.75), dur, fi, fo) - 0.5).abs() < 1e-5);
        assert_eq!(dsp::eval_fade_gain(dur, dur, fi, fo), 0.0);
    }

    #[test]
    fn loudness_lufs_and_silence_guard() {
        use std::f32::consts::TAU;

        let sr = 48_000_u32;
        // 1 second of 1 kHz stereo sine at 0.5 amplitude (~-6 dBFS peak, ~-9 dBFS RMS)
        let frames = sr as usize;
        let mut tone = vec![0.0_f32; frames * 2];
        for i in 0..frames {
            let s = (TAU * 1000.0 * i as f32 / sr as f32).sin() * 0.5;
            tone[i * 2] = s;
            tone[i * 2 + 1] = s;
        }
        let stats = measure_loudness(&tone, sr, -14.0);
        assert!(
            stats.integrated_lufs > -12.0 && stats.integrated_lufs < -4.0,
            "unexpected integrated_lufs={}",
            stats.integrated_lufs
        );
        assert!(
            (stats.true_peak_dbtp - (-6.02)).abs() < 0.25,
            "unexpected true_peak_dbtp={}",
            stats.true_peak_dbtp
        );
        let expected_gain = (-14.0 - stats.integrated_lufs).clamp(-24.0, 24.0);
        assert!((stats.suggested_gain_db - expected_gain).abs() < 1e-4);

        // Pure silence + NaN must produce finite stats and 0.0 suggested gain
        let mut silent = vec![0.0_f32; sr as usize * 2];
        silent[0] = f32::NAN;
        silent[1] = f32::INFINITY;
        let s_stats = measure_loudness(&silent, sr, -14.0);
        assert!(s_stats.integrated_lufs.is_finite());
        assert!(s_stats.true_peak_dbtp.is_finite());
        assert_eq!(s_stats.suggested_gain_db, 0.0);
    }

    #[test]
    fn detect_silences_merges_and_trims_padding() {
        let sr = 48_000_u32;
        // 3.0 seconds total: [0..1s] loud, [1..2s] silent, [2..3s] loud
        let total_frames = (sr * 3) as usize;
        let mut buf = vec![0.0_f32; total_frames * 2];
        for i in 0..(sr as usize) {
            buf[i * 2] = 0.5;
            buf[i * 2 + 1] = 0.5;
        }
        for i in (sr as usize * 2)..total_frames {
            buf[i * 2] = 0.5;
            buf[i * 2 + 1] = 0.5;
        }

        let cfg = SilenceConfig::default(); // -40 dB, 0.5 s min, 0.08 s padding
        let silences = detect_silences(&buf, sr, cfg);
        assert_eq!(silences.len(), 1, "silences={silences:?}");
        let (s, e) = silences[0];
        assert!(
            (s.as_secs_f64() - 1.08).abs() < 0.03,
            "start={}",
            s.as_secs_f64()
        );
        assert!(
            (e.as_secs_f64() - 1.92).abs() < 0.03,
            "end={}",
            e.as_secs_f64()
        );
    }

    #[test]
    fn v061_dsp_edge_cases_biquad_fades_and_dynamics() {
        use dsp::{BiquadCoeffs, StereoBiquad, eval_fade_gain, process_block_dsp};
        use kadr_core::{ClipAudioDsp, Time};

        // 1. Sample rate 0, tiny (< 23 Hz), and extreme 8000..=192000 + NaN/Inf db
        assert_eq!(
            BiquadCoeffs::low_shelf(120.0, 0, 6.0),
            BiquadCoeffs::IDENTITY
        );
        assert_eq!(
            BiquadCoeffs::peaking(1000.0, 0, 1.0, 6.0),
            BiquadCoeffs::IDENTITY
        );
        assert_eq!(
            BiquadCoeffs::high_shelf(8000.0, 0, 6.0),
            BiquadCoeffs::IDENTITY
        );
        assert_eq!(
            BiquadCoeffs::low_shelf(120.0, 48_000, f32::NAN),
            BiquadCoeffs::IDENTITY
        );
        assert_eq!(
            BiquadCoeffs::peaking(1000.0, 48_000, 1.0, f32::INFINITY),
            BiquadCoeffs::IDENTITY
        );
        assert_eq!(
            BiquadCoeffs::high_shelf(8000.0, 48_000, f32::NEG_INFINITY),
            BiquadCoeffs::IDENTITY
        );

        for sr in [1_u32, 16, 8_000, 44_100, 48_000, 96_000, 192_000] {
            for db in [-12.0_f32, 0.0, 12.0] {
                for coeffs in [
                    BiquadCoeffs::low_shelf(120.0, sr, db),
                    BiquadCoeffs::peaking(1000.0, sr, 1.0, db),
                    BiquadCoeffs::high_shelf(8000.0, sr, db),
                ] {
                    assert!(
                        coeffs.b0.is_finite() && coeffs.b1.is_finite() && coeffs.b2.is_finite()
                    );
                    assert!(coeffs.a1.is_finite() && coeffs.a2.is_finite());
                    let mut bq = StereoBiquad::new(coeffs);
                    let mut buf = [0.5_f32; 64];
                    bq.process_interleaved(&mut buf);
                    assert!(buf.iter().all(|s| s.is_finite()));
                }
            }
        }

        // 2. Overlapping fades (fade_in + fade_out > clip_duration): smooth, non-negative, <= 1.0
        let dur = Time::from_secs_f64(1.0);
        let fi = Time::from_secs_f64(0.8);
        let fo = Time::from_secs_f64(0.8);
        let mut prev = eval_fade_gain(Time::ZERO, dur, fi, fo);
        assert_eq!(prev, 0.0);
        for step in 1..=100 {
            let t = Time::from_secs_f64(step as f64 / 100.0);
            let g = eval_fade_gain(t, dur, fi, fo);
            assert!((0.0..=1.0).contains(&g), "fade out of bounds: {g}");
            assert!(
                (g - prev).abs() < 0.08,
                "fade jump at step {step}: {prev} -> {g}"
            );
            prev = g;
        }
        assert_eq!(eval_fade_gain(dur, dur, fi, fo), 0.0);

        // 3. Compressor-only with default gate (-80 dB) must not gate quiet -70 dBFS audio
        let mut quiet = vec![3.16e-4_f32; 4096]; // ~-70 dBFS
        let comp_only = ClipAudioDsp {
            comp_threshold_db: -12.0,
            comp_ratio: 4.0,
            ..ClipAudioDsp::default()
        };
        process_block_dsp(&mut quiet, 48_000, &comp_only);
        assert!(
            (quiet[quiet.len() - 2] - 3.16e-4).abs() < 1e-5,
            "default -80 dB gate should stay inactive when only compressor is set"
        );
    }

    #[test]
    fn v061_loudness_short_clip_and_edge_cases() {
        use std::f32::consts::TAU;

        // Edge cases: sample_rate == 0, empty slice, odd 1-sample slice
        assert_eq!(
            measure_loudness(&[0.5, 0.5], 0, -14.0),
            LoudnessStats::default()
        );
        assert_eq!(
            measure_loudness(&[], 48_000, -14.0),
            LoudnessStats::default()
        );
        assert_eq!(
            measure_loudness(&[0.5], 48_000, -14.0),
            LoudnessStats::default()
        );

        // Short clip (< 400 ms, e.g. 100 ms) with odd trailing sample + NaN injection
        let sr = 48_000_u32;
        let frames = (sr / 10) as usize; // 100 ms
        let mut short_buf = vec![0.0_f32; frames * 2 + 1];
        for i in 0..frames {
            let s = (TAU * 1000.0 * i as f32 / sr as f32).sin() * 0.5;
            short_buf[i * 2] = s;
            short_buf[i * 2 + 1] = s;
        }
        short_buf[0] = f32::NAN;
        short_buf[frames * 2] = f32::INFINITY; // trailing unpaired sample
        let stats = measure_loudness(&short_buf, sr, -14.0);
        assert!(stats.integrated_lufs.is_finite() && stats.integrated_lufs > -30.0);
        assert!(stats.true_peak_dbtp.is_finite() && stats.true_peak_dbtp > -10.0);
        assert!(stats.suggested_gain_db.is_finite());
    }

    #[test]
    fn v061_silence_edge_cases() {
        assert!(detect_silences(&[0.0; 100], 0, SilenceConfig::default()).is_empty());
        assert!(detect_silences(&[], 48_000, SilenceConfig::default()).is_empty());

        // padding * 2 >= min_duration_secs on a 0.6s silence -> trimmed away cleanly
        let sr = 48_000_u32;
        let silent_600ms = vec![0.0_f32; (sr as usize * 6 / 10) * 2];
        let cfg = SilenceConfig {
            threshold_db: f32::NAN,
            min_duration_secs: 0.5,
            padding_secs: 0.35,
        };
        let res = detect_silences(&silent_600ms, sr, cfg);
        assert!(
            res.is_empty(),
            "expected no degenerate intervals, got {res:?}"
        );

        // Valid intervals are strictly sorted, non-overlapping, and start < end
        let silent_2s = vec![0.0_f32; (sr as usize * 2) * 2];
        let res2 = detect_silences(
            &silent_2s,
            sr,
            SilenceConfig {
                threshold_db: f32::INFINITY,
                min_duration_secs: 0.5,
                padding_secs: 0.3,
            },
        );
        assert_eq!(res2.len(), 1);
        assert!(res2[0].0 < res2[0].1);
    }

    #[test]
    fn v061_mixer_fade_keyframe_and_dsp_scratch_parity() {
        use kadr_core::{
            Clip, ClipAudioDsp, Easing, MediaId, StreamIndex, Time, Timeline, Track, TrackKind,
        };

        let m1 = MediaId::new();
        let m2 = MediaId::new();
        let sr = 48_000_u32;
        let pcm1 = vec![0.3_f32; sr as usize * 2];
        let pcm2 = vec![0.2_f32; sr as usize * 2];

        let mut c1 = Clip::new(
            m1,
            StreamIndex(0),
            Time::ZERO,
            Time::ZERO,
            Time::from_secs_f64(1.0),
        );
        c1.keyframes.volume_db.set(Time::ZERO, -6.0, Easing::Linear);
        c1.keyframes
            .volume_db
            .set(Time::from_secs_f64(0.5), 0.0, Easing::Linear);
        c1.set_audio_dsp(ClipAudioDsp {
            mid_db: 3.0,
            fade_in: Time::from_secs_f64(0.2),
            ..ClipAudioDsp::default()
        });

        let mut c2 = Clip::new(
            m2,
            StreamIndex(0),
            Time::ZERO,
            Time::ZERO,
            Time::from_secs_f64(1.0),
        );
        c2.set_audio_dsp(ClipAudioDsp {
            low_db: -3.0,
            comp_threshold_db: -18.0,
            comp_ratio: 3.0,
            ..ClipAudioDsp::default()
        });

        let mut a1 = Track::new("A1", TrackKind::Audio);
        a1.clips.push(c1);
        let mut a2 = Track::new("A2", TrackKind::Audio);
        a2.clips.push(c2);
        let tl = Timeline {
            video_tracks: vec![],
            audio_tracks: vec![a1, a2],
            markers: vec![],
            captions: vec![],
            caption_style: Default::default(),
            caption_appearance: Default::default(),
            captions_hidden: false,
            captions_locked: false,
            titles: Vec::new(),
        };

        let frames = 512;
        let mut out_direct = vec![0.0_f32; frames * 2];
        render_timeline_audio_block(
            &tl,
            sr,
            0,
            frames,
            |id| {
                if id == m1 {
                    Some(pcm1.as_slice())
                } else if id == m2 {
                    Some(pcm2.as_slice())
                } else {
                    None
                }
            },
            &mut out_direct,
        );

        let mut scratch = Vec::new();
        let mut out_stream = vec![0.0_f32; frames * 2];
        render_timeline_audio_block_streaming(
            &tl,
            sr,
            0,
            frames,
            &mut scratch,
            |_cid, id, s0, n, dst| {
                let src = if id == m1 {
                    pcm1.as_slice()
                } else if id == m2 {
                    pcm2.as_slice()
                } else {
                    return false;
                };
                let start = (s0 as usize) * 2;
                let end = (start + n * 2).min(src.len());
                if start < end {
                    dst[..end - start].copy_from_slice(&src[start..end]);
                }
                true
            },
            &mut out_stream,
        );

        assert!(out_direct.iter().all(|s| s.is_finite()));
        assert!(out_direct.iter().any(|&s| s.abs() > 0.05));
        for (i, (&d, &s)) in out_direct.iter().zip(&out_stream).enumerate() {
            assert!(
                (d - s).abs() < 1e-5,
                "sample {i}: direct={d} vs streaming={s}"
            );
        }
    }

    #[test]
    fn v082_streaming_lufs_matches_known_sine_level() {
        use std::f64::consts::TAU;

        let sr = 48_000_u32;
        let frames = sr as usize * 2; // 2 seconds
        let amp = 0.5_f64; // -6.02 dBFS peak, ~-9.03 dBFS RMS per channel
        let mut tone = vec![0.0_f32; frames * 2];
        for i in 0..frames {
            let s = (TAU * 1000.0 * i as f64 / sr as f64).sin() * amp;
            tone[i * 2] = s as f32;
            tone[i * 2 + 1] = s as f32;
        }
        let stats = measure_loudness(&tone, sr, -14.0);
        // Dual-mono 1 kHz sine at -6.02 dBFS peak reads ~-6.02 LUFS (BS.1770 sums L+R power, +3 dB over mono RMS).
        assert!(
            (stats.integrated_lufs - (-6.02)).abs() < 0.35,
            "expected ~-6.02 LUFS, got {}",
            stats.integrated_lufs
        );
    }

    #[test]
    fn v082_polyphase_fir_true_peak_fs_over_4() {
        use std::f64::consts::PI;

        let sr = 48_000_u32;
        let frames = sr as usize; // 1 second
        let mut buf = vec![0.0_f32; frames * 2];
        // fs/4 sine shifted by pi/4: sample peak is cos(pi/4) = 0.7071 (-3.01 dBFS),
        // true inter-sample peak is 1.0 (0.0 dBTP).
        for i in 0..frames {
            let s = (2.0 * PI * (i as f64 + 0.5) / 4.0).sin() as f32;
            buf[i * 2] = s;
            buf[i * 2 + 1] = s;
        }
        let sample_peak = buf.iter().map(|v| v.abs()).fold(0.0_f32, f32::max);
        assert!(sample_peak < 0.72, "sample_peak={sample_peak}");

        let stats = measure_loudness(&buf, sr, -14.0);
        assert!(
            stats.true_peak_dbtp > -0.5 && stats.true_peak_dbtp < 0.5,
            "expected ~0.0 dBTP inter-sample peak, got {}",
            stats.true_peak_dbtp
        );
    }

    #[test]
    fn v082_silence_hysteresis_prevents_chatter() {
        let sr = 48_000_u32;
        let win = (sr as usize * 20) / 1000; // 20 ms
        let mut buf = Vec::new();
        // Start with 40 ms well below threshold (-40 dB => open_lin = 0.01)
        buf.resize(win * 2 * 2, 0.001_f32);
        // Alternate 40 windows between -39.0 dB (0.01122) and -38.0 dB (0.01259):
        // both are inside the hysteresis band [-40 dB, -37 dB].
        for w in 0..40 {
            let amp = if w % 2 == 0 { 0.01122_f32 } else { 0.01259_f32 };
            buf.resize(buf.len() + win * 2, amp);
        }
        let cfg = SilenceConfig {
            threshold_db: -40.0,
            min_duration_secs: 0.2,
            padding_secs: 0.0,
        };
        let silences = detect_silences(&buf, sr, cfg);
        assert_eq!(
            silences.len(),
            1,
            "expected 1 merged interval without chatter, got {silences:?}"
        );
    }

    #[test]
    fn v082_lookahead_limiter_respects_ceiling() {
        let sr = 48_000_u32;
        let ceiling_db = -3.0_f32;
        let ceiling_lin = 10.0_f32.powf(ceiling_db / 20.0);
        let mut limiter = LookaheadLimiter::new(sr, ceiling_db);

        let frames = 2048_usize;
        let mut buf = vec![0.0_f32; frames * 2];
        for i in 0..frames {
            let v = if i < 200 {
                0.0
            } else {
                2.0_f32 * ((i as f32) * 0.1).sin()
            };
            buf[i * 2] = v;
            buf[i * 2 + 1] = -v;
        }
        limiter.process_block(&mut buf);
        for &s in &buf {
            assert!(s.is_finite(), "non-finite output");
            assert!(
                s.abs() <= ceiling_lin + 1e-5,
                "sample exceeded ceiling: |{s}| > {ceiling_lin}"
            );
        }
    }
}

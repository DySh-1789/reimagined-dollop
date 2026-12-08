pub mod mixer;
pub mod sink;
pub mod waveform;

pub use mixer::{MixInput, db_to_linear, mix_stereo_block, pan_gains, render_timeline_audio_block};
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
}

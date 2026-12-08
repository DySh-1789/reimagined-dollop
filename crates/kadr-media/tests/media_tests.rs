use kadr_core::Time;
use kadr_media::*;
use std::path::PathBuf;

fn fixture(name: &str) -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let p = root.join("target").join("fixtures").join(name);
    assert!(
        p.exists(),
        "missing fixture {} — run `cargo xtask fixtures` first",
        p.display()
    );
    p
}

#[test]
fn probe_fixtures_cfr_vfr_rotated_image_audio() {
    let red = probe(&fixture("clip_red_30fps.mp4")).unwrap();
    assert!(!red.is_image);
    let rv = red.video.as_ref().unwrap();
    assert_eq!((rv.width, rv.height), (320, 180));
    assert_eq!(rv.fps.num, 30);
    assert_eq!(rv.rotation_deg, 0);
    assert!(red.audio.is_some());

    let rot = probe(&fixture("clip_rotated90.mp4")).unwrap();
    assert_eq!(rot.video.as_ref().unwrap().rotation_deg, 90);

    let png = probe(&fixture("photo.png")).unwrap();
    assert!(png.is_image);
    let pv = png.video.as_ref().unwrap();
    assert_eq!((pv.width, pv.height), (320, 180));
    assert!(png.audio.is_none());

    let wav = probe(&fixture("music_44k.wav")).unwrap();
    assert!(wav.video.is_none());
    let wa = wav.audio.as_ref().unwrap();
    assert_eq!(wa.sample_rate, 44_100);
    assert_eq!(wa.channels, 2);
}

#[test]
fn accurate_seek_cfr_and_vfr() {
    for name in ["clip_bars_60fps.mp4", "clip_vfr.mp4"] {
        let p = fixture(name);
        let mut dec = VideoDecoder::open(&p, 0).unwrap();
        for secs in [0.0, 0.35, 1.12, 1.6] {
            let t = Time::from_secs_f64(secs);
            let expected_pts = dec.pts_index().frame_at(t).unwrap().pts;
            let frame = dec.decode_at(t).unwrap();
            assert_eq!(
                frame.pts, expected_pts,
                "{name} at {secs}s: got {:?} != expected {:?}",
                frame.pts, expected_pts
            );
        }
    }
}

#[test]
fn backward_scrub_within_long_gop_decodes_zero_packets() {
    let p = fixture("clip_long_gop.mp4");
    let mut dec = VideoDecoder::open(&p, 0).unwrap();
    assert!(dec.pts_index().entries.len() >= 100);

    let f2 = dec.decode_at(Time::from_secs_f64(2.0)).unwrap();
    assert!((f2.pts.as_secs_f64() - 2.0).abs() < 0.05);
    let pkts_after_forward = dec.packets_decoded();
    assert!(pkts_after_forward > 30);

    for back_s in [1.8, 1.5, 1.0, 0.5, 0.0] {
        let t = Time::from_secs_f64(back_s);
        let expected_pts = dec.pts_index().frame_at(t).unwrap().pts;
        let frame = dec.decode_at(t).unwrap();
        assert_eq!(frame.pts, expected_pts);
        assert_eq!(
            dec.packets_decoded(),
            pkts_after_forward,
            "backward scrub to {back_s}s decoded extra packets!"
        );
    }
}

#[test]
fn audio_resampling_44k_to_48k() {
    let p = fixture("music_44k.wav");
    let pcm = decode_audio_full(&p, 0, 48_000).unwrap();
    let expected_stereo_samples = 6 * 48_000 * 2;
    let diff = (pcm.len() as isize - expected_stereo_samples as isize).abs();
    assert!(
        diff <= 4_096,
        "unexpected resampled length {} vs {}",
        pcm.len(),
        expected_stereo_samples
    );
    let rms = (pcm.iter().map(|&x| x * x).sum::<f32>() / pcm.len() as f32).sqrt();
    assert!(rms > 0.05 && rms < 1.0, "unexpected RMS {rms}");
}

#[test]
fn encoder_round_trip_writes_playable_mp4() {
    let out = std::env::temp_dir().join(format!("kadr_enc_test_{}.mp4", uuid::Uuid::new_v4()));
    let cfg = ExportCodecConfig {
        width: 160,
        height: 90,
        fps: kadr_core::Rational::fps(30, 1),
        sample_rate: 48_000,
        crf: 22,
        bitrate_kbps: None,
        preset: "ultrafast".into(),
        encoder_preference: vec!["libx264".into()],
    };
    let mut enc = Mp4Encoder::create(&out, &cfg).unwrap();
    let y = vec![120u8; 160 * 90];
    let u = vec![128u8; 80 * 45];
    let v = vec![128u8; 80 * 45];
    for i in 0..30 {
        enc.write_video_yuv420(&y, &u, &v, i).unwrap();
        let audio = vec![0.1_f32; 1600 * 2]; // 48000 / 30 = 1600 frames per video frame
        enc.write_audio_interleaved(&audio).unwrap();
    }
    enc.finish().unwrap();

    let probed = probe(&out).unwrap();
    assert!(probed.video.is_some());
    assert!(probed.audio.is_some());
    assert!((probed.duration.as_secs_f64() - 1.0).abs() < 0.15);
    let _ = std::fs::remove_file(&out);
}

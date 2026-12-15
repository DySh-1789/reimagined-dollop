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
        ..ExportCodecConfig::default()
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

#[test]
fn frame_cache_generation_lru_and_retain_media() {
    use kadr_core::{ColorInfo, MediaId, PixelFormat, Plane, VideoFrame};
    use std::collections::HashSet;
    use std::sync::Arc;

    let make_1mb = |pts_s: f64| -> Arc<VideoFrame> {
        Arc::new(VideoFrame {
            frame_id: kadr_core::next_frame_id(),
            width: 512,
            height: 512,
            pts: Time::from_secs_f64(pts_s),
            format: PixelFormat::Rgba8,
            color: ColorInfo::default(),
            planes: vec![Plane {
                data: vec![7u8; 512 * 512 * 4], // 1 MiB
                stride: 512 * 4,
            }],
        })
    };

    // Budget = 2 MiB (fits 2 frames of 1 MiB each)
    let mut cache = FrameCache::new(2 * 1024 * 1024);
    let m1 = MediaId::new();
    let m2 = MediaId::new();

    cache.insert(m1, make_1mb(0.0));
    cache.insert(m1, make_1mb(1.0));
    // Re-insert pts=0.0 and touch it with get_at so pts=1.0 is the oldest entry.
    cache.insert(m1, make_1mb(0.0));
    assert!(cache.get_at(m1, Time::from_secs_f64(0.0)).is_some());

    // Inserting pts=2.0 must evict pts=1.0 (LRU), NOT pts=0.0!
    cache.insert(m1, make_1mb(2.0));
    assert!(
        cache
            .get_matching(m1, Time::from_secs_f64(0.0), Time::from_ticks(1))
            .is_some(),
        "stale LRU generation falsely evicted fresh pts=0.0 frame"
    );
    assert!(
        cache
            .get_matching(m1, Time::from_secs_f64(1.0), Time::from_ticks(1))
            .is_none(),
        "expected LRU pts=1.0 frame to be evicted"
    );
    assert!(
        cache
            .get_matching(m1, Time::from_secs_f64(2.0), Time::from_ticks(1))
            .is_some()
    );

    cache.insert(m2, make_1mb(0.0));
    let mut active = HashSet::new();
    active.insert(m2);
    cache.retain_media(&active);
    assert!(cache.get_at(m1, Time::from_secs_f64(2.0)).is_none());
    assert!(cache.get_at(m2, Time::from_secs_f64(0.0)).is_some());
    assert_eq!(cache.total_bytes(), 1024 * 1024);
}

#[test]
fn pts_index_cache_key_is_deterministic() {
    let p = fixture("clip_red_30fps.mp4");
    let k1 = kadr_media::pts_index::media_cache_key(&p).unwrap();
    let k2 = kadr_media::pts_index::media_cache_key(&p).unwrap();
    assert_eq!(k1.len(), 16);
    assert_eq!(k1, k2);
}

#[test]
fn streaming_waveform_i16_audio_and_direct_thumbnails() {
    let wav = probe(&fixture("music_44k.wav")).unwrap();
    let pcm_f32 = decode_audio_full(&wav.path, 0, 48_000).unwrap();
    let pcm_i16 = kadr_media::decode_audio_full_i16(&wav.path, 0, 48_000).unwrap();
    assert_eq!(pcm_f32.len(), pcm_i16.len());

    let expected_peaks = kadr_audio::WaveformPeaks::compute(
        &pcm_f32,
        kadr_media::waveform_extract::DEFAULT_SAMPLES_PER_PEAK,
    );
    let streamed_peaks = kadr_media::load_or_generate_waveform(&wav, 48_000).unwrap();
    assert!(
        (streamed_peaks.peaks.len() as isize - expected_peaks.peaks.len() as isize).abs() <= 2,
        "peak count mismatch: {} vs {}",
        streamed_peaks.peaks.len(),
        expected_peaks.peaks.len()
    );
    // Native-rate mono waveform matches 48kHz-resampled stereo envelope closely (minor FIR diff allowed)
    let cmp_len = streamed_peaks.peaks.len().min(expected_peaks.peaks.len());
    for (a, b) in streamed_peaks.peaks[..cmp_len]
        .iter()
        .zip(&expected_peaks.peaks[..cmp_len])
    {
        assert!(
            (a.0 - b.0).abs() < 0.08 && (a.1 - b.1).abs() < 0.08,
            "waveform peak diverged: {a:?} vs {b:?}"
        );
    }

    let vid = probe(&fixture("clip_red_30fps.mp4")).unwrap();
    let vthumb = kadr_media::load_or_generate_thumbnail(&vid).unwrap();
    assert_eq!(vthumb.width, kadr_media::THUMB_WIDTH);
    assert_eq!(vthumb.height, kadr_media::THUMB_HEIGHT);
    assert_eq!(
        vthumb.rgba8.len(),
        (kadr_media::THUMB_WIDTH * kadr_media::THUMB_HEIGHT * 4) as usize
    );
}

#[test]
fn preview_scale_div_and_binary_pts_round_trip() {
    let p = fixture("clip_bars_60fps.mp4");
    let idx = PtsIndex::build(&p, 0).unwrap();
    let bin = idx.to_binary();
    let decoded = PtsIndex::from_binary(&bin, 0).expect("valid binary pts index");
    assert_eq!(decoded.entries, idx.entries);
    assert_eq!(decoded.is_vfr, idx.is_vfr);

    let mut dec_half = VideoDecoder::open_with_limits_and_scale(
        &p,
        0,
        std::sync::Arc::new(decoded),
        DEFAULT_MAX_GOP_FRAMES,
        DEFAULT_MAX_GOP_BYTES,
        2,
    )
    .unwrap();
    let f = dec_half.decode_at(Time::ZERO).unwrap();
    assert_eq!((f.width, f.height), (160, 90));
    assert_ne!(f.frame_id, 0);
}

#[test]
fn streaming_audio_decoder_and_capped_image_loading() {
    let wav = probe(&fixture("music_44k.wav")).unwrap();
    let full = decode_audio_full(&wav.path, 0, 48_000).unwrap();
    let mut dec = kadr_media::StreamingAudioDecoder::open(&wav.path, 0, 48_000).unwrap();

    // Sequential forward reads should match full decode accurately
    let total_frames = (full.len() / 2).min(48_000);
    let mut streamed = vec![0.0_f32; total_frames * 2];
    let block = 1600usize;
    let mut pos = 0usize;
    while pos < total_frames {
        let n = block.min(total_frames - pos);
        dec.read_frames(pos as u64, n, &mut streamed[pos * 2..(pos + n) * 2]);
        pos += n;
    }
    let mut max_diff = 0.0_f32;
    for (a, b) in streamed.iter().zip(&full[..total_frames * 2]) {
        max_diff = max_diff.max((a - b).abs());
    }
    assert!(
        max_diff < 1e-4,
        "sequential StreamingAudioDecoder diverged from decode_audio_full: max_diff={max_diff}"
    );

    // Seeking backward and decoding an i16 chunk should produce non-zero audio matching source energy
    let chunk0 = dec.decode_chunk_i16(0, 48_000);
    assert_eq!(chunk0.len(), 48_000 * 2);
    let peak = chunk0.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
    assert!(peak > 1000, "expected audible PCM in chunk 0, peak={peak}");

    // Downscaled capped image load: create a 1200x800 PNG in /tmp and cap to 320x180
    let tmp_img = std::env::temp_dir().join("kadr_test_capped_img.png");
    let img = image::RgbaImage::from_pixel(1200, 800, image::Rgba([20, 140, 220, 255]));
    img.save(&tmp_img).unwrap();
    let vf = kadr_media::load_image_frame_capped(&tmp_img, 320, 180).unwrap();
    assert!(
        vf.width <= 320 && vf.height <= 180,
        "got {}x{}",
        vf.width,
        vf.height
    );
    assert_eq!(vf.width, 270);
    assert_eq!(vf.height, 180);
    let _ = std::fs::remove_file(&tmp_img);
}

#[test]
fn bmp_import_and_thumbnail_and_bitrate_scaling() {
    let tmp_bmp = std::env::temp_dir().join("kadr_test_bmp_import.bmp");
    let img = image::RgbImage::from_pixel(160, 90, image::Rgb([40, 180, 90]));
    img.save(&tmp_bmp).unwrap();

    let asset = probe(&tmp_bmp).unwrap();
    assert!(asset.is_image);
    let v = asset.video.as_ref().unwrap();
    assert_eq!((v.width, v.height), (160, 90));

    let vf = load_image_frame(&tmp_bmp).unwrap();
    assert_eq!((vf.width, vf.height), (160, 90));
    let thumb = load_or_generate_thumbnail(&asset).unwrap();
    assert_eq!(thumb.width, THUMB_WIDTH);
    assert_eq!(thumb.height, THUMB_HEIGHT);
    let _ = std::fs::remove_file(&tmp_bmp);

    let b_1080_30 = recommended_bitrate_bps(1920, 1080, kadr_core::Rational::fps(30, 1));
    let b_1080_60 = recommended_bitrate_bps(1920, 1080, kadr_core::Rational::fps(60, 1));
    let b_4k_30 = recommended_bitrate_bps(3840, 2160, kadr_core::Rational::fps(30, 1));
    assert!((7_000_000..=11_000_000).contains(&b_1080_30));
    assert!(b_1080_60 > b_1080_30);
    assert!(b_4k_30 >= 30_000_000);
}

#[test]
fn encoder_rejects_odd_or_zero_dimensions() {
    let out = std::env::temp_dir().join("kadr_invalid_dims.mp4");
    let cfg = ExportCodecConfig {
        width: 191,
        height: 108,
        ..Default::default()
    };
    let err = Mp4Encoder::create(&out, &cfg)
        .err()
        .expect("odd width must fail");
    assert!(matches!(err, MediaError::InvalidDimensions(191, 108)));
    assert!(!out.exists());
}

#[test]
fn v020_hw_decode_opens_with_automatic_cpu_fallback() {
    let p = fixture("clip_red_30fps.mp4");
    let pts = std::sync::Arc::new(PtsIndex::build_or_load(&p, 0).unwrap());

    let mut cpu_dec = VideoDecoder::open_with_options(
        &p,
        0,
        std::sync::Arc::clone(&pts),
        DEFAULT_MAX_GOP_FRAMES,
        DEFAULT_MAX_GOP_BYTES,
        1,
        false,
    )
    .unwrap();
    assert_eq!(cpu_dec.active_backend(), HwDecodeBackend::Cpu);

    // Enabling HW decode must succeed (using platform HW backend if present, or CPU fallback).
    let mut hw_dec = VideoDecoder::open_with_options(
        &p,
        0,
        pts,
        DEFAULT_MAX_GOP_FRAMES,
        DEFAULT_MAX_GOP_BYTES,
        1,
        true,
    )
    .unwrap();
    let _probe = probe_preferred_hw_backend();
    let f_cpu = cpu_dec.decode_at(Time::from_secs_f64(0.5)).unwrap();
    let f_hw = hw_dec.decode_at(Time::from_secs_f64(0.5)).unwrap();
    assert_eq!(f_cpu.width, f_hw.width);
    assert_eq!(f_cpu.height, f_hw.height);
    assert_eq!(f_cpu.pts, f_hw.pts);
}

#[test]
fn v020_proxy_generation_cache_lookup_and_delete() {
    // Dimension scaling checks
    assert_eq!(
        compute_proxy_dims(3840, 2160, ProxyResolution::P720),
        (1280, 720)
    );
    assert_eq!(
        compute_proxy_dims(3840, 2160, ProxyResolution::P1080),
        (1920, 1080)
    );
    assert_eq!(
        compute_proxy_dims(320, 180, ProxyResolution::P720),
        (320, 180)
    );
    assert_eq!(
        compute_proxy_dims(1080, 1920, ProxyResolution::P720),
        (720, 1280)
    );

    let p = fixture("clip_bars_60fps.mp4");
    let asset = probe(&p).unwrap();
    delete_proxies_for(&asset.path);
    assert!(find_existing_proxy(&asset.path).is_none());

    let cancel = std::sync::atomic::AtomicBool::new(false);
    let mut last_prog = 0.0_f32;
    let proxy_path = generate_proxy(&asset, ProxyResolution::P720, &cancel, |prog| {
        last_prog = prog;
    })
    .expect("generate proxy");
    assert!(proxy_path.exists());
    assert!((last_prog - 1.0).abs() < 1e-4);

    let found = find_existing_proxy(&asset.path).expect("find cached proxy");
    assert_eq!(found.0, ProxyResolution::P720);
    assert_eq!(found.1, proxy_path);

    // Proxy must be decodable as a valid MP4 video stream
    let proxy_asset = probe(&proxy_path).unwrap();
    assert!(proxy_asset.video.is_some());
    let mut dec = VideoDecoder::open(&proxy_path, 0).unwrap();
    let frame = dec.decode_at(Time::from_secs_f64(0.25)).unwrap();
    assert_eq!(frame.width, 320);
    assert_eq!(frame.height, 180);
    drop(dec);

    delete_proxies_for(&asset.path);
    assert!(find_existing_proxy(&asset.path).is_none());
}

#[test]
fn v020_hover_scrub_strip_generates_and_caches() {
    let p = fixture("clip_blue_30fps.mp4");
    let asset = probe(&p).unwrap();
    let strip = load_or_generate_scrub_strip(&asset).expect("generate scrub strip");
    assert_eq!(strip.frame_count, SCRUB_STRIP_FRAMES);
    assert_eq!(strip.frame_width, THUMB_WIDTH);
    assert_eq!(strip.frame_height, THUMB_HEIGHT);
    assert_eq!(
        strip.rgba8.len(),
        (strip.total_width() * strip.frame_height * 4) as usize
    );
    // Second call hits the PNG cache cleanly
    let cached = load_or_generate_scrub_strip(&asset).expect("load cached scrub strip");
    assert_eq!(cached.frame_width, strip.frame_width);
    assert_eq!(cached.frame_height, strip.frame_height);
}

#[test]
fn audit_frame_cache_epoch_and_evict_media() {
    use kadr_core::{ColorInfo, MediaId, PixelFormat, Plane, VideoFrame};

    let mut cache = FrameCache::new(16 * 1024 * 1024);
    let m1 = MediaId::new();
    let m2 = MediaId::new();
    let mk = |pts_ms: i64| {
        std::sync::Arc::new(VideoFrame {
            width: 4,
            height: 4,
            format: PixelFormat::Rgba8,
            planes: vec![Plane {
                data: vec![0u8; 64],
                stride: 16,
            }],
            pts: Time::from_millis(pts_ms),
            color: ColorInfo::default(),
            frame_id: 1,
        })
    };

    let ep0 = cache.epoch();
    assert!(cache.insert_if_epoch(ep0, m1, mk(100)));
    assert!(cache.insert_if_epoch(ep0, m2, mk(100)));

    // Evicting only m1 keeps m2 intact
    cache.evict_media(m1);
    assert!(cache.get_at(m1, Time::from_millis(100)).is_none());
    assert!(cache.get_at(m2, Time::from_millis(100)).is_some());

    // Bumping epoch rejects stale inserts from retired decoder workers (P0-4)
    let ep1 = cache.clear_and_bump_epoch();
    assert!(ep1 > ep0);
    assert!(!cache.insert_if_epoch(ep0, m1, mk(200)));
    assert!(cache.get_at(m1, Time::from_millis(200)).is_none());
    assert!(cache.insert_if_epoch(ep1, m1, mk(200)));
    assert!(cache.get_at(m1, Time::from_millis(200)).is_some());
}

#[test]
fn v022_nonzero_start_time_pts_sync_original_proxy_and_audio() {
    // Verify CUDA backend is registered on Linux
    assert_eq!(HwDecodeBackend::Cuda.label(), "CUDA");
    #[cfg(target_os = "linux")]
    assert!(HwDecodeBackend::platform_candidates().contains(&HwDecodeBackend::Cuda));

    // Create a clip with a non-zero 10.0s initial PTS (simulating MPEG-TS / OBS / -copyts)
    let src = fixture("clip_bars_60fps.mp4");
    let offset_ts =
        std::env::temp_dir().join(format!("kadr_v022_offset_{}.ts", uuid::Uuid::new_v4()));
    let status = std::process::Command::new("ffmpeg")
        .args(["-y", "-v", "error", "-i"])
        .arg(&src)
        .args(["-c", "copy", "-output_ts_offset", "10.0", "-f", "mpegts"])
        .arg(&offset_ts)
        .status()
        .expect("run ffmpeg to build offset MPEG-TS");
    assert!(status.success(), "ffmpeg failed to create offset TS");

    let asset = probe(&offset_ts).expect("probe offset TS");
    let vinfo = asset.video.as_ref().expect("video stream");
    let ainfo = asset.audio.as_ref().expect("audio stream");

    // 1. Original PtsIndex normalizes entries to ~0 while storing pts_offset ~= 10s
    let orig_idx = PtsIndex::build(&offset_ts, vinfo.stream_index.0).expect("build orig PtsIndex");
    assert!(
        orig_idx.pts_offset.as_secs_f64() > 9.0,
        "expected pts_offset ~10s, got {:?}",
        orig_idx.pts_offset
    );
    assert!(
        orig_idx.entries[0].pts.as_secs_f64() < 0.2,
        "normalized orig first PTS should be near 0, got {:?}",
        orig_idx.entries[0].pts
    );

    // 2. Binary cache v2 round-trips pts_offset accurately
    let decoded_idx =
        PtsIndex::from_binary(&orig_idx.to_binary(), vinfo.stream_index.0).expect("v2 binary");
    assert_eq!(decoded_idx.pts_offset, orig_idx.pts_offset);
    assert_eq!(decoded_idx.entries, orig_idx.entries);

    // 3. Proxy generated from offset TS aligns to the exact same normalized PTS timeline
    delete_proxies_for(&asset.path);
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let proxy_path = generate_proxy_with_hw(&asset, ProxyResolution::P720, true, &cancel, |_| {})
        .expect("generate proxy from offset TS");
    let proxy_idx = PtsIndex::build(&proxy_path, 0).expect("build proxy PtsIndex");
    assert_eq!(orig_idx.entries.len(), proxy_idx.entries.len());

    let mut orig_dec = VideoDecoder::open_with_options(
        &offset_ts,
        vinfo.stream_index.0,
        std::sync::Arc::new(orig_idx),
        DEFAULT_MAX_GOP_FRAMES,
        DEFAULT_MAX_GOP_BYTES,
        1,
        false,
    )
    .expect("open orig decoder");
    let mut proxy_dec = VideoDecoder::open_with_options(
        &proxy_path,
        0,
        std::sync::Arc::new(proxy_idx),
        DEFAULT_MAX_GOP_FRAMES,
        DEFAULT_MAX_GOP_BYTES,
        1,
        false,
    )
    .expect("open proxy decoder");

    // Decoding at t = 0.5s must advance past frame 0 and match between original and proxy
    let f_orig = orig_dec
        .decode_at(Time::from_secs_f64(0.5))
        .expect("decode orig 0.5s");
    let f_proxy = proxy_dec
        .decode_at(Time::from_secs_f64(0.5))
        .expect("decode proxy 0.5s");
    assert!(
        (f_orig.pts.as_secs_f64() - 0.5).abs() < 0.05,
        "orig decoded PTS at 0.5s should be ~0.5s, got {:?}",
        f_orig.pts
    );
    assert!(
        (f_orig.pts.as_secs_f64() - f_proxy.pts.as_secs_f64()).abs() < 0.05,
        "orig ({:?}) and proxy ({:?}) PTS must stay aligned",
        f_orig.pts,
        f_proxy.pts
    );
    drop(orig_dec);
    drop(proxy_dec);

    // 4. StreamingAudioDecoder also normalizes by container start_time and returns audible PCM at 0.5s
    let mut adec = StreamingAudioDecoder::open(&offset_ts, ainfo.stream_index.0, 48_000)
        .expect("open streaming audio");
    let mut pcm = vec![0.0_f32; 4800 * 2];
    adec.read_frames(24_000, 4800, &mut pcm);
    let peak = pcm.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
    assert!(
        peak > 0.01,
        "expected audible normalized audio at 0.5s on offset TS, peak={peak}"
    );
    drop(adec);

    delete_proxies_for(&asset.path);
    let _ = std::fs::remove_file(&offset_ts);
}

#[test]
fn v023_offset_thumbnails_scrub_strip_pts_v1_reject_and_proxy_cancel() {
    let dir = std::env::temp_dir().join(format!("kadr_v023_media_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);

    // 1. Legacy PtsIndex binary v1 must be cleanly rejected by from_binary (requires v2 with pts_offset).
    let mut v1_blob = Vec::new();
    v1_blob.extend_from_slice(b"KPTS");
    v1_blob.extend_from_slice(&1u32.to_le_bytes()); // old version 1
    v1_blob.extend_from_slice(&0u32.to_le_bytes());
    v1_blob.extend_from_slice(&0u32.to_le_bytes());
    v1_blob.extend_from_slice(&0u32.to_le_bytes());
    assert!(
        PtsIndex::from_binary(&v1_blob, 0).is_none(),
        "legacy v1 PtsIndex binary must be rejected"
    );

    // 2. Color-changing 3s MPEG-TS with 10s start_time offset -> verify thumbnail & distinct scrub strip frames.
    let offset_ts = dir.join("offset_color.ts");
    let ts_ok = std::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=30:duration=3",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=3",
            "-c:v",
            "mpeg2video",
            "-g",
            "15",
            "-c:a",
            "mp2",
            "-output_ts_offset",
            "10.0",
            "-f",
            "mpegts",
        ])
        .arg(&offset_ts)
        .output()
        .is_ok_and(|o| o.status.success());

    if ts_ok {
        let asset = probe(&offset_ts).expect("probe offset color TS");
        let thumb = load_or_generate_thumbnail(&asset).expect("thumbnail on offset TS");
        assert!(thumb.width > 0 && thumb.height > 0);

        let strip = load_or_generate_scrub_strip(&asset).expect("scrub strip on offset TS");
        assert_eq!(strip.frame_count, SCRUB_STRIP_FRAMES);
        // Compare first vs last tile of scrub strip — they must NOT be identical first-frame copies.
        let fw = strip.frame_width as usize;
        let fh = strip.frame_height as usize;
        let total_w = strip.total_width() as usize;
        let mut diff_sum: u64 = 0;
        for y in 0..fh {
            let row = y * total_w * 4;
            let first_off = row;
            let last_off = row + (strip.frame_count as usize - 1) * fw * 4;
            for x in 0..(fw * 4) {
                diff_sum += (strip.rgba8[first_off + x] as i32 - strip.rgba8[last_off + x] as i32)
                    .unsigned_abs() as u64;
            }
        }
        assert!(
            diff_sum > 1000,
            "scrub strip tiles on 10s-offset TS should differ across duration (diff_sum={diff_sum})"
        );

        // 3. Cancellation of generate_proxy_with_hw(hw_encode = false) must return Cancelled & leave no proxy.
        delete_proxies_for(&asset.path);
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let res = generate_proxy_with_hw(&asset, ProxyResolution::P720, false, &cancel, |_| {
            cancel.store(true, std::sync::atomic::Ordering::Release);
        });
        assert!(
            matches!(res, Err(MediaError::Cancelled)),
            "expected MediaError::Cancelled, got {res:?}"
        );
        assert!(
            find_proxy_for_resolution(&asset.path, ProxyResolution::P720).is_none(),
            "cancelled proxy must not remain in cache"
        );
        delete_proxies_for(&asset.path);
    }

    // 4. MKV with non-zero packet timestamps (start_time often AV_NOPTS_VALUE) -> video + audio sync.
    let offset_mkv = dir.join("offset_nopts.mkv");
    let mkv_ok = std::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=30:duration=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=2",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-c:a",
            "aac",
            "-output_ts_offset",
            "10.0",
        ])
        .arg(&offset_mkv)
        .output()
        .is_ok_and(|o| o.status.success());

    if mkv_ok {
        let mkv_asset = probe(&offset_mkv).expect("probe offset mkv");
        let a_idx = mkv_asset.audio.as_ref().expect("audio").stream_index.0;
        let mut adec = StreamingAudioDecoder::open(&offset_mkv, a_idx, 48_000)
            .expect("open streaming audio on offset mkv");
        let mut pcm = vec![0.0_f32; 48_000 / 2 * 2];
        adec.read_frames(24_000, 24_000, &mut pcm);
        let peak = pcm.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
        assert!(
            peak > 0.01,
            "expected audible normalized audio at 0.5s on offset MKV, peak={peak}"
        );
        drop(adec);
    }

    // 5. MP4 with B-frames / edit list (potentially negative initial PTS) -> seek & decode cleanly.
    let elst_mp4 = dir.join("bframes_elst.mp4");
    let mp4_ok = std::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=30:duration=2",
            "-c:v",
            "libx264",
            "-bf",
            "2",
            "-preset",
            "ultrafast",
            "-movflags",
            "+faststart",
        ])
        .arg(&elst_mp4)
        .output()
        .is_ok_and(|o| o.status.success());

    if mp4_ok {
        let mp4_asset = probe(&elst_mp4).expect("probe elst mp4");
        let v_idx = mp4_asset.video.as_ref().expect("video").stream_index.0;
        let mut vdec = VideoDecoder::open(&elst_mp4, v_idx).expect("open elst mp4 decoder");
        let f0 = vdec.decode_at(Time::ZERO).expect("decode t=0 on elst mp4");
        assert!(f0.width == 320 && f0.height == 180);
        let f1 = vdec
            .decode_at(Time::from_secs_f64(1.0))
            .expect("decode t=1.0 on elst mp4");
        assert!((f1.pts.as_secs_f64() - 1.0).abs() <= 0.1);
        drop(vdec);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

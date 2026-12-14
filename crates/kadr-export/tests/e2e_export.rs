use kadr_core::*;
use kadr_export::{ExportPreset, ExportSettings, export_project_sync};
use kadr_media::{VideoDecoder, probe};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::AtomicBool;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("target")
        .join("fixtures")
        .join(name)
}

#[test]
fn e2e_export_3_clips_transition_and_audio_verified_by_ffprobe() {
    let red = probe(&fixture("clip_red_30fps.mp4")).unwrap();
    let blue = probe(&fixture("clip_blue_30fps.mp4")).unwrap();
    let bars = probe(&fixture("clip_bars_60fps.mp4")).unwrap();
    let music = probe(&fixture("music_44k.wav")).unwrap();

    let mut proj = Project::new("e2e");
    proj.settings.width = 320;
    proj.settings.height = 180;
    proj.settings.fps = Rational::fps(30, 1);

    let red_id = red.id;
    let blue_id = blue.id;
    let bars_id = bars.id;
    let music_id = music.id;

    let mut hist = History::new();
    for asset in [red, blue, bars, music] {
        hist.execute(&mut proj, Box::new(ImportMedia::new(asset)))
            .unwrap();
    }

    let v1 = proj.timeline.video_tracks[0].id;
    let a1 = proj.timeline.audio_tracks[0].id;
    let a2 = proj.timeline.audio_tracks[1].id;

    // 1) Red [0..1.5s] trimmed source 0.5..2.0s (has >=0.5s post handle)
    let link_r = LinkId::new();
    let mut vr = Clip::new(
        red_id,
        StreamIndex(0),
        Time::ZERO,
        Time::from_secs_f64(0.5),
        Time::from_secs_f64(1.5),
    );
    vr.link = Some(link_r);
    let mut ar = Clip::new(
        red_id,
        StreamIndex(1),
        Time::ZERO,
        Time::from_secs_f64(0.5),
        Time::from_secs_f64(1.5),
    );
    ar.link = Some(link_r);
    let vr_id = vr.id;

    // 2) Blue [1.5..3.0s] trimmed source 0.5..2.0s (has >=0.5s pre handle)
    let link_b = LinkId::new();
    let mut vb = Clip::new(
        blue_id,
        StreamIndex(0),
        Time::from_secs_f64(1.5),
        Time::from_secs_f64(0.5),
        Time::from_secs_f64(1.5),
    );
    vb.link = Some(link_b);
    let mut ab = Clip::new(
        blue_id,
        StreamIndex(1),
        Time::from_secs_f64(1.5),
        Time::from_secs_f64(0.5),
        Time::from_secs_f64(1.5),
    );
    ab.link = Some(link_b);
    let vb_id = vb.id;

    // 3) Bars 60fps [3.0..4.0s]
    let link_bars = LinkId::new();
    let mut vbars = Clip::new(
        bars_id,
        StreamIndex(0),
        Time::from_secs_f64(3.0),
        Time::ZERO,
        Time::from_secs_f64(1.0),
    );
    vbars.link = Some(link_bars);
    let mut abars = Clip::new(
        bars_id,
        StreamIndex(1),
        Time::from_secs_f64(3.0),
        Time::ZERO,
        Time::from_secs_f64(1.0),
    );
    abars.link = Some(link_bars);

    // 4) Music [0..4.0s] on A2
    let mut amusic = Clip::new(
        music_id,
        StreamIndex(0),
        Time::ZERO,
        Time::ZERO,
        Time::from_secs_f64(4.0),
    );
    amusic.audio.gain_db = -6.0;

    hist.execute(
        &mut proj,
        Box::new(AddClips::new(vec![
            (v1, vr),
            (a1, ar),
            (v1, vb),
            (a1, ab),
            (v1, vbars),
            (a1, abars),
            (a2, amusic),
        ])),
    )
    .unwrap();

    // 0.5s CrossDissolve centered at t=1.5s
    hist.execute(
        &mut proj,
        Box::new(AddTransition::new(
            v1,
            vr_id,
            vb_id,
            TransitionKind::CrossDissolve,
            Time::from_secs_f64(0.5),
        )),
    )
    .unwrap();

    let out_mp4 = std::env::temp_dir().join(format!("kadr_e2e_{}.mp4", uuid::Uuid::new_v4()));
    let mut settings = ExportSettings::from_project(&proj, out_mp4.clone());
    settings.preset = ExportPreset::Custom;
    settings.video_preset = "ultrafast".into();
    settings.crf = 18;

    let cancel = AtomicBool::new(false);
    export_project_sync(&proj, &settings, &cancel, None).unwrap();

    // Verify with ffprobe
    let probe_out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration:stream=codec_type,codec_name,width,height,r_frame_rate,sample_rate,channels",
            "-of",
            "default=noprint_wrappers=1",
        ])
        .arg(&out_mp4)
        .output()
        .expect("run ffprobe");
    assert!(probe_out.status.success());
    let text = String::from_utf8_lossy(&probe_out.stdout);
    assert!(text.contains("codec_name=h264"), "missing h264:\n{text}");
    assert!(text.contains("width=320"), "wrong width:\n{text}");
    assert!(text.contains("height=180"), "wrong height:\n{text}");
    assert!(text.contains("r_frame_rate=30/1"), "wrong fps:\n{text}");
    assert!(text.contains("codec_name=aac"), "missing aac:\n{text}");
    assert!(text.contains("sample_rate=48000"), "wrong sr:\n{text}");
    assert!(text.contains("channels=2"), "wrong channels:\n{text}");

    let dur_line = text
        .lines()
        .find(|l| l.starts_with("duration="))
        .expect("duration line");
    let dur_s: f64 = dur_line.strip_prefix("duration=").unwrap().parse().unwrap();
    assert!(
        (dur_s - 4.0).abs() <= (1.0 / 30.0) + 0.02,
        "exported duration {dur_s}s not within +-1 frame of 4.0s"
    );

    // Decode mid-dissolve frame (t=1.5s) and verify R & B are both blended (> 80)
    let mut dec = VideoDecoder::open(&out_mp4, 0).unwrap();
    let mid = dec.decode_at(Time::from_secs_f64(1.5)).unwrap();
    let (r_avg, g_avg, b_avg) = avg_yuv_to_rgb(&mid);
    assert!(
        r_avg > 120.0 && b_avg > 120.0 && g_avg < 30.0,
        "expected blended red+blue at transition midpoint, got R={r_avg:.1}, G={g_avg:.1}, B={b_avg:.1}"
    );

    let _ = std::fs::remove_file(&out_mp4);
}

fn avg_yuv_to_rgb(vf: &VideoFrame) -> (f64, f64, f64) {
    let w = vf.width as usize;
    let h = vf.height as usize;
    let cw = w.div_ceil(2);
    let mut sr = 0.0_f64;
    let mut sg = 0.0_f64;
    let mut sb = 0.0_f64;
    for y in 0..h {
        for x in 0..w {
            let yy = (vf.planes[0].data[y * w + x] as f64 - 16.0) * (255.0 / 219.0);
            let cb = (vf.planes[1].data[(y / 2) * cw + (x / 2)] as f64 - 128.0) * (255.0 / 224.0);
            let cr = (vf.planes[2].data[(y / 2) * cw + (x / 2)] as f64 - 128.0) * (255.0 / 224.0);
            sr += (yy + 1.5748 * cr).clamp(0.0, 255.0);
            sg += (yy - 0.1873 * cb - 0.4681 * cr).clamp(0.0, 255.0);
            sb += (yy + 1.8556 * cb).clamp(0.0, 255.0);
        }
    }
    let n = (w * h) as f64;
    (sr / n, sg / n, sb / n)
}

#[test]
fn e2e_export_same_file_transition_unused_media_and_cancel_cleanup() {
    let bars = probe(&fixture("clip_bars_60fps.mp4")).unwrap();
    let bars_id = bars.id;

    let mut proj = Project::new("same_file_e2e");
    proj.settings.width = 320;
    proj.settings.height = 180;
    proj.settings.fps = Rational::fps(30, 1);

    let mut hist = History::new();
    hist.execute(&mut proj, Box::new(ImportMedia::new(bars)))
        .unwrap();

    // Add an unused missing file into the media pool — export must ignore it completely.
    let unused_missing = MediaAsset {
        id: MediaId::new(),
        name: "missing_unused.mp4".into(),
        path: PathBuf::from("/tmp/definitely_missing_kadr_unused_asset.mp4"),
        duration: Time::from_secs_f64(5.0),
        video: Some(VideoStreamInfo {
            stream_index: StreamIndex(0),
            width: 320,
            height: 180,
            fps: Rational::fps(30, 1),
            rotation_deg: 0,
            is_vfr: false,
            color: ColorInfo::default(),
        }),
        audio: Some(AudioStreamInfo {
            stream_index: StreamIndex(1),
            sample_rate: 48_000,
            channels: 2,
        }),
        is_image: false,
    };
    hist.execute(&mut proj, Box::new(ImportMedia::new(unused_missing)))
        .unwrap();

    let v1 = proj.timeline.video_tracks[0].id;
    let c1 = Clip::new(
        bars_id,
        StreamIndex(0),
        Time::ZERO,
        Time::from_secs_f64(0.2),
        Time::from_secs_f64(0.7),
    );
    let c2 = Clip::new(
        bars_id,
        StreamIndex(0),
        Time::from_secs_f64(0.7),
        Time::from_secs_f64(1.1),
        Time::from_secs_f64(0.7),
    );
    let c1_id = c1.id;
    let c2_id = c2.id;
    hist.execute(&mut proj, Box::new(AddClips::new(vec![(v1, c1), (v1, c2)])))
        .unwrap();
    hist.execute(
        &mut proj,
        Box::new(AddTransition::new(
            v1,
            c1_id,
            c2_id,
            TransitionKind::CrossDissolve,
            Time::from_secs_f64(0.4),
        )),
    )
    .unwrap();

    let out_mp4 = std::env::temp_dir().join(format!("kadr_same_e2e_{}.mp4", uuid::Uuid::new_v4()));
    let mut settings = ExportSettings::from_project(&proj, out_mp4.clone());
    assert_eq!(settings.preset, ExportPreset::Custom);
    assert_eq!((settings.width, settings.height), (320, 180));
    settings.video_preset = "ultrafast".into();

    let cancel = AtomicBool::new(false);
    export_project_sync(&proj, &settings, &cancel, None).unwrap();
    let probed = probe(&out_mp4).unwrap();
    assert!((probed.duration.as_secs_f64() - 1.4).abs() < 0.15);
    let _ = std::fs::remove_file(&out_mp4);

    // Cancelled export must remove any partially created MP4 file.
    let cancel_mp4 =
        std::env::temp_dir().join(format!("kadr_cancel_e2e_{}.mp4", uuid::Uuid::new_v4()));
    let mut cancel_settings = ExportSettings::from_project(&proj, cancel_mp4.clone());
    cancel_settings.video_preset = "ultrafast".into();
    let pre_cancelled = AtomicBool::new(true);
    let err = export_project_sync(&proj, &cancel_settings, &pre_cancelled, None).unwrap_err();
    assert!(matches!(err, kadr_export::ExportError::Cancelled));
    assert!(
        !cancel_mp4.exists(),
        "partial MP4 should have been deleted upon cancellation"
    );
}

#[test]
fn audit_export_settings_validation_rejects_invalid_params() {
    let proj = Project::new("val");
    let out = std::env::temp_dir().join("kadr_invalid_settings.mp4");
    let cancel = AtomicBool::new(false);

    // Zero / negative fps must return Err(InvalidSettings) instead of panicking
    let mut bad_fps = ExportSettings::from_project(&proj, out.clone());
    bad_fps.fps = Rational::new(0, 1);
    assert!(matches!(
        export_project_sync(&proj, &bad_fps, &cancel, None),
        Err(kadr_export::ExportError::InvalidSettings(_))
    ));

    // Zero sample rate must return Err(InvalidSettings) instead of dividing by zero
    let mut bad_sr = ExportSettings::from_project(&proj, out.clone());
    bad_sr.sample_rate = 0;
    assert!(matches!(
        export_project_sync(&proj, &bad_sr, &cancel, None),
        Err(kadr_export::ExportError::InvalidSettings(_))
    ));

    // Odd dimensions must fail validation
    let mut bad_dims = ExportSettings::from_project(&proj, out);
    bad_dims.width = 321;
    assert!(matches!(
        export_project_sync(&proj, &bad_dims, &cancel, None),
        Err(kadr_export::ExportError::InvalidSettings(_))
    ));

    // Empty output path must fail validation
    let bad_path = ExportSettings::from_project(&proj, PathBuf::new());
    assert!(matches!(
        export_project_sync(&proj, &bad_path, &cancel, None),
        Err(kadr_export::ExportError::InvalidSettings(_))
    ));
}

#[test]
fn v022_export_mid_render_cancellation_cleans_temp_file() {
    let red = probe(&fixture("clip_red_30fps.mp4")).unwrap();
    let red_id = red.id;

    let mut proj = Project::new("mid_cancel");
    proj.settings.width = 320;
    proj.settings.height = 180;
    proj.settings.fps = Rational::fps(30, 1);

    let mut hist = History::new();
    hist.execute(&mut proj, Box::new(ImportMedia::new(red)))
        .unwrap();
    let v1 = proj.timeline.video_tracks[0].id;
    // Place 4 sequential clips (8 seconds = 240 frames) so mid-render cancellation triggers reliably.
    let mut clips = Vec::new();
    for i in 0..4 {
        clips.push((
            v1,
            Clip::new(
                red_id,
                StreamIndex(0),
                Time::from_secs_f64(i as f64 * 2.0),
                Time::ZERO,
                Time::from_secs_f64(2.0),
            ),
        ));
    }
    hist.execute(&mut proj, Box::new(AddClips::new(clips)))
        .unwrap();

    let dir = std::env::temp_dir().join(format!("kadr_mid_cancel_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let out_mp4 = dir.join("cancelled.mp4");
    let mut settings = ExportSettings::from_project(&proj, out_mp4.clone());
    settings.video_preset = "medium".into();

    let mut handle = kadr_export::spawn_export(proj, settings);
    // Wait until at least frame 1 has been encoded, then cancel mid-render.
    let mut saw_frame = false;
    while let Ok(p) = handle.progress_rx.recv() {
        if p.current_frame >= 1 && !p.done {
            saw_frame = true;
            handle.request_cancel();
            break;
        }
        if p.done {
            break;
        }
    }
    if !saw_frame {
        handle.request_cancel();
    }
    let res = handle.join_ref();
    if saw_frame {
        assert!(
            matches!(res, Err(kadr_export::ExportError::Cancelled)),
            "expected Cancelled after mid-render cancel, got {res:?}"
        );
        assert!(
            !out_mp4.exists(),
            "final MP4 must not exist after mid-render cancellation"
        );
    }
    // Verify TempFileGuard cleaned up every `.part.mp4` file in the target directory.
    let leftover_parts: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".part."))
        .collect();
    assert!(
        leftover_parts.is_empty(),
        "TempFileGuard left .part files behind: {leftover_parts:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn v022_export_rgba_readback_cpu_yuv_fallback_and_hw_decode() {
    let red = probe(&fixture("clip_red_30fps.mp4")).unwrap();
    let blue = probe(&fixture("clip_blue_30fps.mp4")).unwrap();
    let red_id = red.id;
    let blue_id = blue.id;

    let mut proj = Project::new("rgba_fallback");
    proj.settings.width = 320;
    proj.settings.height = 180;
    proj.settings.fps = Rational::fps(30, 1);

    let mut hist = History::new();
    hist.execute(&mut proj, Box::new(ImportMedia::new(red)))
        .unwrap();
    hist.execute(&mut proj, Box::new(ImportMedia::new(blue)))
        .unwrap();

    let v1 = proj.timeline.video_tracks[0].id;
    let c1 = Clip::new(
        red_id,
        StreamIndex(0),
        Time::ZERO,
        Time::from_secs_f64(0.5),
        Time::from_secs_f64(1.0),
    );
    let c1_id = c1.id;
    let c2 = Clip::new(
        blue_id,
        StreamIndex(0),
        Time::from_secs_f64(1.0),
        Time::from_secs_f64(0.5),
        Time::from_secs_f64(1.0),
    );
    let c2_id = c2.id;
    hist.execute(&mut proj, Box::new(AddClips::new(vec![(v1, c1), (v1, c2)])))
        .unwrap();
    hist.execute(
        &mut proj,
        Box::new(AddTransition::new(
            v1,
            c1_id,
            c2_id,
            TransitionKind::CrossDissolve,
            Time::from_secs_f64(0.5),
        )),
    )
    .unwrap();

    let out_mp4 =
        std::env::temp_dir().join(format!("kadr_rgba_fallback_{}.mp4", uuid::Uuid::new_v4()));
    let mut settings = ExportSettings::from_project(&proj, out_mp4.clone());
    settings.video_preset = "ultrafast".into();
    settings.crf = 18;
    settings.hw_decode = true;
    settings.compact_vram = true;
    settings.force_cpu_yuv_readback = true;

    let cancel = AtomicBool::new(false);
    export_project_sync(&proj, &settings, &cancel, None).unwrap();

    // Decode mid-dissolve frame (t=1.0s) and verify blended red+blue pixels from CPU YUV fallback
    let mut dec = VideoDecoder::open(&out_mp4, 0).unwrap();
    let mid = dec.decode_at(Time::from_secs_f64(1.0)).unwrap();
    let (r_avg, g_avg, b_avg) = avg_yuv_to_rgb(&mid);
    assert!(
        r_avg > 110.0 && b_avg > 110.0 && g_avg < 35.0,
        "RGBA fallback dissolve midpoint expected blended red+blue, got R={r_avg:.1}, G={g_avg:.1}, B={b_avg:.1}"
    );
    drop(dec);
    let _ = std::fs::remove_file(&out_mp4);
}

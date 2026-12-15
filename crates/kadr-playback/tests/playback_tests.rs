use kadr_audio::NullSink;
use kadr_core::*;
use kadr_media::probe;
use kadr_playback::{PlaybackEngine, PlaybackState, ResolvedLayer};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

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
fn playback_state_machine_repaint_and_transition_snapshot() {
    let red = probe(&fixture("clip_red_30fps.mp4")).unwrap();
    let blue = probe(&fixture("clip_blue_30fps.mp4")).unwrap();

    let mut proj = Project::new("pb");
    let v1 = proj.timeline.video_tracks[0].id;
    let red_id = red.id;
    let blue_id = blue.id;
    proj.media.insert(red);
    proj.media.insert(blue);

    let mut hist = History::new();
    let c1 = Clip::new(
        red_id,
        StreamIndex(0),
        Time::ZERO,
        Time::from_secs_f64(0.5),
        Time::from_secs_f64(1.5),
    );
    let c2 = Clip::new(
        blue_id,
        StreamIndex(0),
        Time::from_secs_f64(1.5),
        Time::from_secs_f64(0.5),
        Time::from_secs_f64(1.5),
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
            Time::from_secs_f64(0.5),
        )),
    )
    .unwrap();

    let repaints = Arc::new(AtomicUsize::new(0));
    let rep_cb = Arc::new({
        let r = Arc::clone(&repaints);
        move || {
            r.fetch_add(1, Ordering::Relaxed);
        }
    });

    let sink = Box::new(NullSink::new(48_000));
    let mut engine = PlaybackEngine::new(proj, sink, rep_cb);
    assert_eq!(engine.state(), PlaybackState::Paused);

    // Seek directly to transition midpoint t=1.5s
    engine.seek(Time::from_secs_f64(1.5));
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        engine.tick();
        let snap = engine.snapshot_layers();
        if let Some(ResolvedLayer::Transition { progress, .. }) = snap.layers.first() {
            assert!((*progress - 0.5).abs() < 0.05, "progress={progress}");
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for transition frames"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert!(repaints.load(Ordering::Relaxed) >= 1);

    // Play / shuttle / step / scrub
    engine.play();
    assert_eq!(engine.state(), PlaybackState::Playing { rate: 1.0 });
    thread::sleep(Duration::from_millis(30));
    engine.tick();
    assert!(engine.playhead() > Time::from_secs_f64(1.5));

    engine.shuttle(2.0);
    assert_eq!(engine.state(), PlaybackState::Playing { rate: 2.0 });
    engine.step_frames(1);
    assert_eq!(engine.state(), PlaybackState::Paused);

    engine.begin_scrub();
    assert_eq!(engine.state(), PlaybackState::Scrubbing);
    engine.scrub_to(Time::from_secs_f64(0.5));
    engine.end_scrub();
    assert_eq!(engine.state(), PlaybackState::Paused);
}

#[test]
fn same_file_transition_and_media_removal_purges_frame_cache() {
    let bars = probe(&fixture("clip_bars_60fps.mp4")).unwrap();
    let mut proj = Project::new("same_file");
    let v1 = proj.timeline.video_tracks[0].id;
    let bars_id = bars.id;
    proj.media.insert(bars);

    let mut hist = History::new();
    let c1 = Clip::new(
        bars_id,
        StreamIndex(0),
        Time::ZERO,
        Time::from_secs_f64(0.0),
        Time::from_secs_f64(0.8),
    );
    let c2 = Clip::new(
        bars_id,
        StreamIndex(0),
        Time::from_secs_f64(0.8),
        Time::from_secs_f64(1.0),
        Time::from_secs_f64(0.8),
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

    let sink = Box::new(NullSink::new(48_000));
    let mut engine = PlaybackEngine::new(proj.clone(), sink, Arc::new(|| {}));
    engine.seek(Time::from_secs_f64(0.8));

    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    let hash_a = loop {
        engine.tick();
        let snap = engine.snapshot_layers();
        if let Some(ResolvedLayer::Transition { left, right, .. }) = snap.layers.first()
            && left.frame.pts != right.frame.pts
        {
            break snap.content_hash;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for same-file transition frames"
        );
        thread::sleep(Duration::from_millis(10));
    };

    engine.seek(Time::from_secs_f64(0.85));
    let snap_b = engine.snapshot_layers();
    assert_ne!(
        hash_a, snap_b.content_hash,
        "transition progress change must change content_hash"
    );

    // Removing the asset from project must purge its decoded frames from FrameCache
    assert!(engine.frame_cache().lock().total_bytes() > 0);
    let empty_proj = Project::new("empty");
    engine.sync_project(&empty_proj);
    assert_eq!(engine.frame_cache().lock().total_bytes(), 0);
}

#[test]
fn unused_pool_assets_spawn_no_workers_and_export_release_recovers() {
    let red = probe(&fixture("clip_red_30fps.mp4")).unwrap();
    let blue = probe(&fixture("clip_blue_30fps.mp4")).unwrap();
    let red_id = red.id;

    let mut proj = Project::new("lazy");
    let v1 = proj.timeline.video_tracks[0].id;
    proj.media.insert(red);
    proj.media.insert(blue); // Unused in Media Pool: must NOT spawn a worker!

    let mut engine = PlaybackEngine::new(
        proj.clone(),
        Box::new(NullSink::new(48_000)),
        Arc::new(|| {}),
    );
    assert_eq!(
        engine.active_worker_count(),
        0,
        "media assets not placed on timeline must not spawn decoder workers"
    );

    // Place only `red` on the timeline -> exactly 1 worker spawned
    let c1 = Clip::new(
        red_id,
        StreamIndex(0),
        Time::ZERO,
        Time::ZERO,
        Time::from_secs_f64(1.0),
    );
    let mut hist = History::new();
    hist.execute(&mut proj, Box::new(AddClips::new(vec![(v1, c1)])))
        .unwrap();
    engine.sync_project(&proj);
    assert_eq!(engine.active_worker_count(), 1);

    // Release caches for export -> drops workers & frame cache cleanly
    engine.release_caches_for_export();
    assert_eq!(engine.active_worker_count(), 0);
    assert_eq!(engine.frame_cache().lock().total_bytes(), 0);

    // Seeking afterward automatically restores workers
    engine.seek(Time::from_secs_f64(0.2));
    assert_eq!(engine.active_worker_count(), 1);
}

#[test]
fn distant_timeline_clips_do_not_eagerly_spawn_workers_and_audio_chunks_load_lazily() {
    let red = probe(&fixture("clip_red_30fps.mp4")).unwrap();
    let blue = probe(&fixture("clip_blue_30fps.mp4")).unwrap();
    let wav = probe(&fixture("music_44k.wav")).unwrap();
    let red_id = red.id;
    let blue_id = blue.id;
    let wav_id = wav.id;

    let mut proj = Project::new("lazy_tier2");
    let v1 = proj.timeline.video_tracks[0].id;
    let a1 = proj.timeline.audio_tracks[0].id;
    proj.media.insert(red);
    proj.media.insert(blue);
    proj.media.insert(wav);

    let mut hist = History::new();
    // Place `red` at 0..1s and `blue` far away at 10..11s; place audio at 0..2s
    let c1 = Clip::new(
        red_id,
        StreamIndex(0),
        Time::ZERO,
        Time::ZERO,
        Time::from_secs_f64(1.0),
    );
    let c2 = Clip::new(
        blue_id,
        StreamIndex(0),
        Time::from_secs_f64(10.0),
        Time::ZERO,
        Time::from_secs_f64(1.0),
    );
    let ca = Clip::new(
        wav_id,
        StreamIndex(0),
        Time::ZERO,
        Time::ZERO,
        Time::from_secs_f64(2.0),
    );
    hist.execute(
        &mut proj,
        Box::new(AddClips::new(vec![(v1, c1), (v1, c2), (a1, ca)])),
    )
    .unwrap();

    let mut engine = PlaybackEngine::new(proj, Box::new(NullSink::new(48_000)), Arc::new(|| {}));
    // At t=0 only `red` is active, so `blue` does NOT spawn a worker eagerly!
    assert_eq!(
        engine.active_worker_count(),
        1,
        "distant clip at t=10s must not eagerly spawn a decoder worker at t=0"
    );

    // Background chunked audio decoder warms the initial 2s chunk around t=0
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while engine.audio_cache_bytes() == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for lazy audio chunk cache"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert!(engine.audio_cache_bytes() > 0);

    // Seeking to t=10.2s lazily spawns `blue` worker as well
    engine.seek(Time::from_secs_f64(10.2));
    assert_eq!(engine.active_worker_count(), 2);

    // Release clears audio chunk cache cleanly
    engine.release_caches_for_export();
    assert_eq!(engine.audio_cache_bytes(), 0);
}

#[test]
fn memory_budget_and_missing_media_resilience() {
    let mut proj = Project::new("budget_missing");
    let v1 = proj.timeline.video_tracks[0].id;
    let fake_id = MediaId::new();
    proj.media.insert(MediaAsset {
        id: fake_id,
        name: "deleted.mp4".into(),
        path: PathBuf::from("/nonexistent/path/deleted.mp4"),
        duration: Time::from_secs_f64(2.0),
        is_image: false,
        video: Some(VideoStreamInfo {
            stream_index: StreamIndex(0),
            width: 320,
            height: 180,
            fps: Rational::fps(30, 1),
            is_vfr: false,
            color: ColorInfo::default(),
            rotation_deg: 0,
        }),
        audio: None,
    });
    let mut hist = History::new();
    hist.execute(
        &mut proj,
        Box::new(AddClips::new(vec![(
            v1,
            Clip::new(
                fake_id,
                StreamIndex(0),
                Time::ZERO,
                Time::ZERO,
                Time::from_secs_f64(2.0),
            ),
        )])),
    )
    .unwrap();

    let mut engine = PlaybackEngine::new_with_budget(
        proj,
        Box::new(NullSink::new(48_000)),
        Arc::new(|| {}),
        MemoryBudgetPreset::Low.budget(),
    );
    assert_eq!(engine.active_worker_count(), 0);
    assert_eq!(
        engine.memory_budget().frame_cache_bytes,
        MemoryBudgetPreset::Low.budget().frame_cache_bytes
    );
    engine.seek(Time::from_secs_f64(0.5));
    engine.tick();
    assert_eq!(engine.active_worker_count(), 0);

    engine.set_memory_budget(MemoryBudgetPreset::High.budget());
    assert_eq!(
        engine.memory_budget().max_active_video_workers,
        MemoryBudgetPreset::High.budget().max_active_video_workers
    );
    assert_eq!(
        engine.frame_cache().lock().max_bytes(),
        MemoryBudgetPreset::High.budget().frame_cache_bytes
    );
}

#[test]
fn offline_v2_clip_does_not_occlude_valid_v1_decoding() {
    let mut proj = Project::new("offline_v2");
    let v1_asset = probe(&fixture("clip_red_30fps.mp4")).unwrap();
    let v1_id = v1_asset.id;
    let v1_dur = v1_asset.duration;
    proj.media.insert(v1_asset);

    let offline_id = MediaId::new();
    proj.media.insert(MediaAsset {
        id: offline_id,
        name: "offline_overlay.mp4".into(),
        path: PathBuf::from("/nonexistent/path/offline_overlay.mp4"),
        duration: Time::from_secs_f64(2.0),
        is_image: false,
        video: Some(VideoStreamInfo {
            stream_index: StreamIndex(0),
            width: proj.settings.width,
            height: proj.settings.height,
            fps: Rational::fps(30, 1),
            is_vfr: false,
            color: ColorInfo::default(),
            rotation_deg: 0,
        }),
        audio: None,
    });

    let v1 = proj.timeline.video_tracks[0].id;
    let v2 = proj.timeline.video_tracks[1].id;
    let mut hist = History::new();
    hist.execute(
        &mut proj,
        Box::new(AddClips::new(vec![
            (
                v1,
                Clip::new(v1_id, StreamIndex(0), Time::ZERO, Time::ZERO, v1_dur),
            ),
            (
                v2,
                Clip::new(
                    offline_id,
                    StreamIndex(0),
                    Time::ZERO,
                    Time::ZERO,
                    Time::from_secs_f64(2.0),
                ),
            ),
        ])),
    )
    .unwrap();

    let mut engine = PlaybackEngine::new(proj, Box::new(NullSink::new(48_000)), Arc::new(|| {}));
    engine.seek(Time::from_secs_f64(0.2));
    // Wait briefly for V1 background decoder to populate FrameCache.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut resolved_non_empty = false;
    while std::time::Instant::now() < deadline {
        let (_, snap) = engine.tick_and_snapshot();
        if !snap.layers.is_empty() {
            resolved_non_empty = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        resolved_non_empty,
        "valid V1 clip must still decode and render when an offline fullscreen clip sits on V2"
    );
}

#[test]
fn v020_proxy_switch_hw_toggle_and_audio_vu_meter() {
    let red = probe(&fixture("clip_red_30fps.mp4")).unwrap();
    let blue_path = fixture("clip_blue_30fps.mp4");
    let red_id = red.id;
    let red_dur = red.duration;
    let red_orig_path = red.path.clone();

    let mut proj = Project::new("v020_pb");
    let v1 = proj.timeline.video_tracks[0].id;
    let a1 = proj.timeline.audio_tracks[0].id;
    proj.media.insert(red);

    let mut hist = History::new();
    let vc = Clip::new(red_id, StreamIndex(0), Time::ZERO, Time::ZERO, red_dur);
    let ac = Clip::new(red_id, StreamIndex(1), Time::ZERO, Time::ZERO, red_dur);
    hist.execute(&mut proj, Box::new(AddClips::new(vec![(v1, vc), (a1, ac)])))
        .unwrap();

    let mut engine = PlaybackEngine::new(
        proj.clone(),
        Box::new(NullSink::new(48_000)),
        Arc::new(|| {}),
    );

    // 1. Toggle HW decode off & on cleanly and resolve a frame
    engine.set_hw_decode_enabled(false);
    assert_eq!(engine.active_hw_backend(), kadr_media::HwDecodeBackend::Cpu);
    engine.set_hw_decode_enabled(true);
    engine.seek(Time::from_secs_f64(0.25));

    let wait_for_frame = |eng: &mut PlaybackEngine| -> Arc<VideoFrame> {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            let (_, snap) = eng.tick_and_snapshot();
            if let Some(ResolvedLayer::Single(c)) = snap.layers.first() {
                return Arc::clone(&c.frame);
            }
            thread::sleep(Duration::from_millis(15));
        }
        panic!("timed out waiting for decoded video frame");
    };

    let orig_frame = wait_for_frame(&mut engine);
    assert_eq!(orig_frame.width, 320);

    // 2. Register proxy path and enable Use Proxies -> playback decodes proxy while Project keeps original path
    engine.set_proxy_path(red_id, Some(blue_path));
    engine.set_use_proxies(true);
    assert!(engine.use_proxies());
    let proxy_frame = wait_for_frame(&mut engine);
    assert_eq!(proxy_frame.width, 320);
    assert_eq!(
        proj.media.get(red_id).unwrap().path,
        red_orig_path,
        "Project asset path must stay original for export"
    );

    // 3. Play audio and confirm lock-free VU meter detects non-zero signal
    let meter = engine.audio_meter();
    engine.seek(Time::ZERO);
    engine.play();
    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    let mut saw_audio_level = false;
    while std::time::Instant::now() < deadline {
        engine.tick();
        let snap = meter.snapshot();
        if snap.peak_l > 0.01 || snap.peak_r > 0.01 {
            saw_audio_level = true;
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    engine.pause();
    assert!(
        saw_audio_level,
        "expected VU meter to register audio level during playback"
    );
}

#[test]
fn audit_clear_proxy_paths_and_offline_original_proxy_playback() {
    let blue_path = fixture("clip_blue_30fps.mp4");
    let mut proj = Project::new("offline_proxy");
    let v1 = proj.timeline.video_tracks[0].id;
    let offline_id = MediaId::new();
    proj.media.insert(MediaAsset {
        id: offline_id,
        name: "missing_orig.mp4".into(),
        path: PathBuf::from("/nonexistent/original/missing_orig.mp4"),
        duration: Time::from_secs_f64(2.0),
        is_image: false,
        video: Some(VideoStreamInfo {
            stream_index: StreamIndex(0),
            width: 320,
            height: 180,
            fps: Rational::fps(30, 1),
            is_vfr: false,
            color: ColorInfo::default(),
            rotation_deg: 0,
        }),
        audio: None,
    });
    let mut hist = History::new();
    hist.execute(
        &mut proj,
        Box::new(AddClips::new(vec![(
            v1,
            Clip::new(
                offline_id,
                StreamIndex(0),
                Time::ZERO,
                Time::ZERO,
                Time::from_secs_f64(2.0),
            ),
        )])),
    )
    .unwrap();

    let mut engine = PlaybackEngine::new(proj, Box::new(NullSink::new(48_000)), Arc::new(|| {}));
    // Original is offline and no proxy yet -> 0 workers
    assert_eq!(engine.active_worker_count(), 0);

    // P2: Register local proxy and enable Use Proxies -> plays proxy even while original is offline
    engine.set_proxy_path(offline_id, Some(blue_path));
    engine.set_use_proxies(true);
    engine.seek(Time::from_secs_f64(0.1));
    assert_eq!(engine.active_worker_count(), 1);

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut got_frame = false;
    while std::time::Instant::now() < deadline {
        let (_, snap) = engine.tick_and_snapshot();
        if !snap.layers.is_empty() {
            got_frame = true;
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    assert!(got_frame, "offline original with ready proxy should decode");

    // P1-12: clear_proxy_paths() while use_proxies == true must flush active proxy workers & cache
    engine.clear_proxy_paths();
    assert_eq!(engine.active_worker_count(), 0);
    assert_eq!(engine.frame_cache().lock().total_bytes(), 0);
}

#[test]
fn v023_release_caches_audio_epoch_sync_clip_props_proxy_and_shuttle() {
    let red = probe(&fixture("clip_red_30fps.mp4")).unwrap();
    let blue_path = fixture("clip_blue_30fps.mp4");
    let red_id = red.id;
    let red_dur = red.duration;

    let mut proj = Project::new("v023_pb");
    let v1 = proj.timeline.video_tracks[0].id;
    let v2 = proj.timeline.video_tracks[1].id;
    let a1 = proj.timeline.audio_tracks[0].id;
    proj.media.insert(red);

    // Offline V1 asset backed by a local proxy, occluded initially by opaque V2 clip.
    let offline_id = MediaId::new();
    proj.media.insert(MediaAsset {
        id: offline_id,
        name: "offline_v1.mp4".into(),
        path: PathBuf::from("/nonexistent/v023/offline_v1.mp4"),
        duration: Time::from_secs_f64(2.0),
        is_image: false,
        video: Some(VideoStreamInfo {
            stream_index: StreamIndex(0),
            width: 320,
            height: 180,
            fps: Rational::fps(30, 1),
            is_vfr: false,
            color: ColorInfo::default(),
            rotation_deg: 0,
        }),
        audio: None,
    });

    let mut hist = History::new();
    let v1_clip = Clip::new(
        offline_id,
        StreamIndex(0),
        Time::ZERO,
        Time::ZERO,
        Time::from_secs_f64(2.0),
    );
    let v2_clip = Clip::new(red_id, StreamIndex(0), Time::ZERO, Time::ZERO, red_dur);
    let a1_clip = Clip::new(red_id, StreamIndex(1), Time::ZERO, Time::ZERO, red_dur);
    hist.execute(
        &mut proj,
        Box::new(AddClips::new(vec![
            (v1, v1_clip),
            (v2, v2_clip),
            (a1, a1_clip),
        ])),
    )
    .unwrap();

    let mut engine = PlaybackEngine::new(
        proj.clone(),
        Box::new(NullSink::new(48_000)),
        Arc::new(|| {}),
    );
    engine.set_proxy_path(offline_id, Some(blue_path));
    engine.set_use_proxies(true);

    // 1. Reduce V2 opacity via sync_clip_props -> exposes offline V1 clip that has a ready proxy.
    proj.timeline.video_tracks[1].clips[0].opacity = 0.5;
    engine.sync_clip_props(&proj);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut saw_two_layers = false;
    while std::time::Instant::now() < deadline {
        let (_, snap) = engine.tick_and_snapshot();
        if snap.layers.len() == 2 {
            saw_two_layers = true;
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    assert!(
        saw_two_layers,
        "sync_clip_props must schedule decoding for an offline lower layer with an active proxy"
    );

    // 2. Play to populate audio cache, then release_caches_for_export -> audio cache must stay empty.
    engine.seek(Time::ZERO);
    engine.play();
    thread::sleep(Duration::from_millis(120));
    engine.release_caches_for_export();
    thread::sleep(Duration::from_millis(120));
    assert_eq!(
        engine.audio_cache_bytes(),
        0,
        "audio workers must not repopulate audio_chunks after release_caches_for_export"
    );

    // 3. Fast shuttle (2x) must NOT prefetch audio chunks.
    engine.shuttle(2.0);
    thread::sleep(Duration::from_millis(120));
    engine.pause();
    assert_eq!(
        engine.audio_cache_bytes(),
        0,
        "non-1x shuttle should skip audio chunk prefetching"
    );
}

#[test]
fn v061_effects_bypass_repaints_resets_and_exposes_lower_layer() {
    let red = probe(&fixture("clip_red_30fps.mp4")).unwrap();
    let blue = probe(&fixture("clip_blue_30fps.mp4")).unwrap();
    let red_id = red.id;
    let blue_id = blue.id;
    let red_dur = red.duration;
    let blue_dur = blue.duration;

    let mut proj = Project::new("v061_bypass");
    proj.settings.width = 320;
    proj.settings.height = 180;
    let v1 = proj.timeline.video_tracks[0].id;
    let v2 = proj.timeline.video_tracks[1].id;
    proj.media.insert(red);
    proj.media.insert(blue);

    let mut v2_clip = Clip::new(red_id, StreamIndex(0), Time::ZERO, Time::ZERO, red_dur);
    v2_clip.set_color_adjust(0.25, 1.3, 0.7);
    v2_clip.set_effects_params(ClipEffectsParams {
        crop_left: 0.25,
        vignette: 0.5,
        ..ClipEffectsParams::default()
    });
    let v1_clip = Clip::new(blue_id, StreamIndex(0), Time::ZERO, Time::ZERO, blue_dur);

    let mut hist = History::new();
    hist.execute(
        &mut proj,
        Box::new(AddClips::new(vec![(v1, v1_clip), (v2, v2_clip)])),
    )
    .unwrap();

    let repaints = Arc::new(AtomicUsize::new(0));
    let rep_cb = Arc::new({
        let r = Arc::clone(&repaints);
        move || {
            r.fetch_add(1, Ordering::Relaxed);
        }
    });

    let mut engine = PlaybackEngine::new(proj, Box::new(NullSink::new(48_000)), rep_cb);
    // Start with bypass enabled: V2 occludes V1 (crop is bypassed).
    engine.set_effects_bypass(true);
    engine.seek(Time::from_secs_f64(0.1));

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let (_, snap) = engine.tick_and_snapshot();
        if let Some(ResolvedLayer::Single(c)) = snap.layers.last() {
            assert_eq!(c.color_adjust, (0.0, 1.0, 1.0));
            assert_eq!(c.effects, ClipEffectsParams::default());
            assert_eq!(
                snap.layers.len(),
                1,
                "bypassed fullscreen V2 should occlude V1"
            );
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for V2 frame"
        );
        thread::sleep(Duration::from_millis(15));
    }

    // Toggle bypass OFF while paused -> must fire repaint immediately and reveal/decode V1
    let before = repaints.load(Ordering::Relaxed);
    engine.set_effects_bypass(false);
    assert!(
        repaints.load(Ordering::Relaxed) > before,
        "toggling effects_bypass while paused must trigger repaint"
    );

    let (changed, _) = engine.tick_and_snapshot();
    assert!(changed, "toggling effects_bypass must invalidate snapshot");

    let deadline2 = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let (_, snap) = engine.tick_and_snapshot();
        if snap.layers.len() == 2
            && let Some(ResolvedLayer::Single(top)) = snap.layers.last()
        {
            assert!((top.color_adjust.0 - 0.25).abs() < 1e-4);
            assert!((top.effects.crop_left - 0.25).abs() < 1e-4);
            assert!((top.effects.vignette - 0.5).abs() < 1e-4);
            break;
        }
        assert!(
            std::time::Instant::now() < deadline2,
            "disabling effects_bypass while paused must schedule & resolve lower V1 layer"
        );
        thread::sleep(Duration::from_millis(15));
    }
}

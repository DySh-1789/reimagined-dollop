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

use kadr_core::*;
use std::path::PathBuf;

fn sample_video_audio_asset(name: &str, secs: f64) -> MediaAsset {
    MediaAsset {
        id: MediaId::new(),
        name: name.into(),
        path: PathBuf::from(format!("/tmp/media/{name}.mp4")),
        duration: Time::from_secs_f64(secs),
        is_image: false,
        video: Some(VideoStreamInfo {
            stream_index: StreamIndex(0),
            width: 1920,
            height: 1080,
            fps: Rational::fps(30, 1),
            is_vfr: false,
            color: ColorInfo::default(),
            rotation_deg: 0,
        }),
        audio: Some(AudioStreamInfo {
            stream_index: StreamIndex(1),
            sample_rate: 48_000,
            channels: 2,
        }),
    }
}

fn setup_linked_pair(
    proj: &mut Project,
    hist: &mut History,
    asset: &MediaAsset,
    start_s: f64,
    source_in_s: f64,
    dur_s: f64,
) -> (ClipId, ClipId, LinkId) {
    let link = LinkId::new();
    let v1 = proj.timeline.video_tracks[0].id;
    let a1 = proj.timeline.audio_tracks[0].id;

    let mut vc = Clip::new(
        asset.id,
        StreamIndex(0),
        Time::from_secs_f64(start_s),
        Time::from_secs_f64(source_in_s),
        Time::from_secs_f64(dur_s),
    );
    vc.link = Some(link);

    let mut ac = Clip::new(
        asset.id,
        StreamIndex(1),
        Time::from_secs_f64(start_s),
        Time::from_secs_f64(source_in_s),
        Time::from_secs_f64(dur_s),
    );
    ac.link = Some(link);

    let vid = vc.id;
    let aid = ac.id;
    hist.execute(proj, Box::new(AddClips::new(vec![(v1, vc), (a1, ac)])))
        .unwrap();
    (vid, aid, link)
}

#[test]
fn every_command_apply_and_revert_restores_exact_project() {
    let mut proj = Project::new("test");
    let mut hist = History::new();
    let asset = sample_video_audio_asset("a", 10.0);
    let asset2 = sample_video_audio_asset("b", 10.0);

    let assert_cmd_reversible = |proj: &mut Project, hist: &mut History, cmd: Box<dyn Command>| {
        let before = proj.clone();
        hist.execute(proj, cmd).unwrap();
        let after = proj.clone();
        assert!(hist.undo(proj));
        assert_eq!(*proj, before, "undo did not restore project");
        assert!(hist.redo(proj).unwrap());
        assert_eq!(*proj, after, "redo did not restore state");
    };

    // ImportMedia
    assert_cmd_reversible(
        &mut proj,
        &mut hist,
        Box::new(ImportMedia::new(asset.clone())),
    );
    assert_cmd_reversible(
        &mut proj,
        &mut hist,
        Box::new(ImportMedia::new(asset2.clone())),
    );

    // AddTrack / RemoveTrack / SetTrackFlags
    assert_cmd_reversible(
        &mut proj,
        &mut hist,
        Box::new(AddTrack::new(TrackKind::Video, "V3")),
    );
    let v3_id = proj.timeline.video_tracks[2].id;
    assert_cmd_reversible(
        &mut proj,
        &mut hist,
        Box::new(SetTrackFlags::new(
            v3_id,
            Some(true),
            Some(false),
            Some(true),
        )),
    );
    assert_cmd_reversible(&mut proj, &mut hist, Box::new(RemoveTrack::new(v3_id)));

    // AddClips (linked)
    let v1 = proj.timeline.video_tracks[0].id;
    let a1 = proj.timeline.audio_tracks[0].id;
    let link1 = LinkId::new();
    let mut vc1 = Clip::new(
        asset.id,
        StreamIndex(0),
        Time::ZERO,
        Time::from_secs_f64(1.0),
        Time::from_secs_f64(3.0),
    );
    vc1.link = Some(link1);
    let mut ac1 = Clip::new(
        asset.id,
        StreamIndex(1),
        Time::ZERO,
        Time::from_secs_f64(1.0),
        Time::from_secs_f64(3.0),
    );
    ac1.link = Some(link1);
    let vc1_id = vc1.id;
    let ac1_id = ac1.id;
    assert_cmd_reversible(
        &mut proj,
        &mut hist,
        Box::new(AddClips::new(vec![(v1, vc1), (a1, ac1)])),
    );

    let link2 = LinkId::new();
    let mut vc2 = Clip::new(
        asset2.id,
        StreamIndex(0),
        Time::from_secs_f64(3.0),
        Time::from_secs_f64(2.0),
        Time::from_secs_f64(3.0),
    );
    vc2.link = Some(link2);
    let mut ac2 = Clip::new(
        asset2.id,
        StreamIndex(1),
        Time::from_secs_f64(3.0),
        Time::from_secs_f64(2.0),
        Time::from_secs_f64(3.0),
    );
    ac2.link = Some(link2);
    let vc2_id = vc2.id;
    assert_cmd_reversible(
        &mut proj,
        &mut hist,
        Box::new(AddClips::new(vec![(v1, vc2), (a1, ac2)])),
    );

    // AddTransition / SetTransitionDuration / RemoveTransition
    assert_cmd_reversible(
        &mut proj,
        &mut hist,
        Box::new(AddTransition::new(
            v1,
            vc1_id,
            vc2_id,
            TransitionKind::CrossDissolve,
            Time::from_secs_f64(1.0),
        )),
    );
    let tr_id = proj.timeline.video_tracks[0].transitions[0].id;
    assert_cmd_reversible(
        &mut proj,
        &mut hist,
        Box::new(SetTransitionDuration::new(
            v1,
            tr_id,
            Time::from_secs_f64(0.5),
            None,
        )),
    );
    assert_cmd_reversible(
        &mut proj,
        &mut hist,
        Box::new(RemoveTransition::new(v1, tr_id)),
    );

    // SetClipProps
    assert_cmd_reversible(
        &mut proj,
        &mut hist,
        Box::new(SetClipProps::new(
            vc1_id,
            ClipPropsSnapshot {
                transform: Transform {
                    x: 0.1,
                    y: -0.2,
                    scale_x: 1.5,
                    scale_y: 1.5,
                    rotation_deg: 15.0,
                },
                opacity: 0.8,
                audio: ClipAudio {
                    gain_db: -3.0,
                    pan: 0.25,
                },
                color_adjust: (0.1, 1.2, 1.1),
            },
            None,
        )),
    );

    // MoveClips (linked)
    assert_cmd_reversible(
        &mut proj,
        &mut hist,
        Box::new(MoveClips::new(
            vec![ClipMove {
                clip_id: vc2_id,
                new_track: v1,
                new_start: Time::from_secs_f64(4.0),
            }],
            false,
        )),
    );

    // TrimClip (linked)
    assert_cmd_reversible(
        &mut proj,
        &mut hist,
        Box::new(TrimClip::new(
            vc1_id,
            TrimEdge::Right,
            Time::from_secs_f64(-0.5),
            false,
        )),
    );

    // SplitAt (linked)
    assert_cmd_reversible(
        &mut proj,
        &mut hist,
        Box::new(SplitAt::new(vc1_id, Time::from_secs_f64(1.0), false)),
    );

    // UnlinkClips & LinkClips
    assert_cmd_reversible(
        &mut proj,
        &mut hist,
        Box::new(UnlinkClips::new(vec![vc1_id])),
    );
    assert_cmd_reversible(
        &mut proj,
        &mut hist,
        Box::new(LinkClips::new(vec![vc1_id, ac1_id])),
    );

    // RemoveClips
    assert_cmd_reversible(
        &mut proj,
        &mut hist,
        Box::new(RemoveClips::new(vec![vc2_id], false)),
    );
}

#[test]
fn linked_move_trim_split_operate_on_av_pair_and_alt_unlinks() {
    let mut proj = Project::new("linked");
    let mut hist = History::new();
    let asset = sample_video_audio_asset("av", 10.0);
    hist.execute(&mut proj, Box::new(ImportMedia::new(asset.clone())))
        .unwrap();

    let (vid, aid, _) = setup_linked_pair(&mut proj, &mut hist, &asset, 1.0, 1.0, 4.0);
    let v1 = proj.timeline.video_tracks[0].id;

    // Linked move shifts both V and A
    hist.execute(
        &mut proj,
        Box::new(MoveClips::new(
            vec![ClipMove {
                clip_id: vid,
                new_track: v1,
                new_start: Time::from_secs_f64(2.0),
            }],
            false,
        )),
    )
    .unwrap();
    assert_eq!(
        proj.timeline.find_clip(vid).unwrap().1.timeline_start,
        Time::from_secs_f64(2.0)
    );
    assert_eq!(
        proj.timeline.find_clip(aid).unwrap().1.timeline_start,
        Time::from_secs_f64(2.0)
    );

    // Linked trim shifts both V and A
    hist.execute(
        &mut proj,
        Box::new(TrimClip::new(
            vid,
            TrimEdge::Left,
            Time::from_secs_f64(0.5),
            false,
        )),
    )
    .unwrap();
    assert_eq!(
        proj.timeline.find_clip(vid).unwrap().1.duration,
        Time::from_secs_f64(3.5)
    );
    assert_eq!(
        proj.timeline.find_clip(aid).unwrap().1.duration,
        Time::from_secs_f64(3.5)
    );

    // Unlinked move (Alt) shifts only video
    hist.execute(
        &mut proj,
        Box::new(MoveClips::new(
            vec![ClipMove {
                clip_id: vid,
                new_track: v1,
                new_start: Time::from_secs_f64(3.0),
            }],
            true,
        )),
    )
    .unwrap();
    assert_eq!(
        proj.timeline.find_clip(vid).unwrap().1.timeline_start,
        Time::from_secs_f64(3.0)
    );
    assert_eq!(
        proj.timeline.find_clip(aid).unwrap().1.timeline_start,
        Time::from_secs_f64(2.5)
    );

    // Align again and linked split
    hist.undo(&mut proj);
    hist.execute(
        &mut proj,
        Box::new(SplitAt::new(vid, Time::from_secs_f64(4.0), false)),
    )
    .unwrap();
    assert_eq!(proj.timeline.video_tracks[0].clips.len(), 2);
    assert_eq!(proj.timeline.audio_tracks[0].clips.len(), 2);
    assert_eq!(
        proj.timeline.video_tracks[0].clips[0].link,
        proj.timeline.audio_tracks[0].clips[0].link
    );
    assert_eq!(
        proj.timeline.video_tracks[0].clips[1].link,
        proj.timeline.audio_tracks[0].clips[1].link
    );
    assert_ne!(
        proj.timeline.video_tracks[0].clips[0].link,
        proj.timeline.video_tracks[0].clips[1].link
    );
}

#[test]
fn transition_handles_and_validation_failures() {
    let mut proj = Project::new("tr");
    let mut hist = History::new();
    let asset = sample_video_audio_asset("clip", 4.0);
    hist.execute(&mut proj, Box::new(ImportMedia::new(asset.clone())))
        .unwrap();
    let v1 = proj.timeline.video_tracks[0].id;

    // Clip A at 0..2 (source 0..2 -> post-handle 2s), Clip B at 2..4 (source 0..2 -> NO pre-handle!)
    let c_a = Clip::new(
        asset.id,
        StreamIndex(0),
        Time::ZERO,
        Time::ZERO,
        Time::from_secs_f64(2.0),
    );
    let c_b = Clip::new(
        asset.id,
        StreamIndex(0),
        Time::from_secs_f64(2.0),
        Time::ZERO,
        Time::from_secs_f64(2.0),
    );
    let a_id = c_a.id;
    let b_id = c_b.id;
    hist.execute(
        &mut proj,
        Box::new(AddClips::new(vec![(v1, c_a), (v1, c_b)])),
    )
    .unwrap();

    // Should fail because c_b has 0 pre-handle
    let err = hist
        .execute(
            &mut proj,
            Box::new(AddTransition::new(
                v1,
                a_id,
                b_id,
                TransitionKind::CrossDissolve,
                Time::from_secs_f64(1.0),
            )),
        )
        .unwrap_err();
    assert!(matches!(err, EditError::InsufficientHandles));

    // Trim c_b left by +1.0s so it gains 1.0s pre-handle
    hist.execute(
        &mut proj,
        Box::new(TrimClip::new(
            b_id,
            TrimEdge::Left,
            Time::from_secs_f64(1.0),
            true,
        )),
    )
    .unwrap();
    // Move c_b back to 2.0s so it touches c_a
    hist.execute(
        &mut proj,
        Box::new(MoveClips::new(
            vec![ClipMove {
                clip_id: b_id,
                new_track: v1,
                new_start: Time::from_secs_f64(2.0),
            }],
            true,
        )),
    )
    .unwrap();

    // Now transition of 1.0s (0.5s on each side) succeeds
    hist.execute(
        &mut proj,
        Box::new(AddTransition::new(
            v1,
            a_id,
            b_id,
            TransitionKind::CrossDissolve,
            Time::from_secs_f64(1.0),
        )),
    )
    .unwrap();

    // Query at junction t=2.0s => midpoint progress 0.5
    let layers = proj
        .timeline
        .active_video_layers_at(Time::from_secs_f64(2.0));
    assert_eq!(layers.len(), 1);
    match &layers[0].source {
        ActiveVideoSource::Transition { progress, .. } => {
            assert!((progress - 0.5).abs() < 1e-4, "progress={progress}");
        }
        other => panic!("expected Transition, got {other:?}"),
    }

    // Overlap check in validate()
    let mut bad_track = proj.timeline.video_tracks[0].clone();
    bad_track.clips[1].timeline_start = Time::from_secs_f64(1.5);
    assert!(matches!(
        bad_track.validate(&proj.media),
        Err(ValidationError::ClipOverlap(_, _))
    ));
}

#[test]
fn ron_round_trip_relative_paths_and_v0_migration() {
    let dir = std::env::temp_dir().join(format!("kadr_io_test_{}", uuid::Uuid::new_v4()));
    let media_dir = dir.join("assets");
    std::fs::create_dir_all(&media_dir).unwrap();

    let mut proj = Project::new("roundtrip");
    let mut asset = sample_video_audio_asset("vid", 5.0);
    asset.path = media_dir.join("vid.mp4");
    proj.media.insert(asset);

    let proj_path = dir.join("demo.kadr");
    save_project(&proj, &proj_path).unwrap();

    let raw = std::fs::read_to_string(&proj_path).unwrap();
    assert!(
        raw.contains("assets/vid.mp4"),
        "expected relative path in RON:\n{raw}"
    );

    let loaded = load_project(&proj_path).unwrap();
    assert_eq!(loaded, proj);

    // v0 migration test (missing `version` field)
    let without_ver = raw.replacen("version: 1,", "", 1);
    let migrated = migrate_ron(&without_ver).unwrap();
    assert_eq!(migrated.version, PROJECT_SCHEMA_VERSION);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn command_merge_coalesces_slider_updates() {
    let mut proj = Project::new("merge");
    let mut hist = History::new();
    let asset = sample_video_audio_asset("c", 5.0);
    hist.execute(&mut proj, Box::new(ImportMedia::new(asset.clone())))
        .unwrap();
    let (vid, _, _) = setup_linked_pair(&mut proj, &mut hist, &asset, 0.0, 0.0, 3.0);

    for i in 1..=5 {
        hist.execute(
            &mut proj,
            Box::new(SetClipProps::new(
                vid,
                ClipPropsSnapshot {
                    transform: Transform::default(),
                    opacity: 0.1 * i as f32,
                    audio: ClipAudio::default(),
                    color_adjust: (0.0, 1.0, 1.0),
                },
                Some(42),
            )),
        )
        .unwrap();
    }
    assert!((proj.timeline.find_clip(vid).unwrap().1.opacity - 0.5).abs() < 1e-6);
    // Single undo should revert all 5 merged slider steps back to 1.0
    hist.undo(&mut proj);
    assert!((proj.timeline.find_clip(vid).unwrap().1.opacity - 1.0).abs() < 1e-6);
}

#[test]
fn history_caps_undo_stack_at_max_history() {
    let mut proj = Project::new("cap");
    let mut hist = History::new();
    for i in 0..(MAX_HISTORY + 25) {
        let asset = sample_video_audio_asset(&format!("m_{i}"), 2.0);
        hist.execute(&mut proj, Box::new(ImportMedia::new(asset)))
            .unwrap();
    }
    let mut undone = 0usize;
    while hist.undo(&mut proj) {
        undone += 1;
    }
    assert_eq!(undone, MAX_HISTORY);
}

#[test]
fn command_invariants_lock_checks_multi_link_move_partial_split_and_relocate() {
    let mut proj = Project::new("inv");
    let mut hist = History::new();
    let asset = sample_video_audio_asset("clip", 10.0);
    hist.execute(&mut proj, Box::new(ImportMedia::new(asset.clone())))
        .unwrap();

    // 1. AddClips pre-validates all target tracks before mutating any track
    let v1 = proj.timeline.video_tracks[0].id;
    let a1 = proj.timeline.audio_tracks[0].id;
    hist.execute(
        &mut proj,
        Box::new(SetTrackFlags::new(a1, None, Some(true), None)),
    )
    .unwrap();
    let vc = Clip::new(
        asset.id,
        StreamIndex(0),
        Time::ZERO,
        Time::ZERO,
        Time::from_secs_f64(2.0),
    );
    let ac = Clip::new(
        asset.id,
        StreamIndex(1),
        Time::ZERO,
        Time::ZERO,
        Time::from_secs_f64(2.0),
    );
    let err = hist
        .execute(&mut proj, Box::new(AddClips::new(vec![(v1, vc), (a1, ac)])))
        .unwrap_err();
    assert!(matches!(err, EditError::TrackLocked(_)));
    assert!(proj.timeline.video_tracks[0].clips.is_empty());

    // RemoveTrack rejects locked track even when another track exists
    hist.execute(&mut proj, Box::new(AddTrack::new(TrackKind::Audio, "A2")))
        .unwrap();
    let rm_err = hist
        .execute(&mut proj, Box::new(RemoveTrack::new(a1)))
        .unwrap_err();
    assert!(matches!(rm_err, EditError::TrackLocked(_)));

    // Unlock a1 for subsequent tests
    hist.execute(
        &mut proj,
        Box::new(SetTrackFlags::new(a1, None, Some(false), None)),
    )
    .unwrap();

    // 2. MoveClips with two distinct linked groups applies each group's own delta
    let (v_a, a_a, _) = setup_linked_pair(&mut proj, &mut hist, &asset, 0.0, 0.0, 2.0);
    let (v_b, a_b, _) = setup_linked_pair(&mut proj, &mut hist, &asset, 3.0, 3.0, 2.0);
    hist.execute(
        &mut proj,
        Box::new(MoveClips::new(
            vec![
                ClipMove {
                    clip_id: v_a,
                    new_track: v1,
                    new_start: Time::from_secs_f64(0.5), // +0.5s
                },
                ClipMove {
                    clip_id: v_b,
                    new_track: v1,
                    new_start: Time::from_secs_f64(5.0), // +2.0s
                },
            ],
            false,
        )),
    )
    .unwrap();
    assert_eq!(
        proj.timeline.find_clip(a_a).unwrap().1.timeline_start,
        Time::from_secs_f64(0.5)
    );
    assert_eq!(
        proj.timeline.find_clip(a_b).unwrap().1.timeline_start,
        Time::from_secs_f64(5.0)
    );

    // 3. SplitAt when only video clip crosses `at` keeps original link on left and unlinks right
    hist.execute(
        &mut proj,
        Box::new(MoveClips::new(
            vec![ClipMove {
                clip_id: v_b,
                new_track: v1,
                new_start: Time::from_secs_f64(6.0),
            }],
            true,
        )),
    )
    .unwrap();
    let orig_link = proj.timeline.find_clip(v_b).unwrap().1.link;
    assert_eq!(proj.timeline.find_clip(a_b).unwrap().1.link, orig_link);
    // Split v_b at 7.5s (a_b ends at 7.0s, so a_b does NOT cross 7.5s)
    hist.execute(
        &mut proj,
        Box::new(SplitAt::new(v_b, Time::from_secs_f64(7.5), false)),
    )
    .unwrap();
    let left_link = proj.timeline.find_clip(v_b).unwrap().1.link;
    assert_eq!(left_link, orig_link);
    assert_eq!(proj.timeline.find_clip(a_b).unwrap().1.link, orig_link);

    // 4. RelocateMedia updates asset metadata and reverts cleanly
    let mut relocated = asset.clone();
    relocated.name = "relocated.mp4".into();
    relocated.path = std::path::PathBuf::from("/tmp/relocated.mp4");
    hist.execute(&mut proj, Box::new(RelocateMedia::new(asset.id, relocated)))
        .unwrap();
    assert_eq!(proj.media.get(asset.id).unwrap().name, "relocated.mp4");
    assert!(hist.undo(&mut proj));
    assert_eq!(proj.media.get(asset.id).unwrap().name, "clip");
}

#[test]
fn v0110_ron_validation_rational_min_and_frame_ceil() {
    // Rational::new must not overflow on i64::MIN
    let r = Rational::new(i64::MIN, -2);
    assert!(r.den > 0);
    let r2 = Rational::new(2, i64::MIN);
    assert!(r2.den > 0);

    // Time::to_frame_ceil rounds up partial frames
    let fps30 = Rational::fps(30, 1);
    assert_eq!(Time::from_frames(10, fps30).to_frame_ceil(fps30), 10);
    assert_eq!(
        (Time::from_frames(10, fps30) + Time::from_ticks(1)).to_frame_ceil(fps30),
        11
    );

    // migrate_ron rejects invalid settings (fps.den == 0)
    let proj = Project::new("bad");
    let ron_ok = ron::ser::to_string_pretty(&proj, ron::ser::PrettyConfig::default()).unwrap();
    let ron_bad = ron_ok.replacen("den: 1,", "den: 0,", 1);
    let err = migrate_ron(&ron_bad).unwrap_err();
    assert!(matches!(err, IoError::InvalidProject(_)));
}

#[test]
fn v0110_split_at_prunes_invalidated_transition_and_reverts() {
    let mut proj = Project::new("split_tr");
    let mut hist = History::new();
    let asset = sample_video_audio_asset("clip", 10.0);
    hist.execute(&mut proj, Box::new(ImportMedia::new(asset.clone())))
        .unwrap();
    let v1 = proj.timeline.video_tracks[0].id;
    let c1 = Clip::new(
        asset.id,
        StreamIndex(0),
        Time::ZERO,
        Time::from_secs_f64(1.0),
        Time::from_secs_f64(3.0),
    );
    let c1_id = c1.id;
    let c2 = Clip::new(
        asset.id,
        StreamIndex(0),
        Time::from_secs_f64(3.0),
        Time::from_secs_f64(2.0),
        Time::from_secs_f64(3.0),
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
            Time::from_secs_f64(1.0),
        )),
    )
    .unwrap();
    assert_eq!(proj.timeline.video_tracks[0].transitions.len(), 1);

    // Split c1 at 2.8s so right half is only 0.2s (< 0.5s left_half of the 1.0s transition).
    hist.execute(
        &mut proj,
        Box::new(SplitAt::new(c1_id, Time::from_secs_f64(2.8), true)),
    )
    .unwrap();
    assert!(proj.timeline.video_tracks[0].transitions.is_empty());

    // Undo restores both the unsplit clip and the original transition.
    assert!(hist.undo(&mut proj));
    assert_eq!(proj.timeline.video_tracks[0].clips.len(), 2);
    assert_eq!(proj.timeline.video_tracks[0].transitions.len(), 1);
}

#[test]
fn relative_paths_survive_save_as_and_autosave() {
    let root = std::env::temp_dir().join(format!("kadr_p1_4_{}", MediaId::new().0));
    let dir_a = root.join("dir_a");
    let dir_b = root.join("nested").join("dir_b");
    let media_dir = root.join("media");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    std::fs::create_dir_all(&media_dir).unwrap();

    let media_file = media_dir.join("clip.mp4");
    std::fs::write(&media_file, b"dummy").unwrap();
    let canon_media = std::fs::canonicalize(&media_file).unwrap();

    let mut proj = Project::new("rel");
    let mut asset = sample_video_audio_asset("clip", 5.0);
    // Simulate a relative path stored on the asset (e.g. from relative CLI or relative load).
    asset.path = media_file.clone();
    let asset_id = asset.id;
    proj.media.insert(asset);

    let path_a = dir_a.join("a.kadr");
    save_project(&proj, &path_a).unwrap();
    let loaded_a = load_project(&path_a).unwrap();
    assert!(loaded_a.media.get(asset_id).unwrap().path.is_absolute());
    assert_eq!(
        std::fs::canonicalize(&loaded_a.media.get(asset_id).unwrap().path).unwrap(),
        canon_media
    );

    // Save As into a completely different directory must recompute the relative path cleanly.
    let path_b = dir_b.join("b.kadr");
    save_project(&loaded_a, &path_b).unwrap();
    let loaded_b = load_project(&path_b).unwrap();
    assert_eq!(
        std::fs::canonicalize(&loaded_b.media.get(asset_id).unwrap().path).unwrap(),
        canon_media
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn v020_ripple_delete_ripple_trim_rolling_slip_slide_and_undo() {
    let mut proj = Project::new("v020_edits");
    let mut hist = History::new();
    let asset = sample_video_audio_asset("src", 20.0);
    hist.execute(&mut proj, Box::new(ImportMedia::new(asset.clone())))
        .unwrap();
    let v1 = proj.timeline.video_tracks[0].id;
    let a1 = proj.timeline.audio_tracks[0].id;

    // Place 3 touching linked pairs: [0..4), [4..8), [8..12) with source handles [2..6), [2..6), [2..6)
    let (v_c1, _a_c1, _) = setup_linked_pair(&mut proj, &mut hist, &asset, 0.0, 2.0, 4.0);
    let (v_c2, a_c2, _) = setup_linked_pair(&mut proj, &mut hist, &asset, 4.0, 2.0, 4.0);
    let (v_c3, a_c3, _) = setup_linked_pair(&mut proj, &mut hist, &asset, 8.0, 2.0, 4.0);

    // 1. RollingEdit on junction v_c1 | v_c2 by +1.0s (total stays 12s, linked audio rolls too!)
    let before_roll = proj.clone();
    hist.execute(
        &mut proj,
        Box::new(RollingEdit::new(
            v1,
            v_c1,
            v_c2,
            Time::from_secs_f64(1.0),
            false,
        )),
    )
    .unwrap();
    assert_eq!(proj.timeline.duration(), Time::from_secs_f64(12.0));
    assert_eq!(
        proj.timeline.find_clip(v_c1).unwrap().1.duration,
        Time::from_secs_f64(5.0)
    );
    assert_eq!(
        proj.timeline.find_clip(v_c2).unwrap().1.timeline_start,
        Time::from_secs_f64(5.0)
    );
    assert_eq!(
        proj.timeline.find_clip(v_c2).unwrap().1.source_in,
        Time::from_secs_f64(3.0)
    );
    assert_eq!(
        proj.timeline.find_clip(a_c2).unwrap().1.timeline_start,
        Time::from_secs_f64(5.0)
    );
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_roll);

    // 2. SlipClip shifts source_in without changing timeline_start or duration
    let before_slip = proj.clone();
    hist.execute(
        &mut proj,
        Box::new(SlipClip::new(v_c2, Time::from_secs_f64(1.5), false)),
    )
    .unwrap();
    let vc2_now = proj.timeline.find_clip(v_c2).unwrap().1;
    assert_eq!(vc2_now.timeline_start, Time::from_secs_f64(4.0));
    assert_eq!(vc2_now.duration, Time::from_secs_f64(4.0));
    assert_eq!(vc2_now.source_in, Time::from_secs_f64(3.5));
    assert_eq!(
        proj.timeline.find_clip(a_c2).unwrap().1.source_in,
        Time::from_secs_f64(3.5)
    );
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_slip);

    // 3. SlideClip moves v_c2 by +1.0s, lengthening v_c1 and shortening v_c3, keeping total 12s
    let before_slide = proj.clone();
    hist.execute(
        &mut proj,
        Box::new(SlideClip::new(v_c2, Time::from_secs_f64(1.0), false)),
    )
    .unwrap();
    assert_eq!(proj.timeline.duration(), Time::from_secs_f64(12.0));
    assert_eq!(
        proj.timeline.find_clip(v_c1).unwrap().1.duration,
        Time::from_secs_f64(5.0)
    );
    assert_eq!(
        proj.timeline.find_clip(v_c2).unwrap().1.timeline_start,
        Time::from_secs_f64(5.0)
    );
    assert_eq!(
        proj.timeline.find_clip(v_c3).unwrap().1.timeline_start,
        Time::from_secs_f64(9.0)
    );
    assert_eq!(
        proj.timeline.find_clip(v_c3).unwrap().1.duration,
        Time::from_secs_f64(3.0)
    );
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_slide);

    // 4. RippleTrim right edge of v_c1 by -1.0s pulls v_c2 and v_c3 left by 1.0s
    let before_rtrim = proj.clone();
    hist.execute(
        &mut proj,
        Box::new(RippleTrim::new(
            v_c1,
            TrimEdge::Right,
            Time::from_secs_f64(-1.0),
            false,
        )),
    )
    .unwrap();
    assert_eq!(proj.timeline.duration(), Time::from_secs_f64(11.0));
    assert_eq!(
        proj.timeline.find_clip(v_c2).unwrap().1.timeline_start,
        Time::from_secs_f64(3.0)
    );
    assert_eq!(
        proj.timeline.find_clip(a_c3).unwrap().1.timeline_start,
        Time::from_secs_f64(7.0)
    );
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_rtrim);

    // 5. RippleDelete v_c2 removes linked pair and pulls v_c3 / a_c3 from 8.0s -> 4.0s
    let before_rdel = proj.clone();
    hist.execute(&mut proj, Box::new(RippleDelete::new(vec![v_c2], false)))
        .unwrap();
    assert_eq!(proj.timeline.find_track(v1).unwrap().clips.len(), 2);
    assert_eq!(proj.timeline.find_track(a1).unwrap().clips.len(), 2);
    assert_eq!(
        proj.timeline.find_clip(v_c3).unwrap().1.timeline_start,
        Time::from_secs_f64(4.0)
    );
    assert_eq!(
        proj.timeline.find_clip(a_c3).unwrap().1.timeline_start,
        Time::from_secs_f64(4.0)
    );
    assert_eq!(proj.timeline.duration(), Time::from_secs_f64(8.0));
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_rdel);
}

#[test]
fn v020_markers_crud_clip_tracking_and_legacy_ron_compat() {
    let mut proj = Project::new("markers");
    let mut hist = History::new();
    let asset = sample_video_audio_asset("m", 10.0);
    hist.execute(&mut proj, Box::new(ImportMedia::new(asset.clone())))
        .unwrap();
    let (vc, _, _) = setup_linked_pair(&mut proj, &mut hist, &asset, 2.0, 1.0, 4.0);

    // Add timeline marker + clip marker
    let tm = Marker::timeline(Time::from_secs_f64(5.0), "Beat Drop", MarkerColor::Yellow);
    let tm_id = tm.id;
    let cm = Marker::on_clip(vc, Time::from_secs_f64(2.5), "Cue", MarkerColor::Cyan);
    let cm_id = cm.id;

    hist.execute(&mut proj, Box::new(AddMarker::new(tm)))
        .unwrap();
    hist.execute(&mut proj, Box::new(AddMarker::new(cm)))
        .unwrap();
    assert_eq!(proj.timeline.markers.len(), 2);

    // Clip starts at 2.0s with source_in 1.0s -> source_time 2.5s maps to timeline 3.5s
    assert_eq!(
        proj.timeline
            .marker_timeline_time(proj.timeline.find_marker(cm_id).unwrap()),
        Some(Time::from_secs_f64(3.5))
    );

    // Update marker label & color and verify undo
    hist.execute(
        &mut proj,
        Box::new(UpdateMarker::new(
            tm_id,
            None,
            Some("Chorus".into()),
            Some(MarkerColor::Red),
        )),
    )
    .unwrap();
    assert_eq!(proj.timeline.find_marker(tm_id).unwrap().label, "Chorus");
    assert_eq!(
        proj.timeline.find_marker(tm_id).unwrap().color,
        MarkerColor::Red
    );
    assert!(hist.undo(&mut proj));
    assert_eq!(proj.timeline.find_marker(tm_id).unwrap().label, "Beat Drop");

    // Removing the clip prunes its clip marker, and undo restores it
    hist.execute(&mut proj, Box::new(RemoveClips::new(vec![vc], false)))
        .unwrap();
    assert!(proj.timeline.find_marker(cm_id).is_none());
    assert!(hist.undo(&mut proj));
    assert!(proj.timeline.find_marker(cm_id).is_some());

    // Remove timeline marker
    hist.execute(&mut proj, Box::new(RemoveMarker::new(tm_id)))
        .unwrap();
    assert!(proj.timeline.find_marker(tm_id).is_none());
    assert!(hist.undo(&mut proj));
    assert!(proj.timeline.find_marker(tm_id).is_some());

    // Verify round-trip with markers AND legacy v0.1.x RON without `markers` field
    let serialized = ron::ser::to_string_pretty(&proj, ron::ser::PrettyConfig::default()).unwrap();
    let roundtrip = migrate_ron(&serialized).expect("v0.2.0 RON with markers must load");
    assert_eq!(roundtrip.timeline.markers.len(), 2);

    let empty_proj = Project::new("legacy");
    let legacy_ron =
        ron::ser::to_string_pretty(&empty_proj, ron::ser::PrettyConfig::default()).unwrap();
    let without_markers = legacy_ron.replace("markers: [],", "");
    assert!(!without_markers.contains("markers:"));
    let loaded = migrate_ron(&without_markers).expect("v0.1.x RON without markers must load");
    assert!(loaded.timeline.markers.is_empty());
}

#[test]
fn audit_split_at_and_remove_track_clip_markers_and_undo() {
    let mut proj = Project::new("audit_markers");
    let mut hist = History::new();
    let asset = sample_video_audio_asset("clip", 10.0);
    hist.execute(&mut proj, Box::new(ImportMedia::new(asset.clone())))
        .unwrap();

    // Add a second video track so we can also test RemoveTrack
    hist.execute(&mut proj, Box::new(AddTrack::new(TrackKind::Video, "V2")))
        .unwrap();
    let v2 = proj.timeline.video_tracks[1].id;
    let c = Clip::new(
        asset.id,
        StreamIndex(0),
        Time::from_secs_f64(1.0),
        Time::from_secs_f64(0.5),
        Time::from_secs_f64(4.0),
    );
    let cid = c.id;
    hist.execute(&mut proj, Box::new(AddClips::new(vec![(v2, c)])))
        .unwrap();

    // Two clip markers: one in left half (source_t = 1.0s), one in right half (source_t = 3.5s)
    let m_left = Marker::on_clip(cid, Time::from_secs_f64(1.0), "L", MarkerColor::Cyan);
    let m_right = Marker::on_clip(cid, Time::from_secs_f64(3.5), "R", MarkerColor::Yellow);
    let m_left_id = m_left.id;
    let m_right_id = m_right.id;
    hist.execute(&mut proj, Box::new(AddMarker::new(m_left)))
        .unwrap();
    hist.execute(&mut proj, Box::new(AddMarker::new(m_right)))
        .unwrap();

    // P1-6: SplitAt at t=3.0s (right_source_in = 2.5s) migrates m_right to right clip
    hist.execute(
        &mut proj,
        Box::new(SplitAt::new(cid, Time::from_secs_f64(3.0), true)),
    )
    .unwrap();
    let right_id = proj.timeline.video_tracks[1].clips[1].id;
    assert_eq!(
        proj.timeline.find_marker(m_left_id).unwrap().clip_id,
        Some(cid)
    );
    assert_eq!(
        proj.timeline.find_marker(m_right_id).unwrap().clip_id,
        Some(right_id)
    );
    assert_eq!(
        proj.timeline
            .marker_timeline_time(proj.timeline.find_marker(m_right_id).unwrap()),
        Some(Time::from_secs_f64(4.0))
    );
    proj.validate().expect("valid after split");

    // Undo restores m_right back to original clip id
    assert!(hist.undo(&mut proj));
    assert_eq!(
        proj.timeline.find_marker(m_right_id).unwrap().clip_id,
        Some(cid)
    );

    // P1-7: RemoveTrack prunes orphan clip markers and undo restores them
    hist.execute(&mut proj, Box::new(RemoveTrack::new(v2)))
        .unwrap();
    assert!(proj.timeline.markers.is_empty());
    proj.validate().expect("valid after remove track");
    assert!(hist.undo(&mut proj));
    assert_eq!(proj.timeline.markers.len(), 2);
    proj.validate().expect("valid after undo remove track");
}

#[test]
fn audit_ripple_delete_av_sync_move_transition_and_marker_validation() {
    let mut proj = Project::new("audit_ripple_sync");
    let mut hist = History::new();
    let asset = sample_video_audio_asset("src", 20.0);
    hist.execute(&mut proj, Box::new(ImportMedia::new(asset.clone())))
        .unwrap();

    let v1 = proj.timeline.video_tracks[0].id;
    // Place a video-only clip at [0..2s] on V1 (nothing on A1 at 0..2s),
    // followed by a linked A/V pair at [2..5s] on V1+A1.
    let intro = Clip::new(
        asset.id,
        StreamIndex(0),
        Time::ZERO,
        Time::ZERO,
        Time::from_secs_f64(2.0),
    );
    let intro_id = intro.id;
    hist.execute(&mut proj, Box::new(AddClips::new(vec![(v1, intro)])))
        .unwrap();
    let (v_pair, a_pair, _) = setup_linked_pair(&mut proj, &mut hist, &asset, 2.0, 0.0, 3.0);

    // P1-8: RippleDelete of video-only `intro` shifts BOTH v_pair AND a_pair by -2.0s to keep A/V sync!
    hist.execute(
        &mut proj,
        Box::new(RippleDelete::new(vec![intro_id], false)),
    )
    .unwrap();
    assert_eq!(
        proj.timeline.find_clip(v_pair).unwrap().1.timeline_start,
        Time::ZERO
    );
    assert_eq!(
        proj.timeline.find_clip(a_pair).unwrap().1.timeline_start,
        Time::ZERO
    );
    assert!(hist.undo(&mut proj));
    assert_eq!(
        proj.timeline.find_clip(v_pair).unwrap().1.timeline_start,
        Time::from_secs_f64(2.0)
    );
    assert_eq!(
        proj.timeline.find_clip(a_pair).unwrap().1.timeline_start,
        Time::from_secs_f64(2.0)
    );

    // P2: MoveClips preserves internal transition when moving both adjacent clips to V2
    hist.execute(&mut proj, Box::new(AddTrack::new(TrackKind::Video, "V2")))
        .unwrap();
    let v2 = proj.timeline.video_tracks[1].id;
    let c1 = Clip::new(
        asset.id,
        StreamIndex(0),
        Time::from_secs_f64(10.0),
        Time::from_secs_f64(1.0),
        Time::from_secs_f64(2.0),
    );
    let c2 = Clip::new(
        asset.id,
        StreamIndex(0),
        Time::from_secs_f64(12.0),
        Time::from_secs_f64(1.0),
        Time::from_secs_f64(2.0),
    );
    let (c1_id, c2_id) = (c1.id, c2.id);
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
    hist.execute(
        &mut proj,
        Box::new(MoveClips::new(
            vec![
                ClipMove {
                    clip_id: c1_id,
                    new_track: v2,
                    new_start: Time::from_secs_f64(1.0),
                },
                ClipMove {
                    clip_id: c2_id,
                    new_track: v2,
                    new_start: Time::from_secs_f64(3.0),
                },
            ],
            true,
        )),
    )
    .unwrap();
    assert!(proj.timeline.video_tracks[0].transitions.is_empty());
    assert_eq!(proj.timeline.video_tracks[1].transitions.len(), 1);
    proj.validate().expect("valid after cross-track group move");

    // P2: TrackLocked blocks clip-attached markers & P3: UpdateMarker merges consecutive updates
    let cm = Marker::on_clip(c1_id, Time::from_secs_f64(1.5), "A", MarkerColor::Cyan);
    let cm_id = cm.id;
    hist.execute(&mut proj, Box::new(AddMarker::new(cm)))
        .unwrap();
    hist.execute(
        &mut proj,
        Box::new(UpdateMarker::new(cm_id, None, Some("B".into()), None)),
    )
    .unwrap();
    hist.execute(
        &mut proj,
        Box::new(UpdateMarker::new(
            cm_id,
            None,
            Some("C".into()),
            Some(MarkerColor::Red),
        )),
    )
    .unwrap();
    assert_eq!(proj.timeline.find_marker(cm_id).unwrap().label, "C");
    assert_eq!(
        proj.timeline.find_marker(cm_id).unwrap().color,
        MarkerColor::Red
    );
    // Single undo reverts both merged UpdateMarker calls back to "A" / Cyan
    assert!(hist.undo(&mut proj));
    assert_eq!(proj.timeline.find_marker(cm_id).unwrap().label, "A");
    assert_eq!(
        proj.timeline.find_marker(cm_id).unwrap().color,
        MarkerColor::Cyan
    );

    // Lock V2 -> RemoveMarker on clip-attached marker must fail with TrackLocked
    hist.execute(
        &mut proj,
        Box::new(SetTrackFlags::new(v2, None, Some(true), None)),
    )
    .unwrap();
    let lock_err = hist
        .execute(&mut proj, Box::new(RemoveMarker::new(cm_id)))
        .unwrap_err();
    assert!(matches!(lock_err, EditError::TrackLocked(_)));

    // P2: Timeline::validate detects orphan clip marker and negative timestamp
    let mut bad = proj.clone();
    bad.timeline.markers.push(Marker::on_clip(
        ClipId::new(),
        Time::ZERO,
        "orphan",
        MarkerColor::Red,
    ));
    assert!(matches!(
        bad.timeline.validate(&bad.media),
        Err(ValidationError::OrphanClipMarker(_, _))
    ));
    assert!(bad.validate().is_err());
}

#[test]
fn v023_ripple_trim_link_propagation_remove_track_markers_and_clip_props_flag() {
    let mut proj = Project::new("v023_core");
    let asset = sample_video_audio_asset("clip", 10.0);
    let aid = asset.id;
    let v1 = proj.timeline.video_tracks[0].id;
    let a1 = proj.timeline.audio_tracks[0].id;
    let mut hist = History::new();
    hist.execute(&mut proj, Box::new(ImportMedia::new(asset)))
        .unwrap();

    // V1: [unlinked v_head 0..2s] [linked v_tail 2..4s]
    // A1:                         [linked a_tail 2..4s]
    let link = LinkId::new();
    let v_head = Clip::new(
        aid,
        StreamIndex(0),
        Time::ZERO,
        Time::from_secs_f64(1.0),
        Time::from_secs_f64(2.0),
    );
    let v_head_id = v_head.id;
    let mut v_tail = Clip::new(
        aid,
        StreamIndex(0),
        Time::from_secs_f64(2.0),
        Time::ZERO,
        Time::from_secs_f64(2.0),
    );
    v_tail.link = Some(link);
    let v_tail_id = v_tail.id;
    let mut a_tail = Clip::new(
        aid,
        StreamIndex(1),
        Time::from_secs_f64(2.0),
        Time::ZERO,
        Time::from_secs_f64(2.0),
    );
    a_tail.link = Some(link);
    let a_tail_id = a_tail.id;

    hist.execute(
        &mut proj,
        Box::new(AddClips::new(vec![
            (v1, v_head),
            (v1, v_tail),
            (a1, a_tail),
        ])),
    )
    .unwrap();

    // 1. Shortening unlinked v_head by -0.5s must pull BOTH v_tail AND linked a_tail to 1.5s.
    let before_pull = proj.clone();
    hist.execute(
        &mut proj,
        Box::new(RippleTrim::new(
            v_head_id,
            TrimEdge::Right,
            Time::from_secs_f64(-0.5),
            false,
        )),
    )
    .unwrap();
    let vt = proj.timeline.find_clip(v_tail_id).unwrap().1.timeline_start;
    let at = proj.timeline.find_clip(a_tail_id).unwrap().1.timeline_start;
    assert_eq!(vt, Time::from_secs_f64(1.5));
    assert_eq!(
        at,
        Time::from_secs_f64(1.5),
        "linked audio clip must stay synced on ripple trim pull-left"
    );
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_pull);

    // 2. Lengthening unlinked v_head by +1.0s must push BOTH v_tail AND linked a_tail to 3.0s.
    hist.execute(
        &mut proj,
        Box::new(RippleTrim::new(
            v_head_id,
            TrimEdge::Right,
            Time::from_secs_f64(1.0),
            false,
        )),
    )
    .unwrap();
    let vt2 = proj.timeline.find_clip(v_tail_id).unwrap().1.timeline_start;
    let at2 = proj.timeline.find_clip(a_tail_id).unwrap().1.timeline_start;
    assert_eq!(vt2, Time::from_secs_f64(3.0));
    assert_eq!(
        at2,
        Time::from_secs_f64(3.0),
        "linked audio clip must stay synced on ripple trim push-right"
    );

    // 3. Locking A1 must block linked RippleTrim on V1 instead of silently desyncing A1.
    hist.execute(
        &mut proj,
        Box::new(SetTrackFlags::new(a1, None, Some(true), None)),
    )
    .unwrap();
    let err = hist
        .execute(
            &mut proj,
            Box::new(RippleTrim::new(
                v_head_id,
                TrimEdge::Right,
                Time::from_secs_f64(-0.5),
                false,
            )),
        )
        .unwrap_err();
    assert!(matches!(err, EditError::TrackLocked(id) if id == a1));
    hist.execute(
        &mut proj,
        Box::new(SetTrackFlags::new(a1, None, Some(false), None)),
    )
    .unwrap();

    // 4. RemoveTrack::revert must preserve exact marker ordering without mixing coordinate spaces.
    let mut add_v2 = AddTrack::new(TrackKind::Video, "V2");
    add_v2.apply(&mut proj).unwrap();
    let v2 = add_v2.created_id.unwrap();
    let v2_clip = Clip::new(
        aid,
        StreamIndex(0),
        Time::from_secs_f64(5.0),
        Time::ZERO,
        Time::from_secs_f64(2.0),
    );
    let v2_clip_id = v2_clip.id;
    hist.execute(&mut proj, Box::new(AddClips::new(vec![(v2, v2_clip)])))
        .unwrap();
    hist.execute(
        &mut proj,
        Box::new(AddMarker::new(Marker::timeline(
            Time::from_secs_f64(1.0),
            "TL1",
            MarkerColor::Yellow,
        ))),
    )
    .unwrap();
    // Clip marker has raw source time 0.2s (< 1.0s) but timeline time 5.2s (> 1.0s).
    hist.execute(
        &mut proj,
        Box::new(AddMarker::new(Marker::on_clip(
            v2_clip_id,
            Time::from_secs_f64(0.2),
            "ClipM",
            MarkerColor::Cyan,
        ))),
    )
    .unwrap();
    let markers_before = proj.timeline.markers.clone();
    hist.execute(&mut proj, Box::new(RemoveTrack::new(v2)))
        .unwrap();
    assert_eq!(proj.timeline.markers.len(), 1);
    assert!(hist.undo(&mut proj));
    assert_eq!(
        proj.timeline.markers, markers_before,
        "RemoveTrack::revert must restore exact marker list without mixing raw clip/timeline times"
    );

    // 5. Command::is_clip_props_only distinguishes SetClipProps without fragile string matching.
    let props_cmd = SetClipProps::new(
        v_head_id,
        ClipPropsSnapshot {
            transform: Transform::default(),
            opacity: 0.8,
            audio: ClipAudio::default(),
            color_adjust: (0.1, 1.1, 1.0),
        },
        None,
    );
    assert!(props_cmd.is_clip_props_only());
    assert!(!RemoveTrack::new(v2).is_clip_props_only());
}

#[test]
fn v033_keyframe_interpolation_easing_and_split() {
    let mut track = KeyframeTrack::default();
    assert!(track.is_empty());
    assert!((track.sample(Time::ZERO, 42.0) - 42.0).abs() < 1e-6);

    let t0 = Time::from_secs_f64(0.0);
    let t1 = Time::from_secs_f64(1.0);
    let t2 = Time::from_secs_f64(2.0);
    let t3 = Time::from_secs_f64(3.0);
    let t4 = Time::from_secs_f64(4.0);
    let t5 = Time::from_secs_f64(5.0);

    // Insert out of order to verify sorted storage and <= 1 tick replacement.
    track.set(t2, 20.0, Easing::EaseOut);
    track.set(t0, 0.0, Easing::Linear);
    track.set(t1, 10.0, Easing::EaseIn);
    track.set(t1 + Time::from_ticks(1), 10.0, Easing::EaseIn);
    assert_eq!(track.keys.len(), 3);
    track.set(t3, 30.0, Easing::EaseInOut);
    track.set(t4, 40.0, Easing::Hold);
    track.set(t5, 50.0, Easing::Linear);

    // Clamping outside keyframe bounds
    assert!((track.sample(Time::from_secs_f64(-1.0), 99.0) - 0.0).abs() < 1e-6);
    assert!((track.sample(Time::from_secs_f64(10.0), 99.0) - 50.0).abs() < 1e-6);

    // Linear: midpoint between 0 and 10 = 5.0
    assert!((track.sample(Time::from_secs_f64(0.5), 0.0) - 5.0).abs() < 1e-5);
    // EaseIn (t^2): at t=0.5 -> u=0.25 -> 10 + 10*0.25 = 12.5
    assert!((track.sample(Time::from_secs_f64(1.5), 0.0) - 12.5).abs() < 1e-5);
    // EaseOut (1-(1-t)^2): at t=0.5 -> u=0.75 -> 20 + 10*0.75 = 27.5
    assert!((track.sample(Time::from_secs_f64(2.5), 0.0) - 27.5).abs() < 1e-5);
    // EaseInOut (t^2*(3-2t)): at t=0.25 -> u=0.15625 -> 30 + 10*0.15625 = 31.5625
    assert!((track.sample(Time::from_secs_f64(3.25), 0.0) - 31.5625).abs() < 1e-5);
    // Hold: stays at 40.0 until t5
    assert!((track.sample(Time::from_secs_f64(4.9), 0.0) - 40.0).abs() < 1e-5);

    // Navigation helpers
    assert_eq!(track.nearest_prev(t0), None);
    assert_eq!(track.nearest_prev(t2), Some(t1 + Time::from_ticks(1)));
    assert_eq!(track.nearest_next(t2), Some(t3));
    assert_eq!(track.nearest_next(t5), None);

    // ClipKeyframes all_times and split_at
    let mut kf = ClipKeyframes::default();
    kf.track_mut(KeyframeParam::PosX)
        .set(t1, 0.2, Easing::Linear);
    kf.track_mut(KeyframeParam::Opacity)
        .set(t1, 0.5, Easing::Linear);
    kf.track_mut(KeyframeParam::Opacity)
        .set(t3, 1.0, Easing::Linear);
    assert_eq!(kf.all_times(), vec![t1, t3]);

    let (left, right) = kf.split_at(t2);
    assert_eq!(left.pos_x.keys.len(), 1);
    assert_eq!(left.opacity.keys.len(), 1);
    assert!(right.pos_x.is_empty());
    assert_eq!(right.opacity.keys.len(), 2);
    assert_eq!(right.opacity.keys[0].time, Time::ZERO);
    assert_eq!(right.opacity.keys[1].time, t3 - t2);
}

#[test]
fn v033_keyframe_commands_and_split_at_undo_redo() {
    let mut proj = Project::new("kf_cmd");
    let mut hist = History::new();
    let asset = sample_video_audio_asset("kf", 10.0);
    hist.execute(&mut proj, Box::new(ImportMedia::new(asset.clone())))
        .unwrap();
    let (vid, _, _) = setup_linked_pair(&mut proj, &mut hist, &asset, 0.0, 0.0, 4.0);

    let t0 = Time::from_secs_f64(0.0);
    let t1 = Time::from_secs_f64(1.0);
    let t3 = Time::from_secs_f64(3.0);

    // SetKeyframe undo/redo
    let before = proj.clone();
    hist.execute(
        &mut proj,
        Box::new(SetKeyframe::new(
            vid,
            KeyframeParam::Opacity,
            t0,
            0.0,
            Easing::Linear,
        )),
    )
    .unwrap();
    hist.execute(
        &mut proj,
        Box::new(SetKeyframe::new(
            vid,
            KeyframeParam::Opacity,
            t1,
            1.0,
            Easing::Linear,
        )),
    )
    .unwrap();
    hist.execute(
        &mut proj,
        Box::new(SetKeyframe::new(
            vid,
            KeyframeParam::VolumeDb,
            t3,
            -6.0,
            Easing::Hold,
        )),
    )
    .unwrap();

    let clip = proj.timeline.find_clip(vid).unwrap().1;
    assert!((clip.eval_opacity(Time::from_secs_f64(0.5)) - 0.5).abs() < 1e-5);
    assert!((clip.eval_gain_db(t3) - (-6.0)).abs() < 1e-5);

    // RemoveKeyframe undo/redo
    let before_rm = proj.clone();
    hist.execute(
        &mut proj,
        Box::new(RemoveKeyframe::new(vid, KeyframeParam::Opacity, t0)),
    )
    .unwrap();
    assert_eq!(
        proj.timeline
            .find_clip(vid)
            .unwrap()
            .1
            .keyframes
            .opacity
            .keys
            .len(),
        1
    );
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_rm);
    assert!(hist.redo(&mut proj).unwrap());
    assert!(hist.undo(&mut proj));

    // ClearKeyframes undo/redo
    let before_clear = proj.clone();
    hist.execute(
        &mut proj,
        Box::new(ClearKeyframes::new(vid, KeyframeParam::Opacity)),
    )
    .unwrap();
    assert!(
        proj.timeline
            .find_clip(vid)
            .unwrap()
            .1
            .keyframes
            .opacity
            .is_empty()
    );
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_clear);

    // SplitAt distributes keyframes across left and right halves
    hist.execute(
        &mut proj,
        Box::new(SplitAt::new(vid, Time::from_secs_f64(2.0), true)),
    )
    .unwrap();
    let v1_clips = &proj.timeline.video_tracks[0].clips;
    assert_eq!(v1_clips.len(), 2);
    assert_eq!(v1_clips[0].keyframes.opacity.keys.len(), 2);
    assert!(v1_clips[0].keyframes.volume_db.is_empty());
    assert!(v1_clips[1].keyframes.opacity.is_empty());
    assert_eq!(v1_clips[1].keyframes.volume_db.keys.len(), 1);
    assert_eq!(
        v1_clips[1].keyframes.volume_db.keys[0].time,
        Time::from_secs_f64(1.0)
    );
    assert!(hist.undo(&mut proj));
    assert!(hist.undo(&mut proj));
    assert!(hist.undo(&mut proj));
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before);
}

#[test]
fn v033_clip_effects_params_and_command_undo_redo() {
    let mut proj = Project::new("effects");
    let mut hist = History::new();
    let asset = sample_video_audio_asset("fx", 5.0);
    hist.execute(&mut proj, Box::new(ImportMedia::new(asset.clone())))
        .unwrap();
    let (vid, _, _) = setup_linked_pair(&mut proj, &mut hist, &asset, 0.0, 0.0, 3.0);

    // Set ColorAdjust first to ensure SetClipEffects preserves it
    hist.execute(
        &mut proj,
        Box::new(SetClipProps::new(
            vid,
            ClipPropsSnapshot {
                transform: Transform::default(),
                opacity: 1.0,
                audio: ClipAudio::default(),
                color_adjust: (0.15, 1.2, 0.9),
            },
            None,
        )),
    )
    .unwrap();

    assert!(
        proj.timeline
            .find_clip(vid)
            .unwrap()
            .1
            .effects_params()
            .is_default()
    );

    let custom = ClipEffectsParams {
        vignette: 0.45,
        temperature: -0.2,
        tint: 0.1,
        chroma_key_enabled: true,
        chroma_key_rgb: [0.0, 0.9, 0.1],
        chroma_key_similarity: 0.3,
        chroma_key_smoothness: 0.12,
        ..ClipEffectsParams::default()
    };
    assert!(!custom.is_default());

    let before = proj.clone();
    hist.execute(&mut proj, Box::new(SetClipEffects::new(vid, custom)))
        .unwrap();
    let after = proj.clone();

    let clip = proj.timeline.find_clip(vid).unwrap().1;
    assert_eq!(clip.effects_params(), custom);
    assert_eq!(clip.color_adjust(), (0.15, 1.2, 0.9));
    assert!(proj.validate().is_ok());

    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before);
    assert!(hist.redo(&mut proj).unwrap());
    assert_eq!(proj, after);
}

#[test]
fn v033_captions_srt_vtt_and_commands_undo_redo() {
    let srt_src = "\u{feff}1\r\n00:00:01,250 --> 00:00:03,500\r\nHello world\r\nSecond line\r\n\r\n2\r\n00:00:04,000 --> 00:00:06,750\r\nCaption two\r\n";
    let parsed_srt = parse_srt(srt_src);
    assert_eq!(parsed_srt.len(), 2);
    assert_eq!(parsed_srt[0].start, Time::from_millis(1_250));
    assert_eq!(parsed_srt[0].end, Time::from_millis(3_500));
    assert_eq!(parsed_srt[0].text, "Hello world\nSecond line");
    assert_eq!(parsed_srt[1].start, Time::from_millis(4_000));
    assert_eq!(parsed_srt[1].end, Time::from_millis(6_750));
    assert_eq!(parsed_srt[1].text, "Caption two");

    let srt_out = format_srt(&parsed_srt);
    let reparsed_srt = parse_srt(&srt_out);
    assert_eq!(reparsed_srt.len(), 2);
    assert_eq!(reparsed_srt[0].start, parsed_srt[0].start);
    assert_eq!(reparsed_srt[0].end, parsed_srt[0].end);
    assert_eq!(reparsed_srt[0].text, parsed_srt[0].text);

    let vtt_out = format_vtt(&parsed_srt);
    assert!(vtt_out.starts_with("WEBVTT\n"));
    let parsed_vtt = parse_vtt(&vtt_out);
    assert_eq!(parsed_vtt.len(), 2);
    assert_eq!(parsed_vtt[1].start, Time::from_millis(4_000));
    assert_eq!(parsed_vtt[1].end, Time::from_millis(6_750));
    assert_eq!(parsed_vtt[1].text, "Caption two");

    // WebVTT with MM:SS.mmm and cue settings
    let vtt_short = "WEBVTT\n\nNOTE comment\n\n00:01.500 --> 00:02.750 align:start\nShort cue\n";
    let parsed_short = parse_vtt(vtt_short);
    assert_eq!(parsed_short.len(), 1);
    assert_eq!(parsed_short[0].start, Time::from_millis(1_500));
    assert_eq!(parsed_short[0].end, Time::from_millis(2_750));
    assert_eq!(parsed_short[0].text, "Short cue");

    // ReplaceCaptions / AddCaption / UpdateCaption / RemoveCaption undo/redo
    let mut proj = Project::new("caps");
    let mut hist = History::new();
    let before = proj.clone();
    hist.execute(
        &mut proj,
        Box::new(ReplaceCaptions::new(parsed_srt.clone())),
    )
    .unwrap();
    let after_replace = proj.clone();

    assert_eq!(
        proj.timeline
            .caption_at(Time::from_millis(2_000))
            .map(|c| c.text.as_str()),
        Some("Hello world\nSecond line")
    );
    assert!(proj.timeline.caption_at(Time::from_millis(3_600)).is_none());

    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before);
    assert!(hist.redo(&mut proj).unwrap());
    assert_eq!(proj, after_replace);

    let extra = CaptionCue::new(Time::from_millis(7_000), Time::from_millis(8_500), "Extra");
    let extra_id = extra.id;
    hist.execute(&mut proj, Box::new(AddCaption::new(extra)))
        .unwrap();
    assert_eq!(proj.timeline.captions.len(), 3);

    hist.execute(
        &mut proj,
        Box::new(UpdateCaption::new(
            extra_id,
            Time::from_millis(7_500),
            Time::from_millis(9_000),
            "Updated".into(),
        )),
    )
    .unwrap();
    assert_eq!(
        proj.timeline
            .caption_at(Time::from_millis(8_000))
            .map(|c| c.text.as_str()),
        Some("Updated")
    );

    hist.execute(&mut proj, Box::new(RemoveCaption::new(extra_id)))
        .unwrap();
    assert_eq!(proj.timeline.captions.len(), 2);
    assert!(hist.undo(&mut proj));
    assert_eq!(proj.timeline.captions.len(), 3);
    assert!(hist.undo(&mut proj));
    assert_eq!(
        proj.timeline
            .caption_at(Time::from_millis(7_200))
            .map(|c| c.text.as_str()),
        Some("Extra")
    );
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, after_replace);
}

#[test]
fn v034_keyframe_edge_cases_left_trim_and_captions_binary_search() {
    // 1. KeyframeTrack NaN/Inf protection, negative timestamp clamping, dt==0, Hold boundary
    let mut trk = KeyframeTrack::default();
    let t0 = Time::ZERO;
    let t1 = Time::from_secs_f64(1.0);
    let t2 = Time::from_secs_f64(2.0);
    let t3 = Time::from_secs_f64(3.0);

    // Non-finite values are ignored
    trk.set(t1, f32::NAN, Easing::Linear);
    trk.set(t1, f32::INFINITY, Easing::Linear);
    trk.set(t1, f32::NEG_INFINITY, Easing::Linear);
    assert!(trk.is_empty());
    assert_eq!(trk.sample(t0, f32::NAN), 0.0);

    // Negative timestamp clamps to Time::ZERO
    trk.set(Time::from_secs_f64(-2.0), 10.0, Easing::Hold);
    assert_eq!(trk.keys.len(), 1);
    assert_eq!(trk.keys[0].time, Time::ZERO);
    assert_eq!(trk.nearest_prev(Time::from_secs_f64(-1.0)), None);

    // Hold exact boundary at k2.time (both with and without a 3rd key)
    trk.set(t2, 20.0, Easing::Hold);
    trk.set(t3, 30.0, Easing::Linear);
    assert!((trk.sample(Time::from_secs_f64(1.999), 0.0) - 10.0).abs() < 1e-6);
    assert!((trk.sample(t2, 0.0) - 20.0).abs() < 1e-6);
    assert!((trk.sample(Time::from_secs_f64(2.5), 0.0) - 20.0).abs() < 1e-6);
    assert!((trk.sample(t3, 0.0) - 30.0).abs() < 1e-6);

    // Zero interval dt == 0 between deserialized duplicate timestamps produces no NaN
    let dup_trk = KeyframeTrack {
        keys: vec![
            Keyframe {
                time: t1,
                value: 5.0,
                easing: Easing::Linear,
            },
            Keyframe {
                time: t1,
                value: 15.0,
                easing: Easing::Linear,
            },
        ],
    };
    let s = dup_trk.sample(t1, 0.0);
    assert!(s.is_finite());
    assert!((s - 15.0).abs() < 1e-6);

    // split_at with negative time clamps to Time::ZERO
    let (l_neg, r_neg) = trk.split_at(Time::from_secs_f64(-1.0));
    assert!(l_neg.is_empty());
    assert_eq!(r_neg.keys, trk.keys);

    // remove with negative time clamps to Time::ZERO and removes key at Time::ZERO
    assert!(trk.remove(Time::from_secs_f64(-5.0)));
    assert_eq!(trk.keys.len(), 2);

    // 2. TrimClip(Left) and RippleTrim(Left) shift keyframes without negative timestamps + exact undo/redo
    let mut proj = Project::new("v034_trim_kf");
    let mut hist = History::new();
    let asset = sample_video_audio_asset("kf_trim", 10.0);
    hist.execute(&mut proj, Box::new(ImportMedia::new(asset.clone())))
        .unwrap();
    let (vid, _, _) = setup_linked_pair(&mut proj, &mut hist, &asset, 0.0, 2.0, 4.0);

    hist.execute(
        &mut proj,
        Box::new(SetKeyframe::new(
            vid,
            KeyframeParam::Opacity,
            t0,
            0.0,
            Easing::Linear,
        )),
    )
    .unwrap();
    hist.execute(
        &mut proj,
        Box::new(SetKeyframe::new(
            vid,
            KeyframeParam::Opacity,
            t2,
            1.0,
            Easing::Linear,
        )),
    )
    .unwrap();

    // Inward TrimClip(Left, +1.0s): boundary at 0s becomes 0.5, key at 2s shifts to 1s
    let before_trim = proj.clone();
    hist.execute(
        &mut proj,
        Box::new(TrimClip::new(vid, TrimEdge::Left, t1, false)),
    )
    .unwrap();
    let after_trim = proj.clone();
    {
        let clip = proj.timeline.find_clip(vid).unwrap().1;
        assert!(
            clip.keyframes
                .opacity
                .keys
                .iter()
                .all(|k| k.time >= Time::ZERO)
        );
        assert!((clip.eval_opacity(Time::ZERO) - 0.5).abs() < 1e-5);
        assert!((clip.eval_opacity(t1) - 1.0).abs() < 1e-5);
    }
    assert!(proj.validate().is_ok());
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_trim);
    assert!(hist.redo(&mut proj).unwrap());
    assert_eq!(proj, after_trim);

    // Outward RippleTrim(Left, -0.5s): keyframes shift forward by +0.5s
    let before_ripple = proj.clone();
    hist.execute(
        &mut proj,
        Box::new(RippleTrim::new(
            vid,
            TrimEdge::Left,
            Time::from_secs_f64(-0.5),
            false,
        )),
    )
    .unwrap();
    let after_ripple = proj.clone();
    {
        let clip = proj.timeline.find_clip(vid).unwrap().1;
        assert_eq!(
            clip.keyframes.opacity.keys[0].time,
            Time::from_secs_f64(0.5)
        );
        assert_eq!(
            clip.keyframes.opacity.keys[1].time,
            Time::from_secs_f64(1.5)
        );
    }
    assert!(proj.validate().is_ok());
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_ripple);
    assert!(hist.redo(&mut proj).unwrap());
    assert_eq!(proj, after_ripple);

    // 3. WebVTT NOTE block containing `-->`, bad cues `start >= end`, unsorted order
    let tricky_vtt = "\u{feff}WEBVTT\r\n\r\nNOTE\r\n00:00.000 --> 00:05.000\r\nCommented out cue\r\n\r\nSTYLE\r\n::cue { color: white; }\r\n\r\n00:04.000 --> 00:06.000\r\nSecond\r\n\r\n00:03.000 --> 00:03.000\r\nZero length\r\n\r\n00:05.000 --> 00:02.000\r\nReversed\r\n\r\n00:01.000 --> 00:05.000\r\nFirst long\r\n\r\n00:02.000 --> 00:03.000\r\nOverlap short\r\n";
    let cues = parse_vtt(tricky_vtt);
    assert_eq!(cues.len(), 3);
    assert_eq!(cues[0].text, "First long");
    assert_eq!(cues[1].text, "Overlap short");
    assert_eq!(cues[2].text, "Second");

    // 4. Timeline::caption_at O(log N) lookup including overlapping cues and boundaries
    hist.execute(&mut proj, Box::new(ReplaceCaptions::new(cues)))
        .unwrap();
    assert!(proj.timeline.caption_at(Time::from_millis(999)).is_none());
    assert_eq!(
        proj.timeline
            .caption_at(Time::from_millis(1_000))
            .map(|c| c.text.as_str()),
        Some("First long")
    );
    assert_eq!(
        proj.timeline
            .caption_at(Time::from_millis(3_500))
            .map(|c| c.text.as_str()),
        Some("First long")
    );
    assert_eq!(
        proj.timeline
            .caption_at(Time::from_millis(4_500))
            .map(|c| c.text.as_str()),
        Some("Second")
    );
    assert!(proj.timeline.caption_at(Time::from_millis(6_000)).is_none());
}

#[test]
fn v060_blend_modes_color_presets_and_extended_effects() {
    assert_eq!(BlendMode::ALL.len(), 7);
    for (idx, mode) in BlendMode::ALL.into_iter().enumerate() {
        assert_eq!(mode.to_u32(), idx as u32);
        assert!(!mode.name().is_empty());
    }

    assert_eq!(ColorPreset::ALL.len(), 10);
    let (none_adj, none_fx) = ColorPreset::None.to_grade();
    assert_eq!(none_adj, (0.0, 1.0, 1.0));
    assert!(none_fx.is_default());
    for preset in ColorPreset::ALL {
        assert!(!preset.name().is_empty());
        let ((b, c, s), fx) = preset.to_grade();
        assert!(b.is_finite() && c.is_finite() && s.is_finite());
        assert!(fx.temperature.is_finite() && fx.tint.is_finite() && fx.vignette.is_finite());
        assert!(fx.lift.iter().all(|v| v.is_finite()));
        assert!(fx.gamma.iter().all(|v| v.is_finite()));
        assert!(fx.gain.iter().all(|v| v.is_finite()));
        if preset != ColorPreset::None {
            assert!(!fx.is_default() || (b, c, s) != (0.0, 1.0, 1.0));
        }
    }

    let mut proj = Project::new("v060_fx");
    let mut hist = History::new();
    let asset = sample_video_audio_asset("fx_clip", 10.0);
    hist.execute(&mut proj, Box::new(ImportMedia::new(asset.clone())))
        .unwrap();
    let (vid, _, _) = setup_linked_pair(&mut proj, &mut hist, &asset, 0.0, 0.0, 5.0);
    let v1 = proj.timeline.video_tracks[0].id;

    // Seed ColorAdjust and Audio DSP first; SetClipEffects must preserve both
    hist.execute(
        &mut proj,
        Box::new(SetClipProps::new(
            vid,
            ClipPropsSnapshot {
                transform: Transform::default(),
                opacity: 1.0,
                audio: ClipAudio::default(),
                color_adjust: (0.1, 1.15, 0.95),
            },
            None,
        )),
    )
    .unwrap();

    let dsp = ClipAudioDsp {
        low_db: 3.0,
        mid_db: -1.5,
        high_db: 2.0,
        gate_threshold_db: -42.0,
        comp_threshold_db: -18.0,
        comp_ratio: 4.0,
        fade_in: Time::from_millis(250),
        fade_out: Time::from_millis(500),
    };
    assert!(dsp.has_eq() && dsp.has_dynamics() && dsp.has_fades() && !dsp.is_default());
    let before_dsp = proj.clone();
    hist.execute(&mut proj, Box::new(SetClipAudioDsp::new(v1, vid, dsp)))
        .unwrap();
    let after_dsp = proj.clone();
    assert_eq!(proj.timeline.find_clip(vid).unwrap().1.audio_dsp(), dsp);
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_dsp);
    assert!(hist.redo(&mut proj).unwrap());
    assert_eq!(proj, after_dsp);

    let full_fx = ClipEffectsParams {
        vignette: 0.3,
        temperature: 0.2,
        tint: -0.1,
        chroma_key_enabled: true,
        chroma_key_rgb: [0.0, 1.0, 0.0],
        chroma_key_similarity: 0.25,
        chroma_key_smoothness: 0.1,
        crop_left: 0.05,
        crop_right: 0.05,
        crop_top: 0.1,
        crop_bottom: 0.1,
        flip_h: true,
        flip_v: false,
        hue_shift_deg: 24.0,
        blur_radius: 4.5,
        sharpen_amount: 0.6,
        lift: [-0.05, 0.0, 0.05],
        gamma: [1.05, 1.0, 0.95],
        gain: [1.1, 1.0, 0.9],
        blend_mode: BlendMode::Overlay,
    };
    assert!(full_fx.has_crop());
    assert!(!full_fx.is_default());

    let before_fx = proj.clone();
    hist.execute(&mut proj, Box::new(SetClipEffects::new(vid, full_fx)))
        .unwrap();
    let after_fx = proj.clone();

    let clip = proj.timeline.find_clip(vid).unwrap().1;
    assert_eq!(clip.effects_params(), full_fx);
    assert_eq!(clip.color_adjust(), (0.1, 1.15, 0.95));
    assert_eq!(clip.audio_dsp(), dsp);
    assert!(proj.validate().is_ok());

    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_fx);
    assert!(hist.redo(&mut proj).unwrap());
    assert_eq!(proj, after_fx);

    // PasteClipAttributes selective copy + undo/redo
    let (vid2, _, _) = setup_linked_pair(&mut proj, &mut hist, &asset, 5.0, 0.0, 4.0);
    let clipboard = ClipAttributesClipboard::from_clip(proj.timeline.find_clip(vid).unwrap().1);
    let before_paste = proj.clone();
    hist.execute(
        &mut proj,
        Box::new(PasteClipAttributes::new(
            vec![(v1, vid2)],
            clipboard,
            false,
            true,
            false,
            true,
        )),
    )
    .unwrap();
    let after_paste = proj.clone();
    let c2 = proj.timeline.find_clip(vid2).unwrap().1;
    assert_eq!(c2.effects_params(), full_fx);
    assert_eq!(c2.color_adjust(), (0.1, 1.15, 0.95));
    assert_eq!(c2.audio_dsp(), dsp);
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_paste);
    assert!(hist.redo(&mut proj).unwrap());
    assert_eq!(proj, after_paste);
}

#[test]
fn v060_transitions_titles_freeze_frame_settings_history_ass_and_chapters() {
    assert_eq!(TransitionKind::ALL.len(), 8);
    for (idx, kind) in TransitionKind::ALL.into_iter().enumerate() {
        assert_eq!(kind.to_u32(), idx as u32);
        assert!(!kind.name().is_empty());
    }

    assert_eq!(AspectPreset::ALL.len(), 6);
    assert_eq!(AspectPreset::Landscape1080p.dimensions(), (1920, 1080));
    assert_eq!(AspectPreset::Landscape4K.dimensions(), (3840, 2160));
    assert_eq!(AspectPreset::VerticalShorts.dimensions(), (1080, 1920));
    assert_eq!(AspectPreset::Square1080.dimensions(), (1080, 1080));
    assert_eq!(AspectPreset::Classic4x3.dimensions(), (1440, 1080));
    assert_eq!(AspectPreset::Ultrawide21x9.dimensions(), (2560, 1080));

    let mut proj = Project::new("v060_suite");
    let mut hist = History::new();
    let asset = sample_video_audio_asset("main", 10.0);
    hist.execute(&mut proj, Box::new(ImportMedia::new(asset.clone())))
        .unwrap();
    let v1 = proj.timeline.video_tracks[0].id;

    let c1 = Clip::new(
        asset.id,
        StreamIndex(0),
        Time::ZERO,
        Time::from_secs_f64(1.0),
        Time::from_secs_f64(3.0),
    );
    let c2 = Clip::new(
        asset.id,
        StreamIndex(0),
        Time::from_secs_f64(3.0),
        Time::from_secs_f64(2.0),
        Time::from_secs_f64(3.0),
    );
    let c1_id = c1.id;
    let c2_id = c2.id;
    hist.execute(&mut proj, Box::new(AddClips::new(vec![(v1, c1), (v1, c2)])))
        .unwrap();

    // Transition + SetTransitionKind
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
    let tr_id = proj.timeline.video_tracks[0].transitions[0].id;
    let before_kind = proj.clone();
    hist.execute(
        &mut proj,
        Box::new(SetTransitionKind::new(v1, tr_id, TransitionKind::ZoomIn)),
    )
    .unwrap();
    let after_kind = proj.clone();
    assert_eq!(
        proj.timeline.video_tracks[0].transitions[0].kind,
        TransitionKind::ZoomIn
    );
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_kind);
    assert!(hist.redo(&mut proj).unwrap());
    assert_eq!(proj, after_kind);

    // Titles: TitlePreset + AddTitle / UpdateTitle / RemoveTitle + titles_at
    assert_eq!(TitlePreset::ALL.len(), 4);
    assert_eq!(TitleAlign::ALL.len(), 3);
    assert_eq!(TitleAnimation::ALL.len(), 4);
    let mut title = TitlePreset::LowerThird.build(
        Time::from_secs_f64(1.0),
        Time::from_secs_f64(2.5),
        "Intro Title",
    );
    let title_id = title.id;
    assert_eq!(title.end(), Time::from_secs_f64(3.5));
    assert!(title.is_active_at(Time::from_secs_f64(2.0)));
    assert!(!title.is_active_at(Time::from_secs_f64(3.5)));

    let before_title = proj.clone();
    hist.execute(&mut proj, Box::new(AddTitle::new(title.clone())))
        .unwrap();
    assert_eq!(proj.timeline.titles_at(Time::from_secs_f64(2.0)).len(), 1);
    assert!(proj.timeline.titles_at(Time::from_secs_f64(4.0)).is_empty());

    title.text = "Updated Title".into();
    title.animation = TitleAnimation::Typewriter;
    hist.execute(&mut proj, Box::new(UpdateTitle::new(title.clone())))
        .unwrap();
    assert_eq!(proj.timeline.titles[0].text, "Updated Title");

    hist.execute(&mut proj, Box::new(RemoveTitle::new(title_id)))
        .unwrap();
    assert!(proj.timeline.titles.is_empty());
    assert!(hist.undo(&mut proj));
    assert_eq!(proj.timeline.titles.len(), 1);
    assert!(hist.undo(&mut proj));
    assert_eq!(proj.timeline.titles[0].text, "Intro Title");
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_title);

    // InsertFreezeFrame + shift subsequent clips + exact undo/redo
    let before_freeze = proj.clone();
    hist.execute(
        &mut proj,
        Box::new(InsertFreezeFrame::new(
            v1,
            c1_id,
            Time::from_secs_f64(1.5),
            Time::from_secs_f64(2.0),
        )),
    )
    .unwrap();
    let after_freeze = proj.clone();
    assert!(proj.validate().is_ok());
    assert_eq!(proj.timeline.video_tracks[0].clips.len(), 4);
    assert_eq!(
        proj.timeline.video_tracks[0].clips[1].timeline_start,
        Time::from_secs_f64(1.5)
    );
    assert_eq!(
        proj.timeline.video_tracks[0].clips[1].duration,
        Time::from_secs_f64(2.0)
    );
    assert_eq!(
        proj.timeline.video_tracks[0].clips[2].timeline_start,
        Time::from_secs_f64(3.5)
    );
    assert_eq!(
        proj.timeline.video_tracks[0].clips[3].timeline_start,
        Time::from_secs_f64(5.0)
    );
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_freeze);
    assert!(hist.redo(&mut proj).unwrap());
    assert_eq!(proj, after_freeze);

    // SetSequenceSettings + undo/redo
    let (w, h) = AspectPreset::VerticalShorts.dimensions();
    let new_settings = SequenceSettings {
        width: w,
        height: h,
        fps: Rational::fps(60, 1),
        sample_rate: 48_000,
    };
    let before_settings = proj.clone();
    hist.execute(
        &mut proj,
        Box::new(SetSequenceSettings::new(new_settings.clone())),
    )
    .unwrap();
    assert_eq!(proj.settings, new_settings);
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_settings);

    // History::undo_labels / redo_labels
    let undo_labels = hist.undo_labels();
    let redo_labels = hist.redo_labels();
    assert_eq!(undo_labels.first().copied(), hist.undo_label());
    assert_eq!(redo_labels.first().copied(), hist.redo_label());
    assert_eq!(redo_labels, vec!["Change Sequence Settings"]);
    assert!(undo_labels.contains(&"Insert Freeze Frame"));

    // format_ass
    let cues = vec![
        CaptionCue::new(
            Time::from_millis(1_250),
            Time::from_millis(3_500),
            "Line 1\nLine 2",
        ),
        CaptionCue::new(
            Time::from_millis(3_661_000),
            Time::from_millis(3_665_500),
            "Hour cue",
        ),
    ];
    let ass = format_ass(&cues, 1920, 1080);
    assert!(ass.contains("[Script Info]"));
    assert!(ass.contains("ScriptType: v4.00+"));
    assert!(ass.contains("PlayResX: 1920"));
    assert!(ass.contains("PlayResY: 1080"));
    assert!(ass.contains("[V4+ Styles]"));
    assert!(ass.contains("[Events]"));
    assert!(ass.contains("Dialogue: 0,0:00:01.25,0:00:03.50,Default,,0,0,0,,Line 1\\NLine 2"));
    assert!(ass.contains("Dialogue: 0,1:01:01.00,1:01:05.50,Default,,0,0,0,,Hour cue"));

    // format_youtube_chapters
    proj.timeline.markers.push(Marker::timeline(
        Time::from_secs_f64(3723.0),
        "Outro",
        MarkerColor::Red,
    ));
    proj.timeline
        .markers
        .push(Marker::timeline(Time::ZERO, "Intro", MarkerColor::Cyan));
    proj.timeline.markers.push(Marker::timeline(
        Time::from_secs_f64(75.0),
        "Main Topic",
        MarkerColor::Green,
    ));
    let chapters = format_youtube_chapters(&proj.timeline);
    assert_eq!(chapters, "00:00 Intro\n01:15 Main Topic\n1:02:03 Outro");
}

#[test]
fn v061_edge_cases_freeze_frame_sanitization_ass_chapters_titles_and_settings() {
    let mut proj = Project::new("v061_edge_cases");
    let mut hist = History::new();
    let asset = sample_video_audio_asset("edge_src", 10.0);
    hist.execute(&mut proj, Box::new(ImportMedia::new(asset.clone())))
        .unwrap();
    let v1 = proj.timeline.video_tracks[0].id;

    // 1. InsertFreezeFrame boundary & error checks, speed != 1/1 rounding, markers, transitions, undo/redo
    let mut half_speed_clip = Clip::new(
        asset.id,
        StreamIndex(0),
        Time::ZERO,
        Time::from_secs_f64(9.0),
        Time::from_secs_f64(2.0),
    );
    half_speed_clip.speed = Rational::new(1, 2);
    let c1_id = half_speed_clip.id;

    let c2 = Clip::new(
        asset.id,
        StreamIndex(0),
        Time::from_secs_f64(2.0),
        Time::from_secs_f64(2.0),
        Time::from_secs_f64(3.0),
    );
    let c2_id = c2.id;
    hist.execute(
        &mut proj,
        Box::new(AddClips::new(vec![(v1, half_speed_clip), (v1, c2)])),
    )
    .unwrap();

    // Invalid split times at exact boundaries and non-positive hold duration
    assert!(matches!(
        hist.execute(
            &mut proj,
            Box::new(InsertFreezeFrame::new(
                v1,
                c1_id,
                Time::ZERO,
                Time::from_secs_f64(1.0),
            )),
        ),
        Err(EditError::InvalidSplitTime)
    ));
    assert!(matches!(
        hist.execute(
            &mut proj,
            Box::new(InsertFreezeFrame::new(
                v1,
                c1_id,
                Time::from_secs_f64(2.0),
                Time::from_secs_f64(1.0),
            )),
        ),
        Err(EditError::InvalidSplitTime)
    ));
    assert!(matches!(
        hist.execute(
            &mut proj,
            Box::new(InsertFreezeFrame::new(
                v1,
                c1_id,
                Time::from_secs_f64(1.0),
                Time::ZERO,
            )),
        ),
        Err(EditError::InvalidEdit(_))
    ));

    // Attach markers before & after split point on half-speed clip
    hist.execute(
        &mut proj,
        Box::new(AddMarker::new(Marker::on_clip(
            c1_id,
            Time::from_secs_f64(9.2),
            "Before Split",
            MarkerColor::Cyan,
        ))),
    )
    .unwrap();
    hist.execute(
        &mut proj,
        Box::new(AddMarker::new(Marker::on_clip(
            c1_id,
            Time::from_secs_f64(9.8),
            "After Split",
            MarkerColor::Yellow,
        ))),
    )
    .unwrap();

    // Odd-tick split on speed=1/2 clip ending at exact asset.duration (rounding edge case)
    let odd_split = Time::from_ticks(Time::from_secs_f64(1.0).ticks() + 1);
    let before_freeze_c1 = proj.clone();
    hist.execute(
        &mut proj,
        Box::new(InsertFreezeFrame::new(
            v1,
            c1_id,
            odd_split,
            Time::from_secs_f64(1.5),
        )),
    )
    .unwrap();
    let after_freeze_c1 = proj.clone();
    assert!(proj.validate().is_ok());
    assert_eq!(proj.timeline.video_tracks[0].clips.len(), 4);
    assert_eq!(
        proj.timeline.video_tracks[0].clips[3].timeline_start,
        Time::from_secs_f64(3.5)
    );
    let right_id = proj.timeline.video_tracks[0].clips[2].id;
    assert!(
        proj.timeline
            .markers
            .iter()
            .any(|m| m.label == "Before Split" && m.clip_id == Some(c1_id))
    );
    assert!(
        proj.timeline
            .markers
            .iter()
            .any(|m| m.label == "After Split" && m.clip_id == Some(right_id))
    );
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_freeze_c1);
    assert!(hist.redo(&mut proj).unwrap());
    assert_eq!(proj, after_freeze_c1);

    // Freeze frame on the last clip of the track (no trailing clips)
    let before_freeze_last = proj.clone();
    hist.execute(
        &mut proj,
        Box::new(InsertFreezeFrame::new(
            v1,
            c2_id,
            Time::from_secs_f64(5.0),
            Time::from_secs_f64(1.0),
        )),
    )
    .unwrap();
    let after_freeze_last = proj.clone();
    assert!(proj.validate().is_ok());
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_freeze_last);
    assert!(hist.redo(&mut proj).unwrap());
    assert_eq!(proj, after_freeze_last);

    // 2. NaN/Inf checks in ClipEffectsParams::is_default, ClipAudioDsp::is_default, SetClipEffects,
    //    SetClipAudioDsp, PasteClipAttributes + preservation & deterministic redo
    let nan_crop = ClipEffectsParams {
        crop_left: f32::NAN,
        ..ClipEffectsParams::default()
    };
    assert!(!nan_crop.is_default());
    let nan_chroma = ClipEffectsParams {
        chroma_key_similarity: f32::NAN,
        ..ClipEffectsParams::default()
    };
    assert!(!nan_chroma.is_default());
    let nan_dsp_check = ClipAudioDsp {
        low_db: f32::NAN,
        ..ClipAudioDsp::default()
    };
    assert!(!nan_dsp_check.is_default());

    hist.execute(
        &mut proj,
        Box::new(SetClipProps::new(
            c1_id,
            ClipPropsSnapshot {
                transform: Transform::default(),
                opacity: 1.0,
                audio: ClipAudio::default(),
                color_adjust: (0.15, 1.2, 0.9),
            },
            None,
        )),
    )
    .unwrap();

    let dirty_dsp = ClipAudioDsp {
        low_db: f32::NAN,
        mid_db: 99.0,
        high_db: f32::NEG_INFINITY,
        gate_threshold_db: -200.0,
        comp_threshold_db: 12.0,
        comp_ratio: f32::INFINITY,
        fade_in: Time::from_millis(-500),
        fade_out: Time::from_millis(300),
    };
    let before_dirty_dsp = proj.clone();
    hist.execute(
        &mut proj,
        Box::new(SetClipAudioDsp::new(v1, c1_id, dirty_dsp)),
    )
    .unwrap();
    let after_dirty_dsp = proj.clone();
    assert!(proj.validate().is_ok());
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_dirty_dsp);
    assert!(hist.redo(&mut proj).unwrap());
    assert_eq!(proj, after_dirty_dsp);

    let dirty_fx = ClipEffectsParams {
        vignette: f32::NAN,
        temperature: 5.0,
        tint: f32::NEG_INFINITY,
        crop_left: -1.0,
        crop_right: f32::INFINITY,
        blur_radius: 120.0,
        gamma: [f32::NAN, 0.0, 9.0],
        ..ClipEffectsParams::default()
    };
    let before_dirty_fx = proj.clone();
    hist.execute(&mut proj, Box::new(SetClipEffects::new(c1_id, dirty_fx)))
        .unwrap();
    let after_dirty_fx = proj.clone();
    assert!(proj.validate().is_ok());
    let c1_after = proj.timeline.find_clip(c1_id).unwrap().1;
    assert_eq!(c1_after.color_adjust(), (0.15, 1.2, 0.9));
    assert!(c1_after.audio_dsp().has_eq() && c1_after.audio_dsp().has_fades());
    assert!((c1_after.effects_params().temperature - 1.0).abs() < 1e-6);
    assert!((c1_after.effects_params().blur_radius - 64.0).abs() < 1e-6);
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_dirty_fx);
    assert!(hist.redo(&mut proj).unwrap());
    assert_eq!(proj, after_dirty_fx);

    // PasteClipAttributes with NaN/Inf in clipboard must sanitize & stay valid + deterministic redo
    let dirty_clipboard = ClipAttributesClipboard {
        transform: Transform {
            x: f32::NAN,
            y: f32::INFINITY,
            scale_x: 1.5,
            scale_y: f32::NEG_INFINITY,
            rotation_deg: 15.0,
        },
        opacity: f32::NAN,
        color_adjust: (f32::NAN, 1.3, f32::INFINITY),
        effects: dirty_fx,
        keyframes: ClipKeyframes::default(),
        audio: ClipAudio {
            gain_db: f32::NAN,
            pan: 4.0,
        },
        audio_dsp: dirty_dsp,
    };
    let before_paste = proj.clone();
    hist.execute(
        &mut proj,
        Box::new(PasteClipAttributes::new(
            vec![(v1, c2_id)],
            dirty_clipboard,
            true,
            true,
            true,
            true,
        )),
    )
    .unwrap();
    let after_paste = proj.clone();
    assert!(proj.validate().is_ok());
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_paste);
    assert!(hist.redo(&mut proj).unwrap());
    assert_eq!(proj, after_paste);

    // 3. format_ass: escaping \r\n, \r, \n, {, } and centiseconds rounding without .100
    let ass_cues = [CaptionCue::new(
        Time::from_millis(996),
        Time::from_millis(59_999),
        "Hello {music}\r\nLine 2\rLine 3",
    )];
    let ass = format_ass(&ass_cues, 1920, 1080);
    let dialogue_line = ass
        .lines()
        .find(|l| l.starts_with("Dialogue:"))
        .expect("missing ASS Dialogue line");
    assert!(dialogue_line.contains("0:00:01.00,0:01:00.00"));
    assert!(!dialogue_line.contains(".100"));
    assert!(!dialogue_line.contains('{'));
    assert!(!dialogue_line.contains('}'));
    assert!(dialogue_line.ends_with("Hello (music)\\NLine 2\\NLine 3"));

    // 4. format_youtube_chapters: empty, empty label, multiline label, clip_id.is_some()
    let empty_tl = Timeline::default();
    assert_eq!(format_youtube_chapters(&empty_tl), "");

    let mut ch_tl = Timeline {
        video_tracks: vec![Track::new("V1", TrackKind::Video)],
        ..Timeline::default()
    };
    let mut sped_clip = Clip::new(
        asset.id,
        StreamIndex(0),
        Time::from_secs_f64(10.0),
        Time::from_secs_f64(2.0),
        Time::from_secs_f64(4.0),
    );
    sped_clip.speed = Rational::new(2, 1);
    let sped_id = sped_clip.id;
    ch_tl.video_tracks[0].clips.push(sped_clip);
    // Clip marker at source 6.0s -> timeline 10.0 + (6.0 - 2.0) / 2 = 12.0s
    ch_tl.markers.push(Marker::on_clip(
        sped_id,
        Time::from_secs_f64(6.0),
        "Clip\nMarker",
        MarkerColor::Green,
    ));
    // Out-of-range clip marker (source 1.0s < source_in 2.0s) must be skipped
    ch_tl.markers.push(Marker::on_clip(
        sped_id,
        Time::from_secs_f64(1.0),
        "Trimmed Out",
        MarkerColor::Red,
    ));
    // Empty label falls back to "Chapter"
    ch_tl
        .markers
        .push(Marker::timeline(Time::ZERO, "   ", MarkerColor::Cyan));
    assert_eq!(
        format_youtube_chapters(&ch_tl),
        "00:00 Chapter\n00:12 Clip Marker"
    );

    // 5. AddTitle / UpdateTitle / RemoveTitle validation + deterministic undo/redo with equal starts
    let mut bad_title = TitlePreset::CenterTitle.build(Time::ZERO, Time::ZERO, "Zero dur");
    assert!(
        hist.execute(&mut proj, Box::new(AddTitle::new(bad_title.clone())))
            .is_err()
    );
    bad_title.duration = Time::from_secs_f64(1.0);
    bad_title.start = Time::from_secs_f64(-1.0);
    assert!(
        hist.execute(&mut proj, Box::new(AddTitle::new(bad_title.clone())))
            .is_err()
    );
    bad_title.start = Time::ZERO;
    bad_title.font_size = 0.0;
    assert!(
        hist.execute(&mut proj, Box::new(AddTitle::new(bad_title.clone())))
            .is_err()
    );
    bad_title.font_size = 32.0;
    bad_title.outline_px = -1.0;
    assert!(
        hist.execute(&mut proj, Box::new(AddTitle::new(bad_title.clone())))
            .is_err()
    );
    bad_title.outline_px = f32::NAN;
    assert!(
        hist.execute(&mut proj, Box::new(AddTitle::new(bad_title)))
            .is_err()
    );

    let t_a =
        TitlePreset::LowerThird.build(Time::from_secs_f64(1.0), Time::from_secs_f64(2.0), "A");
    let t_b = TitlePreset::CornerTag.build(Time::from_secs_f64(1.0), Time::from_secs_f64(2.0), "B");
    let t_a_id = t_a.id;
    hist.execute(&mut proj, Box::new(AddTitle::new(t_a.clone())))
        .unwrap();
    hist.execute(&mut proj, Box::new(AddTitle::new(t_b)))
        .unwrap();

    let before_update_tie = proj.clone();
    let mut t_a_moved = t_a;
    t_a_moved.start = Time::from_secs_f64(3.0);
    hist.execute(&mut proj, Box::new(UpdateTitle::new(t_a_moved)))
        .unwrap();
    let after_update_tie = proj.clone();
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_update_tie);
    assert!(hist.redo(&mut proj).unwrap());
    assert_eq!(proj, after_update_tie);
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_update_tie);

    let before_remove_tie = proj.clone();
    hist.execute(&mut proj, Box::new(RemoveTitle::new(t_a_id)))
        .unwrap();
    let after_remove_tie = proj.clone();
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_remove_tie);
    assert!(hist.redo(&mut proj).unwrap());
    assert_eq!(proj, after_remove_tie);

    // 6. SetSequenceSettings validation (width >= 16, height >= 16, fps > 0, sample_rate > 0)
    for bad_settings in [
        SequenceSettings {
            width: 15,
            height: 1080,
            fps: Rational::fps(30, 1),
            sample_rate: 48_000,
        },
        SequenceSettings {
            width: 1920,
            height: 15,
            fps: Rational::fps(30, 1),
            sample_rate: 48_000,
        },
        SequenceSettings {
            width: 1920,
            height: 1080,
            fps: Rational { num: 0, den: 1 },
            sample_rate: 48_000,
        },
        SequenceSettings {
            width: 1920,
            height: 1080,
            fps: Rational { num: 30, den: 0 },
            sample_rate: 48_000,
        },
        SequenceSettings {
            width: 1920,
            height: 1080,
            fps: Rational::fps(30, 1),
            sample_rate: 0,
        },
    ] {
        assert!(
            hist.execute(&mut proj, Box::new(SetSequenceSettings::new(bad_settings)))
                .is_err()
        );
    }

    let min_valid_settings = SequenceSettings {
        width: 16,
        height: 16,
        fps: Rational::fps(24, 1),
        sample_rate: 44_100,
    };
    let before_min = proj.clone();
    hist.execute(
        &mut proj,
        Box::new(SetSequenceSettings::new(min_valid_settings.clone())),
    )
    .unwrap();
    let after_min = proj.clone();
    assert_eq!(proj.settings, min_valid_settings);
    assert!(proj.validate().is_ok());
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_min);
    assert!(hist.redo(&mut proj).unwrap());
    assert_eq!(proj, after_min);
}

#[test]
fn remove_audio_only_keeps_video_and_undoes_cleanly() {
    let mut proj = Project::new("RemoveAudioTest");
    let mut hist = History::new();
    let v_id = proj.timeline.video_tracks[0].id;
    let a_id = proj.timeline.audio_tracks[0].id;

    let av_asset = MediaAsset {
        id: MediaId::new(),
        path: PathBuf::from("clip.mp4"),
        name: "clip.mp4".into(),
        duration: Time::from_secs_f64(10.0),
        video: Some(VideoStreamInfo {
            stream_index: StreamIndex(0),
            width: 1920,
            height: 1080,
            fps: Rational::fps(30, 1),
            is_vfr: false,
            color: ColorInfo::default(),
            rotation_deg: 0,
        }),
        audio: Some(AudioStreamInfo {
            stream_index: StreamIndex(1),
            sample_rate: 48_000,
            channels: 2,
        }),
        is_image: false,
    };
    let av_media_id = av_asset.id;
    hist.execute(&mut proj, Box::new(ImportMedia::new(av_asset)))
        .unwrap();

    let link = LinkId::new();
    let mut vclip = Clip::new(
        av_media_id,
        StreamIndex(0),
        Time::ZERO,
        Time::ZERO,
        Time::from_secs_f64(5.0),
    );
    vclip.link = Some(link);
    let vc_id = vclip.id;

    let mut aclip = Clip::new(
        av_media_id,
        StreamIndex(1),
        Time::ZERO,
        Time::ZERO,
        Time::from_secs_f64(5.0),
    );
    aclip.link = Some(link);
    let ac_id = aclip.id;

    hist.execute(
        &mut proj,
        Box::new(AddClips::new(vec![(v_id, vclip), (a_id, aclip)])),
    )
    .unwrap();
    let before = proj.clone();

    // Remove audio via video clip
    hist.execute(&mut proj, Box::new(RemoveAudioOnly::new(vc_id)))
        .unwrap();
    assert!(proj.timeline.find_clip(vc_id).is_some());
    assert!(proj.timeline.find_clip(ac_id).is_none());
    assert!(proj.timeline.find_clip(vc_id).unwrap().1.link.is_none());
    // Calling RemoveAudioOnly again when no audio exists returns Err
    assert!(
        hist.execute(&mut proj, Box::new(RemoveAudioOnly::new(vc_id)))
            .is_err()
    );

    // Undo restores audio clip and link
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before);

    // Removing directly via audio clip also keeps video intact
    hist.execute(&mut proj, Box::new(RemoveAudioOnly::new(ac_id)))
        .unwrap();
    assert!(proj.timeline.find_clip(vc_id).is_some());
    assert!(proj.timeline.find_clip(ac_id).is_none());
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before);
}

#[test]
fn replace_clip_audio_replaces_existing_and_attaches_when_missing() {
    let mut proj = Project::new("ReplaceAudioTest");
    let mut hist = History::new();
    let v_id = proj.timeline.video_tracks[0].id;
    let a_id = proj.timeline.audio_tracks[0].id;

    let video_asset = MediaAsset {
        id: MediaId::new(),
        path: PathBuf::from("video.mp4"),
        name: "video.mp4".into(),
        duration: Time::from_secs_f64(8.0),
        video: Some(VideoStreamInfo {
            stream_index: StreamIndex(0),
            width: 1920,
            height: 1080,
            fps: Rational::fps(30, 1),
            is_vfr: false,
            color: ColorInfo::default(),
            rotation_deg: 0,
        }),
        audio: Some(AudioStreamInfo {
            stream_index: StreamIndex(1),
            sample_rate: 48_000,
            channels: 2,
        }),
        is_image: false,
    };
    let music_asset = MediaAsset {
        id: MediaId::new(),
        path: PathBuf::from("music.wav"),
        name: "music.wav".into(),
        duration: Time::from_secs_f64(4.0),
        video: None,
        audio: Some(AudioStreamInfo {
            stream_index: StreamIndex(0),
            sample_rate: 48_000,
            channels: 2,
        }),
        is_image: false,
    };
    let v_media = video_asset.id;
    let m_media = music_asset.id;
    hist.execute(&mut proj, Box::new(ImportMedia::new(video_asset)))
        .unwrap();
    hist.execute(&mut proj, Box::new(ImportMedia::new(music_asset)))
        .unwrap();

    let link = LinkId::new();
    let mut vclip = Clip::new(
        v_media,
        StreamIndex(0),
        Time::from_secs_f64(1.0),
        Time::ZERO,
        Time::from_secs_f64(6.0),
    );
    vclip.link = Some(link);
    let vc_id = vclip.id;

    let mut aclip = Clip::new(
        v_media,
        StreamIndex(1),
        Time::from_secs_f64(1.0),
        Time::ZERO,
        Time::from_secs_f64(6.0),
    );
    aclip.link = Some(link);
    let ac_id = aclip.id;

    hist.execute(
        &mut proj,
        Box::new(AddClips::new(vec![(v_id, vclip), (a_id, aclip)])),
    )
    .unwrap();
    let before = proj.clone();

    // 1. Replace existing linked audio on video clip (music is 4s < 6s, so clamped to 4s)
    hist.execute(&mut proj, Box::new(ReplaceClipAudio::new(vc_id, m_media)))
        .unwrap();
    let (_, updated_a) = proj.timeline.find_clip(ac_id).unwrap();
    assert_eq!(updated_a.source, m_media);
    assert_eq!(updated_a.stream, StreamIndex(0));
    assert_eq!(updated_a.duration, Time::from_secs_f64(4.0));
    assert_eq!(updated_a.timeline_start, Time::from_secs_f64(1.0));

    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before);

    // 2. Remove audio completely, then attach new audio via ReplaceClipAudio
    hist.execute(&mut proj, Box::new(RemoveAudioOnly::new(vc_id)))
        .unwrap();
    assert!(proj.timeline.audio_tracks[0].clips.is_empty());

    let after_remove = proj.clone();
    hist.execute(&mut proj, Box::new(ReplaceClipAudio::new(vc_id, m_media)))
        .unwrap();
    assert_eq!(proj.timeline.audio_tracks[0].clips.len(), 1);
    let attached = &proj.timeline.audio_tracks[0].clips[0];
    assert_eq!(attached.source, m_media);
    assert_eq!(attached.timeline_start, Time::from_secs_f64(1.0));
    assert_eq!(
        attached.link,
        proj.timeline.find_clip(vc_id).unwrap().1.link
    );
    assert!(attached.link.is_some());

    assert!(hist.undo(&mut proj));
    assert_eq!(proj, after_remove);
}

#[test]
fn add_transition_auto_trim_creates_handles_and_undoes_cleanly() {
    let mut proj = Project::new("auto-trim-tr");
    let mut hist = History::new();
    let asset = sample_video_audio_asset("full", 2.0);
    hist.execute(&mut proj, Box::new(ImportMedia::new(asset.clone())))
        .unwrap();
    let v1 = proj.timeline.video_tracks[0].id;

    // Two full-length 2.0s clips with 0 handles + a trailing 1.0s clip to verify ripple shift.
    let c_a = Clip::new(
        asset.id,
        StreamIndex(0),
        Time::ZERO,
        Time::ZERO,
        Time::from_secs_f64(2.0),
    );
    let c_b = Clip::new(
        asset.id,
        StreamIndex(0),
        Time::from_secs_f64(2.0),
        Time::ZERO,
        Time::from_secs_f64(2.0),
    );
    let c_c = Clip::new(
        asset.id,
        StreamIndex(0),
        Time::from_secs_f64(4.0),
        Time::ZERO,
        Time::from_secs_f64(1.0),
    );
    let a_id = c_a.id;
    let b_id = c_b.id;
    hist.execute(
        &mut proj,
        Box::new(AddClips::new(vec![(v1, c_a), (v1, c_b), (v1, c_c)])),
    )
    .unwrap();

    // Standard AddTransition::new still fails when handles are missing.
    let err = hist
        .execute(
            &mut proj,
            Box::new(AddTransition::new(
                v1,
                a_id,
                b_id,
                TransitionKind::CrossDissolve,
                Time::from_secs_f64(0.5),
            )),
        )
        .unwrap_err();
    assert!(matches!(err, EditError::InsufficientHandles));

    let before = proj.clone();
    hist.execute(
        &mut proj,
        Box::new(AddTransition::new_auto_trim(
            v1,
            a_id,
            b_id,
            TransitionKind::CrossDissolve,
            Time::from_secs_f64(0.5),
        )),
    )
    .unwrap();
    let after = proj.clone();

    assert!(proj.validate().is_ok());
    let trk = &proj.timeline.video_tracks[0];
    assert_eq!(trk.transitions.len(), 1);
    assert_eq!(trk.transitions[0].duration, Time::from_secs_f64(0.5));
    assert_eq!(trk.transitions[0].kind, TransitionKind::CrossDissolve);

    // Left clip trimmed by 0.25s on right edge; right clip trimmed by 0.25s on left edge & flush.
    assert_eq!(trk.clips[0].timeline_start, Time::ZERO);
    assert_eq!(trk.clips[0].source_in, Time::ZERO);
    assert_eq!(trk.clips[0].duration, Time::from_secs_f64(1.75));

    assert_eq!(trk.clips[1].timeline_start, Time::from_secs_f64(1.75));
    assert_eq!(trk.clips[1].source_in, Time::from_secs_f64(0.25));
    assert_eq!(trk.clips[1].duration, Time::from_secs_f64(1.75));
    assert_eq!(trk.clips[0].timeline_end(), trk.clips[1].timeline_start);

    // Subsequent clip shifted left by 0.5s (need_left + need_right) to stay flush.
    assert_eq!(trk.clips[2].timeline_start, Time::from_secs_f64(3.5));
    assert_eq!(trk.clips[1].timeline_end(), trk.clips[2].timeline_start);

    // Undo and Redo restore exact pre/post state.
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before);
    assert!(proj.validate().is_ok());
    assert!(hist.redo(&mut proj).unwrap());
    assert_eq!(proj, after);
    assert!(proj.validate().is_ok());

    // Clips too short to keep >= 80ms each after creating an >= 80ms transition fail cleanly.
    let mut short_proj = Project::new("too-short");
    let mut short_hist = History::new();
    let tiny = sample_video_audio_asset("tiny", 0.10);
    short_hist
        .execute(&mut short_proj, Box::new(ImportMedia::new(tiny.clone())))
        .unwrap();
    let sv1 = short_proj.timeline.video_tracks[0].id;
    let sa = Clip::new(
        tiny.id,
        StreamIndex(0),
        Time::ZERO,
        Time::ZERO,
        Time::from_millis(100),
    );
    let sb = Clip::new(
        tiny.id,
        StreamIndex(0),
        Time::from_millis(100),
        Time::ZERO,
        Time::from_millis(100),
    );
    let sa_id = sa.id;
    let sb_id = sb.id;
    short_hist
        .execute(
            &mut short_proj,
            Box::new(AddClips::new(vec![(sv1, sa), (sv1, sb)])),
        )
        .unwrap();
    let short_err = short_hist
        .execute(
            &mut short_proj,
            Box::new(AddTransition::new_auto_trim(
                sv1,
                sa_id,
                sb_id,
                TransitionKind::CrossDissolve,
                Time::from_secs_f64(0.5),
            )),
        )
        .unwrap_err();
    assert!(matches!(short_err, EditError::InsufficientHandles));
}

#[test]
fn add_transition_auto_trim_keeps_existing_handles_untouched() {
    let mut proj = Project::new("auto-trim-existing");
    let mut hist = History::new();
    let asset = sample_video_audio_asset("long", 4.0);
    hist.execute(&mut proj, Box::new(ImportMedia::new(asset.clone())))
        .unwrap();
    let v1 = proj.timeline.video_tracks[0].id;

    // c_a has 2.0s tail handle, c_b has 1.0s head handle — plenty for a 0.5s transition.
    let c_a = Clip::new(
        asset.id,
        StreamIndex(0),
        Time::ZERO,
        Time::ZERO,
        Time::from_secs_f64(2.0),
    );
    let c_b = Clip::new(
        asset.id,
        StreamIndex(0),
        Time::from_secs_f64(2.0),
        Time::from_secs_f64(1.0),
        Time::from_secs_f64(2.0),
    );
    let a_id = c_a.id;
    let b_id = c_b.id;
    hist.execute(
        &mut proj,
        Box::new(AddClips::new(vec![(v1, c_a), (v1, c_b)])),
    )
    .unwrap();

    let before = proj.clone();
    hist.execute(
        &mut proj,
        Box::new(AddTransition::new_auto_trim(
            v1,
            a_id,
            b_id,
            TransitionKind::DipToBlack,
            Time::from_secs_f64(0.5),
        )),
    )
    .unwrap();
    let after = proj.clone();

    assert!(proj.validate().is_ok());
    let trk = &proj.timeline.video_tracks[0];
    assert_eq!(trk.transitions.len(), 1);
    assert_eq!(trk.transitions[0].duration, Time::from_secs_f64(0.5));
    assert_eq!(trk.transitions[0].kind, TransitionKind::DipToBlack);

    // Neither clip should be trimmed or shifted when handles already suffice.
    assert_eq!(trk.clips[0].timeline_start, Time::ZERO);
    assert_eq!(trk.clips[0].source_in, Time::ZERO);
    assert_eq!(trk.clips[0].duration, Time::from_secs_f64(2.0));

    assert_eq!(trk.clips[1].timeline_start, Time::from_secs_f64(2.0));
    assert_eq!(trk.clips[1].source_in, Time::from_secs_f64(1.0));
    assert_eq!(trk.clips[1].duration, Time::from_secs_f64(2.0));

    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before);
    assert!(hist.redo(&mut proj).unwrap());
    assert_eq!(proj, after);
}

#[test]
fn caption_style_default_labels_and_serde_backward_compat() {
    use kadr_core::captions::CaptionStyle;

    assert_eq!(CaptionStyle::default(), CaptionStyle::Classic);
    assert_eq!(CaptionStyle::ALL.len(), 4);
    for &style in CaptionStyle::ALL {
        assert!(!style.label().is_empty());
        assert!(!style.label_ru().is_empty());
        let encoded = ron::to_string(&style).unwrap();
        let decoded: CaptionStyle = ron::from_str(&encoded).unwrap();
        assert_eq!(decoded, style);
    }

    // Legacy RON Timeline without `caption_style` field must deserialize to Classic.
    let legacy_timeline_ron = "(video_tracks: [], audio_tracks: [])";
    let tl: Timeline = ron::from_str(legacy_timeline_ron).unwrap();
    assert_eq!(tl.caption_style, CaptionStyle::Classic);

    // Round-trip non-default caption_style on Timeline.
    let mut tl2 = Timeline {
        caption_style: CaptionStyle::KaraokeHighlight,
        ..Timeline::default()
    };
    let cue = CaptionCue::new(
        Time::from_millis(500),
        Time::from_millis(2000),
        "hello world",
    );
    tl2.captions.push(cue.clone());
    assert_eq!(tl2.caption_cue_at(Time::from_millis(499)), None);
    assert_eq!(tl2.caption_cue_at(Time::from_millis(500)), Some(&cue));
    assert_eq!(tl2.caption_cue_at(Time::from_millis(1999)), Some(&cue));
    assert_eq!(tl2.caption_cue_at(Time::from_millis(2000)), None);

    let encoded_tl = ron::to_string(&tl2).unwrap();
    let decoded_tl: Timeline = ron::from_str(&encoded_tl).unwrap();
    assert_eq!(decoded_tl.caption_style, CaptionStyle::KaraokeHighlight);
}

#[test]
fn caption_active_word_index_uses_proportional_character_weights() {
    use kadr_core::captions::caption_active_word_index;

    // Empty / whitespace-only cues always return None.
    let empty_cue = CaptionCue::new(Time::ZERO, Time::from_secs_f64(2.0), "   \t\n ");
    assert_eq!(
        caption_active_word_index(&empty_cue, Time::from_millis(500)),
        None
    );

    // "hi" (2 chars) + "superlongword" (13 chars) = 15 chars over 1500ms:
    // word 0 -> [0ms, 200ms), word 1 -> [200ms, 1500ms).
    let cue = CaptionCue::new(
        Time::from_millis(1000),
        Time::from_millis(2500),
        "hi superlongword",
    );
    assert_eq!(
        caption_active_word_index(&cue, Time::from_millis(999)),
        None
    );
    assert_eq!(
        caption_active_word_index(&cue, Time::from_millis(1000)),
        Some(0)
    );
    assert_eq!(
        caption_active_word_index(&cue, Time::from_millis(1299)),
        Some(0)
    );
    assert_eq!(
        caption_active_word_index(&cue, Time::from_millis(1300)),
        Some(1)
    );
    assert_eq!(
        caption_active_word_index(&cue, Time::from_millis(2499)),
        Some(1)
    );
    assert_eq!(
        caption_active_word_index(&cue, Time::from_millis(2500)),
        None
    );

    // Multi-byte UTF-8 (Cyrillic) syllable weights: "да" (1 syl = 10) vs "привет" (2 syl = 20) => 1:2 over 800ms.
    let ru_cue = CaptionCue::new(Time::ZERO, Time::from_millis(800), "да привет");
    assert_eq!(
        caption_active_word_index(&ru_cue, Time::from_millis(266)),
        Some(0)
    );
    assert_eq!(
        caption_active_word_index(&ru_cue, Time::from_millis(267)),
        Some(1)
    );
}

#[test]
fn caption_pop_scale_bounds_and_settles_after_120ms() {
    use kadr_core::captions::caption_pop_scale;

    let cue = CaptionCue::new(Time::from_millis(1000), Time::from_millis(3000), "hi go");

    // Outside the cue -> 1.0
    assert!((caption_pop_scale(&cue, Time::from_millis(999)) - 1.0).abs() < 1e-6);
    assert!((caption_pop_scale(&cue, Time::from_millis(3000)) - 1.0).abs() < 1e-6);

    // During first 120ms of word 0 ([1000ms, 2000ms)) -> strictly in 1.0..=1.18 and > 1.0 near start
    for ms in [1000, 1020, 1060, 1100, 1119] {
        let s = caption_pop_scale(&cue, Time::from_millis(ms));
        assert!(
            (1.0..=1.18).contains(&s),
            "scale {s} out of bounds at {ms}ms"
        );
        assert!(s > 1.0, "expected pop > 1.0 at {ms}ms, got {s}");
    }

    // Settled back to 1.0 at and after 120ms into word 0
    assert!((caption_pop_scale(&cue, Time::from_millis(1120)) - 1.0).abs() < 1e-6);
    assert!((caption_pop_scale(&cue, Time::from_millis(1500)) - 1.0).abs() < 1e-6);

    // Pops again at start of word 1 (2000ms), then settles by 2120ms
    let word1_start = caption_pop_scale(&cue, Time::from_millis(2000));
    assert!((1.0..=1.18).contains(&word1_start) && word1_start > 1.0);
    assert!((caption_pop_scale(&cue, Time::from_millis(2120)) - 1.0).abs() < 1e-6);
}

#[test]
fn compound_command_apply_revert_apply_and_transactional_rollback() {
    let mut proj = Project::new("compound");
    let mut hist = History::new();
    let asset = sample_video_audio_asset("comp", 10.0);
    let v1 = proj.timeline.video_tracks[0].id;
    let a1 = proj.timeline.audio_tracks[0].id;

    // Empty compound command is a valid no-op.
    let empty = CompoundCommand::new("Empty", vec![]);
    assert!(empty.is_empty());
    assert_eq!(empty.len(), 0);
    assert_eq!(empty.label(), "Empty");

    // Happy path: ImportMedia + AddTrack + AddClips as one undoable unit.
    let c1 = Clip::new(
        asset.id,
        StreamIndex(0),
        Time::ZERO,
        Time::ZERO,
        Time::from_secs_f64(2.0),
    );
    let before = proj.clone();
    let mut compound = CompoundCommand::new(
        "Import & Place",
        vec![
            Box::new(ImportMedia::new(asset.clone())),
            Box::new(AddTrack::new(TrackKind::Video, "V3")),
            Box::new(AddClips::new(vec![(v1, c1)])),
        ],
    );
    assert!(!compound.is_empty());
    assert_eq!(compound.len(), 3);
    assert_eq!(compound.label(), "Import & Place");

    compound.apply(&mut proj).unwrap();
    let after = proj.clone();
    assert_eq!(proj.media.assets.len(), 1);
    assert_eq!(proj.timeline.video_tracks.len(), 3);
    assert_eq!(proj.timeline.video_tracks[0].clips.len(), 1);

    compound.revert(&mut proj);
    assert_eq!(proj, before, "compound revert did not restore project");

    compound.apply(&mut proj).unwrap();
    assert_eq!(proj, after, "compound re-apply did not match state");

    // Transactional rollback when a middle sub-command fails:
    // step 0 succeeds (ImportMedia), step 1 succeeds (AddTrack),
    // step 2 fails (RemoveTrack on locked track), step 3 is never reached.
    hist.execute(
        &mut proj,
        Box::new(SetTrackFlags::new(a1, None, Some(true), None)),
    )
    .unwrap();
    let asset2 = sample_video_audio_asset("rollback", 5.0);
    let snapshot = proj.clone();
    let mut failing = CompoundCommand::new(
        "Failing Batch",
        vec![
            Box::new(ImportMedia::new(asset2)),
            Box::new(AddTrack::new(TrackKind::Video, "V4")),
            Box::new(RemoveTrack::new(a1)),
            Box::new(AddTrack::new(TrackKind::Audio, "A2")),
        ],
    );
    let err = failing.apply(&mut proj).unwrap_err();
    assert!(matches!(err, EditError::TrackLocked(_)));
    assert_eq!(proj, snapshot, "rollback did not restore original state");

    // History executes CompoundCommand cleanly too.
    let mut hist_proj = Project::new("hist_compound");
    let mut h = History::new();
    let h_before = hist_proj.clone();
    h.execute(
        &mut hist_proj,
        Box::new(CompoundCommand::new(
            "Batch Import",
            vec![
                Box::new(ImportMedia::new(sample_video_audio_asset("h1", 3.0))),
                Box::new(AddTrack::new(TrackKind::Audio, "A2")),
            ],
        )),
    )
    .unwrap();
    assert_eq!(h.undo_label(), Some("Batch Import"));
    assert!(h.undo(&mut hist_proj));
    assert_eq!(hist_proj, h_before);
}

#[test]
fn rational_and_rescale_i128_extreme_values_no_overflow() {
    // Large i64 inputs scaling identically should round-trip without overflow.
    let big = i64::MAX / 2;
    assert_eq!(rescale_i128(big, 1, 30_000, 1, 30_000), big);
    assert_eq!(rescale_i128(-big, 1, 1001, 1, 1001), -big);

    // Overflowing products clamp cleanly to i64 bounds instead of panicking.
    assert_eq!(rescale_i128(i64::MAX, i64::MAX, 1, 1, 1), i64::MAX);
    assert_eq!(rescale_i128(i64::MIN, i64::MAX, 1, 1, 1), i64::MIN);

    // Rational normalization handles i64::MIN and large coprime fractions cleanly.
    let r_pos = Rational::new(i64::MIN, -4);
    assert!(r_pos.den > 0);
    let r_neg = Rational::new(4, i64::MIN);
    assert!(r_neg.den > 0);
    assert_eq!(
        rescale_i128(1_000_000_000, 30_000, 1001, 30_000, 1001),
        1_000_000_000
    );

    // Standard NDF timecode formatting at 30000/1001 (Time::format_timecode_drop_frame is not
    // present in src/time.rs, which is read-only for this task).
    let fps_ntsc = Rational::fps(30_000, 1001);
    assert_eq!(
        Time::from_frames(0, fps_ntsc).format_timecode(fps_ntsc),
        "00:00:00:00"
    );
    assert_eq!(
        Time::from_frames(1799, fps_ntsc).format_timecode(fps_ntsc),
        "00:00:59:29"
    );
}

#[test]
fn cube_lut_neutral_diagonal_exactness_and_fit_grade_sanity() {
    let size = 3usize;
    let mut table = Vec::with_capacity(size * size * size);
    for b in 0..size {
        for g in 0..size {
            for r in 0..size {
                let d = (size - 1) as f32;
                table.push([r as f32 / d, g as f32 / d, b as f32 / d]);
            }
        }
    }
    let identity = CubeLut {
        title: "Identity".into(),
        size,
        domain_min: [0.0, 0.0, 0.0],
        domain_max: [1.0, 1.0, 1.0],
        table,
    };

    for v in [0.0_f32, 0.15, 0.25, 0.5, 0.75, 0.85, 1.0] {
        let out = identity.sample(v, v, v);
        for (ch, actual) in out.into_iter().enumerate() {
            assert!(
                (actual - v).abs() < 1e-6,
                "channel {ch} at {v}: expected {v}, got {actual}"
            );
        }
    }

    let grade = identity.fit_grade(1.0);
    assert!(
        grade.brightness.abs() < 1e-5,
        "brightness={}",
        grade.brightness
    );
    assert!(
        (grade.contrast - 1.0).abs() < 1e-5,
        "contrast={}",
        grade.contrast
    );
    assert!(
        (grade.saturation - 1.0).abs() < 1e-5,
        "saturation={}",
        grade.saturation
    );
    assert!(
        grade.temperature.abs() < 1e-5,
        "temperature={}",
        grade.temperature
    );
    assert!(grade.tint.abs() < 1e-5, "tint={}", grade.tint);
    for &x in grade.lift.iter().chain(&grade.gamma).chain(&grade.gain) {
        assert!(x.abs() < 1e-5, "expected neutral residual, got {x}");
    }
}

#[test]
fn caption_active_word_cyrillic_with_punctuation() {
    // Tested via public wrappers because caption_active_word_slice is private in src/captions.rs.
    // Words: "Привет," (2 syl + comma = 24) + "мир!" (1 syl + ! = 18) + "Как?" (1 syl + ? = 18) = 60 over 1500ms
    // => 25ms per weight unit: [0, 600), [600, 1050), [1050, 1500).
    let cue = CaptionCue::new(Time::ZERO, Time::from_millis(1500), "Привет, мир! Как?");
    assert_eq!(
        caption_active_word_index(&cue, Time::from_millis(0)),
        Some(0)
    );
    assert_eq!(
        caption_active_word_index(&cue, Time::from_millis(599)),
        Some(0)
    );
    assert_eq!(
        caption_active_word_index(&cue, Time::from_millis(600)),
        Some(1)
    );
    assert_eq!(
        caption_active_word_index(&cue, Time::from_millis(1049)),
        Some(1)
    );
    assert_eq!(
        caption_active_word_index(&cue, Time::from_millis(1050)),
        Some(2)
    );
    assert_eq!(
        caption_active_word_index(&cue, Time::from_millis(1499)),
        Some(2)
    );
    assert_eq!(
        caption_active_word_index(&cue, Time::from_millis(1500)),
        None
    );

    // Pop scale triggers at the start of Cyrillic word 1 ("мир!") and settles after 120ms.
    let pop_start = caption_pop_scale(&cue, Time::from_millis(700));
    assert!((1.0..=1.18).contains(&pop_start) && pop_start > 1.0);
    assert!((caption_pop_scale(&cue, Time::from_millis(820)) - 1.0).abs() < 1e-6);
}

#[test]
fn v095_captions_ripple_delete_trim_freeze_frame_and_undo_redo() {
    let mut proj = Project::new("v095_ripple_captions");
    let mut hist = History::new();
    let asset = sample_video_audio_asset("clip", 10.0);
    let mid = asset.id;
    proj.media.insert(asset);

    let v1 = proj.timeline.video_tracks[0].id;
    let c1 = Clip::new(
        mid,
        StreamIndex(0),
        Time::ZERO,
        Time::ZERO,
        Time::from_secs_f64(4.0),
    );
    let c2 = Clip::new(
        mid,
        StreamIndex(0),
        Time::from_secs_f64(4.0),
        Time::from_secs_f64(4.0),
        Time::from_secs_f64(4.0),
    );
    let c1_id = c1.id;
    let c2_id = c2.id;
    hist.execute(&mut proj, Box::new(AddClips::new(vec![(v1, c1), (v1, c2)])))
        .unwrap();

    // Add 3 captions: one fully inside c1 [1s..3s], one spanning c1/c2 [3s..5s], one in c2 [6s..7s].
    let cap1 = CaptionCue::with_words(
        Time::from_secs_f64(1.0),
        Time::from_secs_f64(3.0),
        "First cue",
        vec![
            CaptionWord {
                text: "First".into(),
                start: Time::from_secs_f64(1.0),
                end: Time::from_secs_f64(2.0),
            },
            CaptionWord {
                text: "cue".into(),
                start: Time::from_secs_f64(2.0),
                end: Time::from_secs_f64(3.0),
            },
        ],
    );
    let cap2 = CaptionCue::new(
        Time::from_secs_f64(3.0),
        Time::from_secs_f64(5.0),
        "Spanning",
    );
    let cap3 = CaptionCue::new(
        Time::from_secs_f64(6.0),
        Time::from_secs_f64(7.0),
        "Second clip",
    );
    let cap1_id = cap1.id;
    let cap2_id = cap2.id;
    let cap3_id = cap3.id;
    hist.execute(
        &mut proj,
        Box::new(ReplaceCaptions::new(vec![
            cap1.clone(),
            cap2.clone(),
            cap3.clone(),
        ])),
    )
    .unwrap();

    // RippleDelete c1 [0s..4s] -> cap1 removed, cap2 clipped/shifted to [0s..1s], cap3 shifted to [2s..3s].
    hist.execute(&mut proj, Box::new(RippleDelete::new(vec![c1_id], false)))
        .unwrap();
    assert_eq!(proj.timeline.captions.len(), 2);
    assert!(proj.timeline.find_caption(cap1_id).is_none());
    let c2_after = proj.timeline.find_caption(cap2_id).unwrap();
    assert_eq!(c2_after.start, Time::ZERO);
    assert_eq!(c2_after.end, Time::from_secs_f64(1.0));
    let c3_after = proj.timeline.find_caption(cap3_id).unwrap();
    assert_eq!(c3_after.start, Time::from_secs_f64(2.0));
    assert_eq!(c3_after.end, Time::from_secs_f64(3.0));

    // Undo restores all 3 captions with exact word timestamps!
    assert!(hist.undo(&mut proj));
    assert_eq!(proj.timeline.captions.len(), 3);
    assert_eq!(proj.timeline.find_caption(cap1_id).unwrap().words.len(), 2);
    assert_eq!(
        proj.timeline.find_caption(cap3_id).unwrap().start,
        Time::from_secs_f64(6.0)
    );

    // RippleTrim Right edge of c1 shorter by 1s (4s -> 3s): cap3 shifts 6s -> 5s.
    hist.execute(
        &mut proj,
        Box::new(RippleTrim::new(
            c1_id,
            TrimEdge::Right,
            Time::from_secs_f64(-1.0),
            false,
        )),
    )
    .unwrap();
    assert_eq!(
        proj.timeline.find_caption(cap3_id).unwrap().start,
        Time::from_secs_f64(5.0)
    );
    assert!(hist.undo(&mut proj));
    assert_eq!(
        proj.timeline.find_caption(cap3_id).unwrap().start,
        Time::from_secs_f64(6.0)
    );

    // RippleTrim Left edge of c2 (4s -> 5s, +1s trim inward): cap3 shifts 6s -> 5s.
    hist.execute(
        &mut proj,
        Box::new(RippleTrim::new(
            c2_id,
            TrimEdge::Left,
            Time::from_secs_f64(1.0),
            false,
        )),
    )
    .unwrap();
    assert_eq!(
        proj.timeline.find_caption(cap3_id).unwrap().start,
        Time::from_secs_f64(5.0)
    );
    assert!(hist.undo(&mut proj));
    assert_eq!(
        proj.timeline.find_caption(cap3_id).unwrap().start,
        Time::from_secs_f64(6.0)
    );

    // InsertFreezeFrame at 2s for +2s hold: cap3 shifts 6s -> 8s, cap2 shifts 3s..5s -> 5s..7s.
    hist.execute(
        &mut proj,
        Box::new(InsertFreezeFrame::new(
            v1,
            c1_id,
            Time::from_secs_f64(2.0),
            Time::from_secs_f64(2.0),
        )),
    )
    .unwrap();
    assert_eq!(
        proj.timeline.find_caption(cap3_id).unwrap().start,
        Time::from_secs_f64(8.0)
    );
    assert_eq!(
        proj.timeline.find_caption(cap2_id).unwrap().start,
        Time::from_secs_f64(5.0)
    );
    assert!(hist.undo(&mut proj));
    assert_eq!(
        proj.timeline.find_caption(cap3_id).unwrap().start,
        Time::from_secs_f64(6.0)
    );
    assert!(hist.redo(&mut proj).unwrap());
    assert_eq!(
        proj.timeline.find_caption(cap3_id).unwrap().start,
        Time::from_secs_f64(8.0)
    );
}

#[test]
fn v095_captions_lock_duplicate_ids_style_flags_and_styled_ass() {
    let mut proj = Project::new("v095_captions_misc");
    let mut hist = History::new();

    // SetCaptionStyle & SetCaptionsTrackFlags are captions-only and undoable.
    let style_cmd = SetCaptionStyle::new(CaptionStyle::KaraokeHighlight);
    assert!(style_cmd.is_captions_only());
    hist.execute(&mut proj, Box::new(style_cmd)).unwrap();
    assert_eq!(proj.timeline.caption_style, CaptionStyle::KaraokeHighlight);

    let flags_cmd = SetCaptionsTrackFlags::new(Some(true), Some(true));
    assert!(flags_cmd.is_captions_only());
    hist.execute(&mut proj, Box::new(flags_cmd)).unwrap();
    assert!(proj.timeline.captions_hidden);
    assert!(proj.timeline.captions_locked);
    assert!(proj.timeline.caption_bounds_secs().is_empty());

    // Locked captions reject AddCaption and ReplaceCaptions.
    let cue = CaptionCue::new(Time::ZERO, Time::from_secs_f64(2.0), "Привет мир");
    assert!(
        hist.execute(&mut proj, Box::new(AddCaption::new(cue.clone())))
            .is_err()
    );
    assert!(
        hist.execute(&mut proj, Box::new(ReplaceCaptions::new(vec![cue.clone()])),)
            .is_err()
    );

    // Unlock and unhide.
    hist.execute(
        &mut proj,
        Box::new(SetCaptionsTrackFlags::new(Some(false), Some(false))),
    )
    .unwrap();

    // Duplicate CaptionIds must be rejected by ReplaceCaptions.
    assert!(
        hist.execute(
            &mut proj,
            Box::new(ReplaceCaptions::new(vec![cue.clone(), cue.clone()])),
        )
        .is_err()
    );

    // Exact word timestamps override syllable fallback.
    let word_cue = CaptionCue::with_words(
        Time::from_secs_f64(1.0),
        Time::from_secs_f64(3.0),
        "Привет мир",
        vec![
            CaptionWord {
                text: "Привет".into(),
                start: Time::from_secs_f64(1.0),
                end: Time::from_secs_f64(1.2),
            },
            CaptionWord {
                text: "мир".into(),
                start: Time::from_secs_f64(1.2),
                end: Time::from_secs_f64(3.0),
            },
        ],
    );
    assert_eq!(
        caption_active_word_index(&word_cue, Time::from_secs_f64(1.1)),
        Some(0)
    );
    assert_eq!(
        caption_active_word_index(&word_cue, Time::from_secs_f64(1.25)),
        Some(1)
    );

    // Cyrillic SRT/VTT round-trip + WebVTT detection + invalid timestamp rejection + --> escaping.
    let arrow_cue = CaptionCue::new(
        Time::from_secs_f64(0.5),
        Time::from_secs_f64(2.5),
        "Шаг 1 --> Шаг 2\nҚазақша текст",
    );
    let srt = format_srt(std::slice::from_ref(&arrow_cue));
    assert!(!srt.contains("Шаг 1 --> Шаг 2"));
    let parsed_srt = parse_srt(&srt);
    assert_eq!(parsed_srt.len(), 1);
    assert!(parsed_srt[0].text.contains("Қазақша текст"));

    let vtt = format_vtt(std::slice::from_ref(&word_cue));
    assert!(is_webvtt_content(&vtt));
    assert!(!is_webvtt_content(&srt));
    let parsed_vtt = parse_vtt(&vtt);
    assert_eq!(parsed_vtt.len(), 1);
    assert_eq!(parsed_vtt[0].text, "Привет мир");

    // Invalid mins/secs >= 60 must be rejected.
    let bad_srt = "1\n00:75:00,000 --> 00:75:02,000\nBad\n";
    assert!(parse_srt(bad_srt).is_empty());

    // Styled ASS output reflects each CaptionStyle.
    let ass_classic = format_ass_styled(
        std::slice::from_ref(&word_cue),
        1920,
        1080,
        CaptionStyle::Classic,
    );
    let ass_pop = format_ass_styled(
        std::slice::from_ref(&word_cue),
        1920,
        1080,
        CaptionStyle::ShortsPop,
    );
    let ass_karaoke = format_ass_styled(
        std::slice::from_ref(&word_cue),
        1920,
        1080,
        CaptionStyle::KaraokeHighlight,
    );
    let ass_box = format_ass_styled(
        std::slice::from_ref(&word_cue),
        1920,
        1080,
        CaptionStyle::BoldBox,
    );
    assert!(ass_classic.contains("Привет мир"));
    assert!(ass_pop.contains("ПРИВЕТ МИР"));
    assert!(ass_karaoke.contains("\\kf"));
    assert!(ass_box.contains("\\k"));
    assert_eq!(CaptionStyle::ShortsPop.label_ru(), "Шортс Поп");

    // Nested overlapping caption query inside [2000ms, 3000ms).
    let outer = CaptionCue::new(Time::from_millis(1000), Time::from_millis(5000), "Outer");
    let inner = CaptionCue::new(Time::from_millis(2000), Time::from_millis(3000), "Inner");
    hist.execute(
        &mut proj,
        Box::new(ReplaceCaptions::new(vec![outer, inner])),
    )
    .unwrap();
    let active_overlap = proj.timeline.active_captions_at(Time::from_millis(2500));
    assert_eq!(active_overlap.len(), 2);
}

#[test]
fn caption_appearance_sanitization_and_ass_formatting() {
    let dirty = CaptionAppearance {
        style: CaptionStyle::KaraokeHighlight,
        y_pos_norm: f32::NAN,
        font_scale: 9.0,
        bg_opacity: -2.0,
        accent_color: [0xE8, 0x5D, 0x3F, 0xFF], // Vermilion RGB -> ASS BGR 3F5DE8
        burn_in_default: true,
    };
    let clean = dirty.sanitized();
    assert!((clean.y_pos_norm - 0.84).abs() < 1e-5);
    assert!((clean.font_scale - 2.0).abs() < 1e-5);
    assert!((clean.bg_opacity - 0.0).abs() < 1e-5);
    assert_eq!(clean.accent_color, [0xE8, 0x5D, 0x3F, 0xFF]);
    assert!(clean.burn_in_default);

    let clamped_low = CaptionAppearance {
        style: CaptionStyle::Classic,
        y_pos_norm: -1.0,
        font_scale: 0.01,
        bg_opacity: 4.5,
        accent_color: [255, 255, 255, 255],
        burn_in_default: false,
    }
    .sanitized();
    assert!((clamped_low.y_pos_norm - 0.10).abs() < 1e-5);
    assert!((clamped_low.font_scale - 0.50).abs() < 1e-5);
    assert!((clamped_low.bg_opacity - 1.0).abs() < 1e-5);

    let cue = CaptionCue::new(
        Time::from_secs_f64(0.0),
        Time::from_secs_f64(2.0),
        "Precision Film Table",
    );
    let custom_app = CaptionAppearance {
        style: CaptionStyle::KaraokeHighlight,
        y_pos_norm: 0.70,
        font_scale: 1.5,
        bg_opacity: 0.5,
        accent_color: [0xE8, 0x5D, 0x3F, 0xFF],
        burn_in_default: true,
    };
    let ass = format_ass_with_appearance(&[cue], 1920, 1080, &custom_app);
    assert!(
        ass.contains("&H003F5DE8"),
        "expected BGR vermilion accent color in ASS style: {ass}"
    );
    assert!(ass.contains("\\kf"), "expected karaoke timing tags: {ass}");

    // Round-trip save/load preserves CaptionAppearance and keeps caption_style synced.
    let dir = std::env::temp_dir().join(format!("kadr_cap_app_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("proj.kdr");
    let mut proj = Project::new("cap_app");
    proj.timeline.caption_appearance = custom_app;
    proj.timeline.caption_style = custom_app.style;
    save_project(&proj, &path).unwrap();
    let loaded = load_project(&path).unwrap();
    assert_eq!(loaded.timeline.caption_appearance, custom_app);
    assert_eq!(
        loaded.timeline.caption_style,
        CaptionStyle::KaraokeHighlight
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn set_caption_appearance_split_and_merge_commands_undo_redo() {
    let mut proj = Project::new("CaptionCmds");
    let mut hist = History::new();

    // 1. SetCaptionAppearance syncs legacy caption_style, rejects no-op, and supports undo/redo.
    let default_app = proj.timeline.caption_appearance;
    let noop = SetCaptionAppearance::new(default_app);
    assert!(noop.is_captions_only());
    assert!(hist.execute(&mut proj, Box::new(noop)).is_err());

    let next_app = CaptionAppearance {
        style: CaptionStyle::BoldBox,
        y_pos_norm: 0.78,
        font_scale: 1.25,
        bg_opacity: 0.90,
        accent_color: [217, 155, 38, 255],
        burn_in_default: true,
    };
    hist.execute(&mut proj, Box::new(SetCaptionAppearance::new(next_app)))
        .unwrap();
    assert_eq!(proj.timeline.caption_appearance, next_app);
    assert_eq!(proj.timeline.caption_style, CaptionStyle::BoldBox);
    assert!(hist.undo(&mut proj));
    assert_eq!(proj.timeline.caption_appearance, default_app);
    assert_eq!(proj.timeline.caption_style, CaptionStyle::Classic);
    assert!(hist.redo(&mut proj).unwrap());
    assert_eq!(proj.timeline.caption_appearance, next_app);

    // 2. SplitCaption with word timestamps + bounds checks + undo/redo.
    let word_cue = CaptionCue::with_words(
        Time::from_secs_f64(1.0),
        Time::from_secs_f64(4.0),
        "One two three four",
        vec![
            CaptionWord {
                text: "One".into(),
                start: Time::from_secs_f64(1.0),
                end: Time::from_secs_f64(1.6),
            },
            CaptionWord {
                text: "two".into(),
                start: Time::from_secs_f64(1.6),
                end: Time::from_secs_f64(2.4),
            },
            CaptionWord {
                text: "three".into(),
                start: Time::from_secs_f64(2.4),
                end: Time::from_secs_f64(3.2),
            },
            CaptionWord {
                text: "four".into(),
                start: Time::from_secs_f64(3.2),
                end: Time::from_secs_f64(4.0),
            },
        ],
    );
    let cue_id = word_cue.id;
    hist.execute(&mut proj, Box::new(ReplaceCaptions::new(vec![word_cue])))
        .unwrap();

    // Reject split outside interior bounds.
    let bad_split = SplitCaption::new(cue_id, Time::from_secs_f64(1.0));
    assert!(bad_split.is_captions_only());
    assert!(hist.execute(&mut proj, Box::new(bad_split)).is_err());

    let before_split = proj.clone();
    hist.execute(
        &mut proj,
        Box::new(SplitCaption::new(cue_id, Time::from_secs_f64(2.4))),
    )
    .unwrap();
    assert_eq!(proj.timeline.captions.len(), 2);
    assert_eq!(proj.timeline.captions[0].text, "One two");
    assert_eq!(proj.timeline.captions[0].end, Time::from_secs_f64(2.4));
    assert_eq!(proj.timeline.captions[1].text, "three four");
    assert_eq!(proj.timeline.captions[1].start, Time::from_secs_f64(2.4));

    // 3. MergeCaptions joins the two cues back together and undoes cleanly.
    let first_id = proj.timeline.captions[0].id;
    let second_id = proj.timeline.captions[1].id;
    let merge_cmd = MergeCaptions::new(first_id, second_id);
    assert!(merge_cmd.is_captions_only());
    let before_merge = proj.clone();
    hist.execute(&mut proj, Box::new(merge_cmd)).unwrap();
    assert_eq!(proj.timeline.captions.len(), 1);
    assert_eq!(proj.timeline.captions[0].text, "One two three four");
    assert_eq!(proj.timeline.captions[0].start, Time::from_secs_f64(1.0));
    assert_eq!(proj.timeline.captions[0].end, Time::from_secs_f64(4.0));
    assert_eq!(proj.timeline.captions[0].words.len(), 4);

    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_merge);
    assert!(hist.undo(&mut proj));
    assert_eq!(proj, before_split);

    // 4. SplitCaption proportional text fallback when words vec is empty.
    let plain_cue = CaptionCue::new(
        Time::from_secs_f64(5.0),
        Time::from_secs_f64(9.0),
        "Alpha beta gamma delta",
    );
    let plain_id = plain_cue.id;
    hist.execute(&mut proj, Box::new(AddCaption::new(plain_cue)))
        .unwrap();
    hist.execute(
        &mut proj,
        Box::new(SplitCaption::new(plain_id, Time::from_secs_f64(7.0))),
    )
    .unwrap();
    let split_parts: Vec<&CaptionCue> = proj
        .timeline
        .captions
        .iter()
        .filter(|c| c.start >= Time::from_secs_f64(5.0))
        .collect();
    assert_eq!(split_parts.len(), 2);
    assert_eq!(split_parts[0].text, "Alpha beta");
    assert_eq!(split_parts[1].text, "gamma delta");
}

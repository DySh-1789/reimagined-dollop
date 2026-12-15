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

mod context_menu;
mod drag;
mod ruler;
mod state;
mod tracks;

pub use state::TimelineViewState;

use super::{AppAction, EditTool};
use crate::i18n::Language;
use egui::{CursorIcon, Pos2, Rect, Sense};
use kadr_audio::WaveformCache;
use kadr_core::{CaptionId, ClipId, MediaId, Project, Time, TitleId, TrackId, TransitionId};
use kadr_playback::{PlaybackEngine, PlaybackState};
use state::{
    HEADER_W, HSCROLL_ROW_H, RULER_H, STATUS_BAR_H, apply_follow_playhead_scroll,
    update_pointer_and_pan_state,
};
use std::collections::{BTreeSet, HashMap, HashSet};

/// Shared read-only per-frame context passed across timeline submodules to avoid parameter drilling.
pub(super) struct TimelineCtx<'a> {
    pub(super) project: &'a Project,
    pub(super) thumbnails: &'a HashMap<MediaId, egui::TextureHandle>,
    pub(super) waveforms: &'a WaveformCache,
    pub(super) missing_media: &'a HashSet<MediaId>,
    pub(super) selected_clips: &'a BTreeSet<ClipId>,
    pub(super) selected_transition: Option<(TrackId, TransitionId)>,
    pub(super) selected_title: Option<TitleId>,
    pub(super) selected_caption: Option<CaptionId>,
    pub(super) edit_tool: EditTool,
    pub(super) lang: Language,
    pub(super) full_rect: Rect,
    pub(super) visible_canvas_rect: Rect,
    pub(super) canvas_left: f32,
    pub(super) canvas_right: f32,
    pub(super) canvas_w: f32,
    pub(super) enabled: bool,
    pub(super) playhead: Time,
}

#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut egui::Ui,
    project: &Project,
    playback: &mut PlaybackEngine,
    thumbnails: &HashMap<MediaId, egui::TextureHandle>,
    waveforms: &WaveformCache,
    missing_media: &HashSet<MediaId>,
    selected_clips: &BTreeSet<ClipId>,
    selected_transition: Option<(TrackId, TransitionId)>,
    selected_title: Option<TitleId>,
    selected_caption: Option<CaptionId>,
    edit_tool: EditTool,
    lang: Language,
    state: &mut TimelineViewState,
    actions: &mut Vec<AppAction>,
) {
    let full_rect = ui.available_rect_before_wrap();
    if full_rect.width() < HEADER_W + 40.0
        || full_rect.height() < RULER_H + HSCROLL_ROW_H + STATUS_BAR_H + 28.0
    {
        return;
    }
    // Lock the panel's used height to its exact allocated height so resizable Panel::bottom
    // neither creeps upward nor shrinks on mouse movement.
    ui.take_available_height();

    state.scroll_secs = state.scroll_secs.max(0.0);
    let canvas_left = full_rect.left() + HEADER_W;
    let canvas_right = full_rect.right();
    let canvas_w = (canvas_right - canvas_left).max(1.0);
    let canvas_rect = Rect::from_min_max(
        Pos2::new(canvas_left, full_rect.top()),
        Pos2::new(canvas_right, full_rect.bottom()),
    );

    let enabled = ui.is_enabled();
    if !enabled {
        state.clear_interaction();
    }

    let pointer = update_pointer_and_pan_state(ui, project, canvas_rect, enabled, state);
    let is_playing = matches!(playback.state(), PlaybackState::Playing { .. });
    let mut tctx = TimelineCtx {
        project,
        thumbnails,
        waveforms,
        missing_media,
        selected_clips,
        selected_transition,
        selected_title,
        selected_caption,
        edit_tool,
        lang,
        full_rect,
        visible_canvas_rect: canvas_rect,
        canvas_left,
        canvas_right,
        canvas_w,
        enabled,
        playhead: playback.playhead(),
    };

    // 1. Top row: Track toolbar + Edit mode selector + Auto-scroll toggle + Ruler
    ruler::show_top_toolbar_and_ruler(ui, &tctx, playback, state, actions);
    tctx.playhead = playback.playhead();
    if enabled {
        let visible_secs = canvas_w / state.px_per_sec.max(1.0);
        if apply_follow_playhead_scroll(
            state,
            tctx.playhead.as_secs_f64() as f32,
            visible_secs,
            is_playing,
        ) {
            ui.ctx().request_repaint();
        }
    }
    ui.separator();

    // 2. Pinned T1/CC strips + scrollable V/A tracks area (reserve exact space for horizontal scrollbar)
    let tracks::TrackRowsLayout {
        track_slots,
        titles_lane,
        captions_lane,
        pinned_top,
        tracks_clip_rect,
    } = tracks::build_track_rows(ui, project, canvas_w, tctx.playhead, lang, actions);
    // Clamp the right edge to `tracks_clip_rect.right()` so `bg_resp` and clips never swallow clicks
    // on the vertical scrollbar of the tracks `ScrollArea`.
    let visible_canvas_right = tracks_clip_rect.right().min(canvas_right).max(canvas_left);
    let visible_canvas_rect = Rect::from_min_max(
        Pos2::new(canvas_left, tracks_clip_rect.top()),
        Pos2::new(visible_canvas_right, tracks_clip_rect.bottom()),
    );
    let pinned_canvas_rect = Rect::from_min_max(
        Pos2::new(canvas_left, pinned_top.min(tracks_clip_rect.top())),
        Pos2::new(visible_canvas_right, tracks_clip_rect.top()),
    );
    let full_lanes_clip_rect = Rect::from_min_max(
        Pos2::new(canvas_left, pinned_top.min(tracks_clip_rect.top())),
        Pos2::new(visible_canvas_right, tracks_clip_rect.bottom()),
    );
    tctx.visible_canvas_rect = visible_canvas_rect;
    tctx.canvas_right = visible_canvas_right;
    tctx.canvas_w = (visible_canvas_right - canvas_left).max(1.0);
    let pinned_painter = ui.painter().with_clip_rect(pinned_canvas_rect);
    let painter = ui.painter().with_clip_rect(visible_canvas_rect);

    // 3a. Register empty-canvas hit target BEFORE clips/titles/transitions so foreground items win egui hit-testing
    let bg_resp = enabled.then(|| {
        ui.interact(
            visible_canvas_rect,
            ui.make_persistent_id("timeline_empty_canvas"),
            Sense::click_and_drag(),
        )
    });

    // 3b. Paint track backgrounds, pinned titles/captions strips, clips, waveforms, thumbnails, markers, and transitions
    let mut active_snap_secs = state.active_snap_secs();
    let (rendered_clip_rects, any_clip_interacted) = tracks::paint_and_interact_tracks(
        ui,
        &pinned_painter,
        pinned_canvas_rect,
        &painter,
        &track_slots,
        titles_lane,
        captions_lane,
        &tctx,
        state,
        actions,
    );

    // 3c. Empty-canvas interactions: Marquee box multi-selection, RMB menu & external drops
    if let Some(bg_resp) = bg_resp {
        drag::handle_marquee_selection(
            &bg_resp,
            &painter,
            (any_clip_interacted, pointer.primary_down, pointer.ptr_pos),
            &rendered_clip_rects,
            &tctx,
            state,
            actions,
        );

        if bg_resp.secondary_clicked()
            && let Some(pos) = bg_resp.interact_pointer_pos().or(pointer.ptr_pos)
        {
            state.context_menu_time =
                Some(Time::from_secs_f64(state.x_to_secs(pos.x, canvas_left)));
        }
        let rmb_time = state.context_menu_time.unwrap_or(tctx.playhead);
        context_menu::show_empty_canvas_context_menu(
            &bg_resp,
            rmb_time,
            project.timeline.captions_locked,
            lang,
            actions,
        );

        drag::handle_external_drops(
            ui,
            &painter,
            &track_slots,
            &tctx,
            state,
            actions,
            &mut active_snap_secs,
        );
    }

    // 4. Timeline markers, snap guide line, and playhead overlay across pinned + scrollable lanes
    let overlay_painter = ui.painter().with_clip_rect(full_lanes_clip_rect);
    tracks::paint_canvas_overlays(
        &overlay_painter,
        &tctx,
        active_snap_secs,
        full_lanes_clip_rect,
        state,
    );

    // 5. Interactive horizontal scrollbar + compact bottom tool & zoom status bar
    tracks::show_horizontal_scrollbar(ui, &tctx, tracks_clip_rect, state);
    ruler::show_bottom_tool_bar(ui, &tctx, state, actions);

    state.scroll_secs = state.scroll_secs.max(0.0);
    if state.pan_drag.is_some() {
        ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
    }
}

#[cfg(test)]
mod tests {
    use super::drag::{snap_clip_move, snap_time};
    use super::state::{
        WheelAction, apply_follow_playhead_scroll, apply_pan_drag, apply_timeline_wheel,
        compute_hscroll_metrics, scroll_secs_from_thumb_left,
    };
    use super::*;
    use egui::{Color32, PointerButton, Vec2};
    use kadr_core::MarkerColor;

    #[test]
    fn shift_wheel_scrolls_horizontally_using_x_and_y_and_clamps_zero() {
        let mut st = TimelineViewState {
            px_per_sec: 100.0,
            scroll_secs: 5.0,
            ..Default::default()
        };

        // Shift + vertical wheel (scroll_delta.y < 0 scrolls forward/right)
        let act = apply_timeline_wheel(
            &mut st,
            Vec2::new(0.0, -200.0),
            1.0,
            false,
            true,
            false,
            300.0,
            100.0,
        );
        assert_eq!(act, WheelAction::ScrolledHorizontal { consumed_all: true });
        assert!((st.scroll_secs - 7.0).abs() < 1e-4);

        // Shift + pre-converted horizontal wheel (scroll_delta.x > 0 scrolls back/left and clamps at 0.0)
        let act2 = apply_timeline_wheel(
            &mut st,
            Vec2::new(1000.0, 0.0),
            1.0,
            false,
            true,
            false,
            300.0,
            100.0,
        );
        assert_eq!(act2, WheelAction::ScrolledHorizontal { consumed_all: true });
        assert_eq!(st.scroll_secs, 0.0);
    }

    #[test]
    fn ruler_wheel_scrolls_horizontally_while_tracks_wheel_stays_vertical() {
        let mut st = TimelineViewState {
            px_per_sec: 100.0,
            scroll_secs: 2.0,
            ..Default::default()
        };

        // Plain vertical wheel over tracks returns None so ScrollArea handles vertical scrolling
        let tracks_act = apply_timeline_wheel(
            &mut st,
            Vec2::new(0.0, -150.0),
            1.0,
            false,
            false,
            false,
            250.0,
            100.0,
        );
        assert_eq!(tracks_act, WheelAction::None);
        assert!((st.scroll_secs - 2.0).abs() < 1e-4);

        // Plain vertical wheel over ruler scrolls timeline horizontally
        let ruler_act = apply_timeline_wheel(
            &mut st,
            Vec2::new(0.0, -150.0),
            1.0,
            false,
            false,
            true,
            250.0,
            100.0,
        );
        assert_eq!(
            ruler_act,
            WheelAction::ScrolledHorizontal { consumed_all: true }
        );
        assert!((st.scroll_secs - 3.5).abs() < 1e-4);
    }

    #[test]
    fn ctrl_wheel_zooms_without_triggering_horizontal_scroll() {
        let mut st = TimelineViewState {
            px_per_sec: 100.0,
            scroll_secs: 4.0,
            ..Default::default()
        };
        let anchor_x = 300.0;
        let canvas_left = 100.0;
        let anchor_time_before = st.x_to_secs(anchor_x, canvas_left);

        // In egui 0.38, Ctrl+wheel produces zoom_delta != 1.0 even when smooth_scroll_delta is ZERO.
        let act = apply_timeline_wheel(
            &mut st,
            Vec2::ZERO,
            1.25,
            true,
            false,
            true,
            anchor_x,
            canvas_left,
        );
        assert_eq!(act, WheelAction::Zoomed);
        assert!((st.px_per_sec - 125.0).abs() < 1e-3);
        let anchor_time_after = st.x_to_secs(anchor_x, canvas_left);
        assert!(
            (anchor_time_before - anchor_time_after).abs() < 1e-3,
            "zoom must keep hovered timestamp anchored under cursor"
        );
    }

    #[test]
    fn mmb_pan_drag_updates_scroll_and_clamps_zero() {
        // Dragging mouse left by 180px at 90px/s advances timeline view right by +2s
        let next = apply_pan_drag(3.0, 400.0, 220.0, 90.0);
        assert!((next - 5.0).abs() < 1e-4);

        // Dragging mouse far right clamps scroll_secs cleanly at 0.0
        let clamped = apply_pan_drag(3.0, 400.0, 1000.0, 90.0);
        assert_eq!(clamped, 0.0);
    }

    #[test]
    fn hscroll_metrics_proportional_and_thumb_click_drag_mapping() {
        // Timeline duration = 20s -> total range = max(20 + 10, 10 + 0) = 30s
        let m = compute_hscroll_metrics(20.0, 10.0, 0.0, 600.0);
        assert!((m.total_secs - 30.0).abs() < 1e-4);
        assert!((m.max_scroll - 20.0).abs() < 1e-4);
        assert!((m.thumb_w - 200.0).abs() < 1e-4);
        assert!((m.travel - 400.0).abs() < 1e-4);
        assert_eq!(m.thumb_offset_x, 0.0);

        // Moving thumb to midpoint of travel (track_left=100, thumb_left=300 => +200 of 400) maps to max_scroll * 0.5 = 10s
        let mid_scroll = scroll_secs_from_thumb_left(300.0, 100.0, m.travel, m.max_scroll);
        assert!((mid_scroll - 10.0).abs() < 1e-4);

        // Extending past duration + 10s stretches total_secs via visible_secs + scroll_secs
        let extended = compute_hscroll_metrics(5.0, 10.0, 12.0, 600.0);
        assert!((extended.total_secs - 22.0).abs() < 1e-4);
    }

    #[test]
    fn resizable_bottom_panel_does_not_creep_or_snap_back_on_mouse_move() {
        let project = Project::new("Test");
        let mut playback = PlaybackEngine::new(
            project.clone(),
            Box::new(kadr_audio::NullSink::new(48_000)),
            std::sync::Arc::new(|| {}),
        );
        let thumbs = HashMap::new();
        let waveforms = WaveformCache::default();
        let missing_media = HashSet::new();
        let mut tl_state = TimelineViewState::default();
        let ctx = egui::Context::default();
        ctx.global_style_mut(|s| s.interaction.resize_grab_radius_side = 6.0);

        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 900.0));
        let run_frame = |events: Vec<egui::Event>,
                         pb: &mut PlaybackEngine,
                         st: &mut TimelineViewState|
         -> f32 {
            let mut h = 0.0;
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                viewports: std::iter::once((
                    egui::ViewportId::ROOT,
                    egui::ViewportInfo {
                        native_pixels_per_point: Some(1.25),
                        ..Default::default()
                    },
                ))
                .collect(),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                let mut actions = Vec::new();
                egui::Panel::top("top_bar")
                    .frame(
                        egui::Frame::side_top_panel(&ctx.global_style())
                            .fill(Color32::from_rgb(20, 22, 27)),
                    )
                    .show(ui, |ui| {
                        ui.label("KADR");
                    });

                let tl_max = (ui.available_rect_before_wrap().height() * 0.75).max(140.0);
                let resp = egui::Panel::bottom("timeline_panel")
                    .resizable(true)
                    .default_size(300.0)
                    .min_size(140.0)
                    .max_size(tl_max)
                    .show_separator_line(true)
                    .frame(
                        egui::Frame::side_top_panel(&ctx.global_style())
                            .fill(Color32::from_rgb(18, 20, 25)),
                    )
                    .show(ui, |ui| {
                        let empty_sel = BTreeSet::new();
                        show(
                            ui,
                            &project,
                            pb,
                            &thumbs,
                            &waveforms,
                            &missing_media,
                            &empty_sel,
                            None,
                            None,
                            None,
                            EditTool::Select,
                            Language::En,
                            st,
                            &mut actions,
                        );
                    });
                h = resp.response.rect.height();

                egui::CentralPanel::default().show(ui, |_ui| {});
            });
            out.textures_delta.clear();
            h
        };

        // Initial idle frames + mouse movement must keep height stable at 300.0 (no +2px/frame creep)
        let mut h = 0.0;
        for step in 0..30 {
            h = run_frame(
                vec![egui::Event::PointerMoved(Pos2::new(
                    400.0 + step as f32 * 5.0,
                    200.0,
                ))],
                &mut playback,
                &mut tl_state,
            );
        }
        assert!(
            (h - 300.0).abs() <= 2.0,
            "timeline panel crept during mouse move: height={h}"
        );

        // Drag top border (y = 900 - 300 = 600) up to y = 500 (height = 400)
        let _ = run_frame(
            vec![
                egui::Event::PointerMoved(Pos2::new(500.0, 600.0)),
                egui::Event::PointerButton {
                    pos: Pos2::new(500.0, 600.0),
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            &mut playback,
            &mut tl_state,
        );
        let dragged_h = run_frame(
            vec![egui::Event::PointerMoved(Pos2::new(500.0, 500.0))],
            &mut playback,
            &mut tl_state,
        );
        assert!(
            (dragged_h - 400.0).abs() <= 3.0,
            "dragged height mismatch: {dragged_h}"
        );

        // Release and move mouse around: height must remain ~400.0 and not snap back
        let _ = run_frame(
            vec![egui::Event::PointerButton {
                pos: Pos2::new(500.0, 500.0),
                button: PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            &mut playback,
            &mut tl_state,
        );
        for step in 0..30 {
            h = run_frame(
                vec![egui::Event::PointerMoved(Pos2::new(
                    300.0 + step as f32 * 8.0,
                    250.0,
                ))],
                &mut playback,
                &mut tl_state,
            );
        }
        assert!(
            (h - dragged_h).abs() <= 2.0,
            "timeline panel snapped back after release/mouse move: expected ~{dragged_h}, got {h}"
        );

        // Also verify dragging DOWN to 200.0 holds without snapping back
        let top_y = 900.0 - h;
        let _ = run_frame(
            vec![
                egui::Event::PointerMoved(Pos2::new(500.0, top_y)),
                egui::Event::PointerButton {
                    pos: Pos2::new(500.0, top_y),
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            &mut playback,
            &mut tl_state,
        );
        let shrunk_h = run_frame(
            vec![egui::Event::PointerMoved(Pos2::new(500.0, 700.0))],
            &mut playback,
            &mut tl_state,
        );
        assert!(
            (shrunk_h - 200.0).abs() <= 3.0,
            "shrunk height mismatch: {shrunk_h}"
        );
        let _ = run_frame(
            vec![egui::Event::PointerButton {
                pos: Pos2::new(500.0, 700.0),
                button: PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            &mut playback,
            &mut tl_state,
        );
        for step in 0..30 {
            h = run_frame(
                vec![egui::Event::PointerMoved(Pos2::new(
                    200.0 + step as f32 * 6.0,
                    300.0,
                ))],
                &mut playback,
                &mut tl_state,
            );
        }
        assert!(
            (h - shrunk_h).abs() <= 2.0,
            "timeline panel snapped back after shrink/mouse move: expected ~{shrunk_h}, got {h}"
        );
    }

    #[test]
    fn snap_clip_move_excludes_linked_and_snaps_right_edge() {
        let mut proj = Project::new("snap_test");
        let link = kadr_core::LinkId::new();
        let asset_id = MediaId::new();
        let mut v_clip = kadr_core::Clip::new(
            asset_id,
            kadr_core::StreamIndex(0),
            Time::from_secs_f64(2.0),
            Time::ZERO,
            Time::from_secs_f64(2.0),
        );
        v_clip.link = Some(link);
        let v_id = v_clip.id;
        let mut a_clip = kadr_core::Clip::new(
            asset_id,
            kadr_core::StreamIndex(1),
            Time::from_secs_f64(2.0),
            Time::ZERO,
            Time::from_secs_f64(2.0),
        );
        a_clip.link = Some(link);
        let a_id = a_clip.id;
        let other = kadr_core::Clip::new(
            asset_id,
            kadr_core::StreamIndex(0),
            Time::from_secs_f64(10.0),
            Time::ZERO,
            Time::from_secs_f64(2.0),
        );
        let other_id = other.id;
        proj.timeline.video_tracks[0].clips.push(v_clip);
        proj.timeline.video_tracks[0].clips.push(other);
        proj.timeline.audio_tracks[0].clips.push(a_clip);

        // Moving slightly off 2.0s must NOT snap to our own linked audio clip at 2.0s.
        let (snapped, line) = snap_clip_move(2.04, 2.0, 50.0, &proj, &[v_id, a_id], 100.0);
        assert!(line.is_none(), "unexpected snap to linked clip: {line:?}");
        assert!((snapped - 2.04).abs() < 1e-6);

        // Moving so right edge is near 10.0s (raw_start = 7.97 -> raw_end = 9.97) snaps right edge to 10.0s -> start = 8.0s.
        let (snapped_r, line_r) = snap_clip_move(7.97, 2.0, 50.0, &proj, &[v_id, a_id], 100.0);
        assert_eq!(line_r, Some(10.0));
        assert!((snapped_r - 8.0).abs() < 1e-6);

        // Group move excluding `other_id` must NOT self-snap onto `other` at 10.0s.
        let (snapped_g, line_g) =
            snap_clip_move(7.97, 2.0, 50.0, &proj, &[v_id, a_id, other_id], 100.0);
        assert!(line_g.is_none(), "unexpected group self-snap: {line_g:?}");
        assert!((snapped_g - 7.97).abs() < 1e-6);
    }

    #[test]
    fn snap_time_snaps_to_markers() {
        let mut proj = Project::new("marker_snap");
        proj.timeline.markers.push(kadr_core::Marker::timeline(
            Time::from_secs_f64(4.5),
            "Scene 2",
            MarkerColor::Yellow,
        ));
        let (snapped, line) = snap_time(4.53, 0.0, &proj, &[], None, 100.0);
        assert_eq!(line, Some(4.5));
        assert!((snapped - 4.5).abs() < 1e-6);
    }

    #[test]
    fn follow_playhead_auto_scrolls_on_page_turn_and_respects_toggle_and_drags() {
        let mut st = TimelineViewState {
            px_per_sec: 100.0,
            scroll_secs: 0.0,
            follow_playhead: true,
            ..Default::default()
        };

        // Inside viewport (0..8.8s of 10s visible): no scroll change
        assert!(!apply_follow_playhead_scroll(&mut st, 5.0, 10.0, true));
        assert_eq!(st.scroll_secs, 0.0);

        // Paused even past right edge: no scroll change
        assert!(!apply_follow_playhead_scroll(&mut st, 12.0, 10.0, false));
        assert_eq!(st.scroll_secs, 0.0);

        // Playing past 88% trigger (9.0s > 8.8s): page-turns so playhead sits near 12% left margin (9.0 - 1.2 = 7.8s)
        assert!(apply_follow_playhead_scroll(&mut st, 9.0, 10.0, true));
        assert!((st.scroll_secs - 7.8).abs() < 1e-4);

        // Playhead jumps behind viewport left edge (e.g. loop/seek to 2.0s while playing): scrolls back
        assert!(apply_follow_playhead_scroll(&mut st, 2.0, 10.0, true));
        assert!((st.scroll_secs - 0.8).abs() < 1e-4);

        // Disabled follow_playhead toggle: no auto-scroll
        st.follow_playhead = false;
        assert!(!apply_follow_playhead_scroll(&mut st, 25.0, 10.0, true));
        assert!((st.scroll_secs - 0.8).abs() < 1e-4);

        // Active pan drag suppresses auto-scroll even when follow_playhead is true
        st.follow_playhead = true;
        st.pan_drag = Some((100.0, st.scroll_secs));
        assert!(!apply_follow_playhead_scroll(&mut st, 25.0, 10.0, true));
    }
}

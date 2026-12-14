use super::state::{ActiveTimelineDrag, TimelineViewState, TrackSlot};
use crate::i18n::Language;
use crate::panels::{AppAction, DragAssetPayload, DragTransitionPayload, EditTool};
use egui::{Color32, CornerRadius, CursorIcon, PointerButton, Pos2, Rect, Stroke, Vec2};
use kadr_core::{
    AddTransition, Clip, ClipId, ClipMove, MoveClips, Project, RippleTrim, RollingEdit, SlideClip,
    SlipClip, Time, TrackId, TrackKind, TrimClip, TrimEdge,
};
use std::collections::BTreeSet;

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_clip_body_drag(
    ui: &egui::Ui,
    b_resp: &egui::Response,
    clip: &Clip,
    slot_id: TrackId,
    trk_kind: TrackKind,
    x0: f32,
    canvas_left: f32,
    playhead: Time,
    project: &Project,
    track_slots: &[TrackSlot],
    selected_clips: &BTreeSet<ClipId>,
    edit_tool: EditTool,
    state: &mut TimelineViewState,
    actions: &mut Vec<AppAction>,
) {
    // Body drag dispatch by EditTool (Select/Move, Slip, Slide)
    if b_resp.drag_started_by(PointerButton::Primary)
        && state.pan_drag.is_none()
        && state.hscroll_drag.is_none()
    {
        let grab_x = b_resp.interact_pointer_pos().map(|p| p.x).unwrap_or(x0);
        match edit_tool {
            EditTool::Slip => {
                actions.push(AppAction::SelectClip(Some(clip.id)));
                state.active_drag = Some(ActiveTimelineDrag::Slip {
                    clip_id: clip.id,
                    anchor_x: grab_x,
                    preview_delta: Time::ZERO,
                });
            }
            EditTool::Slide => {
                actions.push(AppAction::SelectClip(Some(clip.id)));
                state.active_drag = Some(ActiveTimelineDrag::Slide {
                    clip_id: clip.id,
                    anchor_x: grab_x,
                    orig_start: clip.timeline_start,
                    preview_delta: Time::ZERO,
                    snap_secs: None,
                });
            }
            EditTool::Select | EditTool::Ripple | EditTool::Rolling => {
                let group_ids = if selected_clips.contains(&clip.id) && selected_clips.len() > 1 {
                    selected_clips.iter().copied().collect()
                } else {
                    actions.push(AppAction::SelectClip(Some(clip.id)));
                    vec![clip.id]
                };
                state.active_drag = Some(ActiveTimelineDrag::Move {
                    clip_id: clip.id,
                    group_ids,
                    orig_track: slot_id,
                    orig_start: clip.timeline_start,
                    grab_offset_secs: (grab_x - x0) / state.px_per_sec,
                    preview_track: slot_id,
                    preview_start: clip.timeline_start,
                    snap_secs: None,
                });
            }
        }
    }

    let px_per_sec = state.px_per_sec;
    let scroll_secs = state.scroll_secs;
    if b_resp.dragged_by(PointerButton::Primary)
        && let Some(ptr) = ui.ctx().pointer_interact_pos()
    {
        match &mut state.active_drag {
            Some(ActiveTimelineDrag::Move {
                clip_id,
                group_ids,
                orig_start,
                grab_offset_secs,
                preview_track,
                preview_start,
                snap_secs,
                ..
            }) if *clip_id == clip.id => {
                let raw_x_secs = ((ptr.x - canvas_left) / px_per_sec + scroll_secs).max(0.0) as f64;
                let unlinked = ui.input(|i| i.modifiers.alt);
                // Compute earliest clip start in the moved group (including linked
                // siblings when !unlinked) so the whole group stops together at t = 0
                // without collapsing clips onto each other.
                let mut excluded_clips: Vec<ClipId> = Vec::with_capacity(group_ids.len() + 2);
                let mut min_group_start = *orig_start;
                for &gid in group_ids.iter() {
                    if !excluded_clips.contains(&gid) {
                        excluded_clips.push(gid);
                    }
                    if let Some((_, gclip)) = project.timeline.find_clip(gid) {
                        if gclip.timeline_start < min_group_start {
                            min_group_start = gclip.timeline_start;
                        }
                        if !unlinked && let Some(link) = gclip.link {
                            for (_, sib_id) in project.timeline.linked_clip_ids(link) {
                                if !excluded_clips.contains(&sib_id) {
                                    excluded_clips.push(sib_id);
                                }
                                if let Some((_, sclip)) = project.timeline.find_clip(sib_id)
                                    && sclip.timeline_start < min_group_start
                                {
                                    min_group_start = sclip.timeline_start;
                                }
                            }
                        }
                    }
                }
                let min_allowed_start = Time((*orig_start - min_group_start).0.max(0));
                let min_allowed_s = min_allowed_start.as_secs_f64();
                let raw_s = (raw_x_secs - *grab_offset_secs as f64).max(min_allowed_s);
                let (snapped, mut snap_line) = snap_clip_move(
                    raw_s,
                    clip.duration.as_secs_f64(),
                    playhead.as_secs_f64(),
                    project,
                    &excluded_clips,
                    px_per_sec,
                );
                let clamped_start = Time(Time::from_secs_f64(snapped).0.max(min_allowed_start.0));
                if clamped_start.as_secs_f64() > snapped + 1e-6 {
                    snap_line = None;
                }
                *preview_start = clamped_start;
                *snap_secs = snap_line;
                if let Some(target_slot) = track_slots
                    .iter()
                    .find(|s| s.kind == trk_kind && !s.locked && s.rect.y_range().contains(ptr.y))
                {
                    *preview_track = target_slot.id;
                }
            }
            Some(ActiveTimelineDrag::Slip {
                clip_id,
                anchor_x,
                preview_delta,
            }) if *clip_id == clip.id => {
                ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                let dx_secs = (ptr.x - *anchor_x) as f64 / px_per_sec.max(1.0) as f64;
                *preview_delta = Time::from_secs_f64(dx_secs);
            }
            Some(ActiveTimelineDrag::Slide {
                clip_id,
                anchor_x,
                orig_start,
                preview_delta,
                snap_secs,
            }) if *clip_id == clip.id => {
                ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                let dx_secs = (ptr.x - *anchor_x) as f64 / px_per_sec.max(1.0) as f64;
                let raw_start = (orig_start.as_secs_f64() + dx_secs).max(0.0);
                *preview_delta = Time::from_secs_f64(raw_start) - *orig_start;
                *snap_secs = None;
            }
            _ => {}
        }
    }

    if b_resp.drag_stopped_by(PointerButton::Primary) {
        let unlinked = ui.input(|i| i.modifiers.alt);
        match state.active_drag.take() {
            Some(ActiveTimelineDrag::Move {
                clip_id,
                group_ids,
                orig_track,
                orig_start,
                preview_track,
                preview_start,
                ..
            }) if clip_id == clip.id => {
                if preview_track != orig_track || preview_start != orig_start {
                    let mut min_group_start = orig_start;
                    for &gid in &group_ids {
                        if let Some((_, gclip)) = project.timeline.find_clip(gid) {
                            if gclip.timeline_start < min_group_start {
                                min_group_start = gclip.timeline_start;
                            }
                            if !unlinked && let Some(link) = gclip.link {
                                for (_, sib_id) in project.timeline.linked_clip_ids(link) {
                                    if let Some((_, sclip)) = project.timeline.find_clip(sib_id)
                                        && sclip.timeline_start < min_group_start
                                    {
                                        min_group_start = sclip.timeline_start;
                                    }
                                }
                            }
                        }
                    }
                    let delta = Time((preview_start - orig_start).0.max(-min_group_start.0));
                    let mut moves = Vec::with_capacity(group_ids.len());
                    if group_ids.len() <= 1 {
                        moves.push(ClipMove {
                            clip_id,
                            new_track: preview_track,
                            new_start: Time((orig_start + delta).0.max(0)),
                        });
                    } else {
                        for gid in group_ids {
                            if let Some((gtrk, gclip)) = project.timeline.find_clip(gid) {
                                let new_trk = if gid == clip_id {
                                    preview_track
                                } else {
                                    gtrk.id
                                };
                                let new_s = Time((gclip.timeline_start + delta).0.max(0));
                                moves.push(ClipMove {
                                    clip_id: gid,
                                    new_track: new_trk,
                                    new_start: new_s,
                                });
                            }
                        }
                    }
                    actions.push(AppAction::ExecuteCommand(Box::new(MoveClips::new(
                        moves, unlinked,
                    ))));
                }
            }
            Some(ActiveTimelineDrag::Slip {
                clip_id,
                preview_delta,
                ..
            }) if clip_id == clip.id => {
                if preview_delta != Time::ZERO {
                    actions.push(AppAction::ExecuteCommand(Box::new(SlipClip::new(
                        clip_id,
                        preview_delta,
                        unlinked,
                    ))));
                }
            }
            Some(ActiveTimelineDrag::Slide {
                clip_id,
                preview_delta,
                ..
            }) if clip_id == clip.id => {
                if preview_delta != Time::ZERO {
                    actions.push(AppAction::ExecuteCommand(Box::new(SlideClip::new(
                        clip_id,
                        preview_delta,
                        unlinked,
                    ))));
                }
            }
            other => {
                state.active_drag = other;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_marquee_selection(
    ui: &egui::Ui,
    bg_resp: &egui::Response,
    painter: &egui::Painter,
    any_clip_interacted: bool,
    primary_down: bool,
    ptr_pos: Option<Pos2>,
    selected_clips: &BTreeSet<ClipId>,
    rendered_clip_rects: &[(ClipId, Rect)],
    state: &mut TimelineViewState,
    actions: &mut Vec<AppAction>,
) {
    if !any_clip_interacted && state.pan_drag.is_none() && state.hscroll_drag.is_none() {
        if bg_resp.clicked_by(PointerButton::Primary)
            && !ui.input(|i| i.modifiers.shift || i.modifiers.ctrl || i.modifiers.command)
        {
            actions.push(AppAction::SelectClip(None));
        }
        if bg_resp.drag_started_by(PointerButton::Primary)
            && state.active_drag.is_none()
            && let Some(pos) = bg_resp.interact_pointer_pos()
        {
            let additive = ui.input(|i| i.modifiers.shift);
            state.active_drag = Some(ActiveTimelineDrag::Marquee {
                start: pos,
                current: pos,
                additive,
            });
        }
    }
    if let Some(ActiveTimelineDrag::Marquee {
        start,
        current,
        additive,
    }) = &mut state.active_drag
    {
        if primary_down {
            if let Some(pos) = ptr_pos {
                *current = pos;
            }
            let mrect = Rect::from_two_pos(*start, *current);
            painter.rect_filled(
                mrect,
                CornerRadius::same(2),
                Color32::from_rgba_unmultiplied(56, 189, 248, 45),
            );
            painter.rect_stroke(
                mrect,
                CornerRadius::same(2),
                Stroke::new(1.2, Color32::from_rgb(56, 189, 248)),
                egui::StrokeKind::Inside,
            );
        } else {
            let mrect = Rect::from_two_pos(*start, *current);
            let add_mode = *additive;
            let mut hits: Vec<ClipId> = if add_mode {
                selected_clips.iter().copied().collect()
            } else {
                Vec::new()
            };
            for (cid, crect) in rendered_clip_rects {
                if mrect.intersects(*crect) && !hits.contains(cid) {
                    hits.push(*cid);
                }
            }
            actions.push(AppAction::SelectClips(hits));
            state.active_drag = None;
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_trim_drag(
    ui: &egui::Ui,
    resp: &egui::Response,
    clip: &Clip,
    edge: TrimEdge,
    ripple: bool,
    canvas_left: f32,
    playhead: Time,
    project: &Project,
    state: &mut TimelineViewState,
    actions: &mut Vec<AppAction>,
) {
    if resp.drag_started_by(PointerButton::Primary)
        && state.pan_drag.is_none()
        && state.hscroll_drag.is_none()
    {
        actions.push(AppAction::SelectClip(Some(clip.id)));
        state.active_drag = Some(ActiveTimelineDrag::Trim {
            clip_id: clip.id,
            edge,
            ripple,
            orig_start: clip.timeline_start,
            orig_dur: clip.duration,
            preview_delta: Time::ZERO,
            snap_secs: None,
        });
    }
    let px_per_sec = state.px_per_sec;
    let scroll_secs = state.scroll_secs;
    if resp.dragged_by(PointerButton::Primary)
        && let Some(ActiveTimelineDrag::Trim {
            clip_id,
            edge: d_edge,
            orig_start,
            orig_dur,
            preview_delta,
            snap_secs,
            ..
        }) = &mut state.active_drag
        && *clip_id == clip.id
        && *d_edge == edge
        && let Some(ptr) = ui.ctx().pointer_interact_pos()
    {
        let target_s = ((ptr.x - canvas_left) / px_per_sec + scroll_secs).max(0.0) as f64;
        let exclude_link = if ui.input(|i| i.modifiers.alt) {
            None
        } else {
            clip.link
        };
        let (snapped_s, snap_line) = snap_time(
            target_s,
            playhead.as_secs_f64(),
            project,
            &[clip.id],
            exclude_link,
            px_per_sec,
        );
        *snap_secs = snap_line;
        let anchor = match edge {
            TrimEdge::Left => *orig_start,
            TrimEdge::Right => *orig_start + *orig_dur,
        };
        *preview_delta = Time::from_secs_f64(snapped_s) - anchor;
    }
    if resp.drag_stopped_by(PointerButton::Primary)
        && let Some(ActiveTimelineDrag::Trim {
            clip_id,
            edge: d_edge,
            ripple: is_ripple,
            preview_delta,
            ..
        }) = state.active_drag.take()
        && preview_delta != Time::ZERO
    {
        let unlinked = ui.input(|i| i.modifiers.alt);
        if is_ripple {
            actions.push(AppAction::ExecuteCommand(Box::new(RippleTrim::new(
                clip_id,
                d_edge,
                preview_delta,
                unlinked,
            ))));
        } else {
            actions.push(AppAction::ExecuteCommand(Box::new(TrimClip::new(
                clip_id,
                d_edge,
                preview_delta,
                unlinked,
            ))));
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_rolling_drag(
    ui: &egui::Ui,
    resp: &egui::Response,
    track_id: TrackId,
    left_clip_id: ClipId,
    right_clip_id: ClipId,
    orig_junction: Time,
    canvas_left: f32,
    playhead: Time,
    project: &Project,
    state: &mut TimelineViewState,
    actions: &mut Vec<AppAction>,
) {
    if resp.drag_started_by(PointerButton::Primary)
        && state.pan_drag.is_none()
        && state.hscroll_drag.is_none()
    {
        state.active_drag = Some(ActiveTimelineDrag::Rolling {
            track_id,
            left_clip_id,
            right_clip_id,
            orig_junction,
            preview_delta: Time::ZERO,
            snap_secs: None,
        });
    }
    let px_per_sec = state.px_per_sec;
    let scroll_secs = state.scroll_secs;
    if resp.dragged_by(PointerButton::Primary)
        && let Some(ActiveTimelineDrag::Rolling {
            left_clip_id: lid,
            right_clip_id: rid,
            orig_junction: junc,
            preview_delta,
            snap_secs,
            ..
        }) = &mut state.active_drag
        && *lid == left_clip_id
        && *rid == right_clip_id
        && let Some(ptr) = ui.ctx().pointer_interact_pos()
    {
        let target_s = ((ptr.x - canvas_left) / px_per_sec + scroll_secs).max(0.0) as f64;
        let (snapped_s, snap_line) = snap_time(
            target_s,
            playhead.as_secs_f64(),
            project,
            &[left_clip_id, right_clip_id],
            None,
            px_per_sec,
        );
        *snap_secs = snap_line;
        *preview_delta = Time::from_secs_f64(snapped_s) - *junc;
    }
    if resp.drag_stopped_by(PointerButton::Primary)
        && let Some(ActiveTimelineDrag::Rolling {
            track_id: tid,
            left_clip_id: lid,
            right_clip_id: rid,
            preview_delta,
            ..
        }) = state.active_drag.take()
        && preview_delta != Time::ZERO
    {
        let unlinked = ui.input(|i| i.modifiers.alt);
        actions.push(AppAction::ExecuteCommand(Box::new(RollingEdit::new(
            tid,
            lid,
            rid,
            preview_delta,
            unlinked,
        ))));
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_external_drops(
    ui: &egui::Ui,
    project: &Project,
    track_slots: &[TrackSlot],
    painter: &egui::Painter,
    canvas_left: f32,
    state: &TimelineViewState,
    lang: Language,
    actions: &mut Vec<AppAction>,
    active_snap_secs: &mut Option<f64>,
) {
    if !ui.is_enabled() {
        return;
    }
    let Some(ptr) = ui
        .ctx()
        .pointer_interact_pos()
        .or_else(|| ui.ctx().pointer_hover_pos())
    else {
        return;
    };
    let released = ui.input(|i| i.pointer.any_released());

    if let Some(asset_payload) = egui::DragAndDrop::payload::<DragAssetPayload>(ui.ctx()) {
        if let Some(slot) = track_slots.iter().find(|s| s.rect.contains(ptr)) {
            let t_s = state.x_to_secs(ptr.x, canvas_left);
            let x = state.time_to_x(Time::from_secs_f64(t_s), canvas_left);
            painter.line_segment(
                [
                    Pos2::new(x, slot.rect.top()),
                    Pos2::new(x, slot.rect.bottom()),
                ],
                Stroke::new(2.5, Color32::from_rgb(56, 189, 248)),
            );
            *active_snap_secs = Some(t_s);
            if released
                && let Some(payload) = egui::DragAndDrop::take_payload::<DragAssetPayload>(ui.ctx())
            {
                actions.push(AppAction::AddAssetToTimeline {
                    asset_id: payload.0,
                    target_track: Some(slot.id),
                    at_time: Some(Time::from_secs_f64(t_s)),
                });
            }
        }
        let _ = asset_payload;
    }

    if let Some(tr_payload) = egui::DragAndDrop::payload::<DragTransitionPayload>(ui.ctx()) {
        // Find nearest adjacent junction on hovered track
        if let Some(slot) = track_slots.iter().find(|s| s.rect.contains(ptr))
            && let Some(trk) = project.timeline.find_track(slot.id)
        {
            let mut best: Option<(f32, usize, f32)> = None;
            for i in 0..trk.clips.len().saturating_sub(1) {
                let left = &trk.clips[i];
                let right = &trk.clips[i + 1];
                if left.timeline_end() == right.timeline_start {
                    let jx = state.time_to_x(left.timeline_end(), canvas_left);
                    let dist = (ptr.x - jx).abs();
                    if dist <= 26.0 && best.is_none_or(|(bd, _, _)| dist < bd) {
                        best = Some((dist, i, jx));
                    }
                }
            }
            if let Some((_, idx, jx)) = best {
                painter.rect_filled(
                    Rect::from_center_size(
                        Pos2::new(jx, slot.rect.center().y),
                        Vec2::new(24.0, slot.rect.height() - 10.0),
                    ),
                    CornerRadius::same(4),
                    Color32::from_rgba_unmultiplied(250, 204, 21, 140),
                );
                if released
                    && let Some(payload) =
                        egui::DragAndDrop::take_payload::<DragTransitionPayload>(ui.ctx())
                {
                    let left_id = trk.clips[idx].id;
                    let right_id = trk.clips[idx + 1].id;
                    if trk.max_transition_duration(idx, &project.media).is_some() {
                        actions.push(AppAction::ExecuteCommand(Box::new(AddTransition::new(
                            trk.id,
                            left_id,
                            right_id,
                            payload.0,
                            Time::from_secs_f64(0.5),
                        ))));
                    } else {
                        actions.push(AppAction::SetStatus(
                            lang.t(
                                "Insufficient clip handles for transition — trim edges inward first",
                                "Недостаточно запаса клипов для перехода — сначала подрежьте края",
                            )
                            .into(),
                        ));
                    }
                }
            }
        }
        let _ = tr_payload;
    }
}

pub(super) fn snap_time(
    candidate_secs: f64,
    playhead_secs: f64,
    project: &Project,
    exclude_clips: &[ClipId],
    exclude_link: Option<kadr_core::LinkId>,
    px_per_sec: f32,
) -> (f64, Option<f64>) {
    let thresh = (8.0 / px_per_sec.max(1.0)) as f64;
    let mut best_dist = thresh;
    let mut best = None;

    let mut check = |s: f64| {
        let d = (candidate_secs - s).abs();
        if d < best_dist {
            best_dist = d;
            best = Some(s);
        }
    };

    check(0.0);
    check(playhead_secs);
    // Snap to timeline and clip markers
    for (mt, m) in project.timeline.resolved_markers() {
        if let Some(mcid) = m.clip_id
            && exclude_clips.contains(&mcid)
        {
            continue;
        }
        check(mt.as_secs_f64());
    }
    let win_t0 = Time::from_secs_f64((candidate_secs - thresh).max(0.0));
    let win_t1 = Time::from_secs_f64(candidate_secs + thresh + 1e-6);
    for trk in project.timeline.all_tracks() {
        let range = trk.visible_clip_range(win_t0, win_t1);
        let lo = range.start.saturating_sub(1);
        let hi = range.end.min(trk.clips.len());
        for c in &trk.clips[lo..hi] {
            if exclude_clips.contains(&c.id) {
                continue;
            }
            if exclude_link.is_some() && c.link == exclude_link {
                continue;
            }
            check(c.timeline_start.as_secs_f64());
            check(c.timeline_end().as_secs_f64());
        }
    }

    match best {
        Some(s) => (s, Some(s)),
        None => (candidate_secs, None),
    }
}

pub(super) fn snap_clip_move(
    raw_start_secs: f64,
    clip_dur_secs: f64,
    playhead_secs: f64,
    project: &Project,
    exclude_clips: &[ClipId],
    px_per_sec: f32,
) -> (f64, Option<f64>) {
    let (left_snapped, left_line) = snap_time(
        raw_start_secs,
        playhead_secs,
        project,
        exclude_clips,
        None,
        px_per_sec,
    );
    let raw_end_secs = raw_start_secs + clip_dur_secs;
    let (right_snapped, right_line) = snap_time(
        raw_end_secs,
        playhead_secs,
        project,
        exclude_clips,
        None,
        px_per_sec,
    );

    match (left_line, right_line) {
        (Some(ll), Some(rl)) => {
            let dl = (raw_start_secs - ll).abs();
            let dr = (raw_end_secs - rl).abs();
            if dl <= dr {
                (left_snapped, Some(ll))
            } else {
                ((right_snapped - clip_dur_secs).max(0.0), Some(rl))
            }
        }
        (Some(ll), None) => (left_snapped, Some(ll)),
        (None, Some(rl)) => ((right_snapped - clip_dur_secs).max(0.0), Some(rl)),
        (None, None) => (raw_start_secs, None),
    }
}

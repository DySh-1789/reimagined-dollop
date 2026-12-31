use super::TimelineCtx;
use super::state::{
    AUDIO_GAIN_MAX_DB, AUDIO_GAIN_MIN_DB, ActiveTimelineDrag, TimelineViewState, TrackSlot,
    max_audio_fade_for_clip,
};
use crate::panels::{AppAction, DragAssetPayload, DragTransitionPayload, EditTool};
use egui::{Color32, CornerRadius, CursorIcon, PointerButton, Pos2, Rect, Stroke, Vec2};
use kadr_core::{
    AddTransition, Clip, ClipId, ClipMove, ClipPropsSnapshot, MoveClips, Project, RippleTrim,
    RollingEdit, SetClipProps, SlideClip, SlipClip, Time, TrackId, TrimClip, TrimEdge,
};

/// Computes the earliest timeline start across `group_ids` (plus linked siblings when `!unlinked`)
/// and returns `(min_group_start, excluded_clip_ids)` for snap/zero-clamp calculations.
fn compute_group_move_bounds(
    project: &Project,
    group_ids: &[ClipId],
    orig_start: Time,
    unlinked: bool,
) -> (Time, Vec<ClipId>) {
    let mut excluded_clips: Vec<ClipId> = Vec::with_capacity(group_ids.len() + 2);
    let mut min_group_start = orig_start;
    for &gid in group_ids {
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
    (min_group_start, excluded_clips)
}

pub(super) struct DragClipInfo<'a> {
    pub(super) clip: &'a Clip,
    pub(super) slot: &'a TrackSlot,
    pub(super) x0: f32,
}

pub(super) fn handle_clip_body_drag(
    ui: &egui::Ui,
    b_resp: &egui::Response,
    info: &DragClipInfo<'_>,
    track_slots: &[TrackSlot],
    ctx: &TimelineCtx<'_>,
    state: &mut TimelineViewState,
    actions: &mut Vec<AppAction>,
) {
    let clip = info.clip;
    let slot_id = info.slot.id;
    let trk_kind = info.slot.kind;
    let x0 = info.x0;
    let project = ctx.project;

    // Body drag dispatch by EditTool (Select/Move, Slip, Slide)
    if b_resp.drag_started_by(PointerButton::Primary)
        && state.pan_drag.is_none()
        && state.hscroll_drag.is_none()
    {
        let grab_x = b_resp.interact_pointer_pos().map(|p| p.x).unwrap_or(x0);
        match ctx.edit_tool {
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
                let group_ids =
                    if ctx.selected_clips.contains(&clip.id) && ctx.selected_clips.len() > 1 {
                        ctx.selected_clips.iter().copied().collect()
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
                let raw_x_secs =
                    ((ptr.x - ctx.canvas_left) / px_per_sec + scroll_secs).max(0.0) as f64;
                let unlinked = ui.input(|i| i.modifiers.alt);
                let (min_group_start, excluded_clips) =
                    compute_group_move_bounds(project, group_ids, *orig_start, unlinked);
                let min_allowed_start = Time((*orig_start - min_group_start).0.max(0));
                let min_allowed_s = min_allowed_start.as_secs_f64();
                let raw_s = (raw_x_secs - *grab_offset_secs as f64).max(min_allowed_s);
                let (snapped, mut snap_line) = if state.snap_enabled {
                    snap_clip_move(
                        raw_s,
                        clip.duration.as_secs_f64(),
                        ctx.playhead.as_secs_f64(),
                        project,
                        &excluded_clips,
                        px_per_sec,
                    )
                } else {
                    (raw_s, None)
                };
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
                    let (min_group_start, _) =
                        compute_group_move_bounds(project, &group_ids, orig_start, unlinked);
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

pub(super) fn handle_marquee_selection(
    bg_resp: &egui::Response,
    painter: &egui::Painter,
    pointer_info: (bool, bool, Option<Pos2>),
    rendered_clip_rects: &[(ClipId, Rect)],
    ctx: &TimelineCtx<'_>,
    state: &mut TimelineViewState,
    actions: &mut Vec<AppAction>,
) {
    let (any_clip_interacted, primary_down, ptr_pos) = pointer_info;
    if !any_clip_interacted && state.pan_drag.is_none() && state.hscroll_drag.is_none() {
        if bg_resp.clicked_by(PointerButton::Primary)
            && !bg_resp
                .ctx
                .input(|i| i.modifiers.shift || i.modifiers.ctrl || i.modifiers.command)
        {
            actions.push(AppAction::SelectClip(None));
        }
        if bg_resp.drag_started_by(PointerButton::Primary)
            && state.active_drag.is_none()
            && let Some(pos) = bg_resp.interact_pointer_pos()
        {
            let additive = bg_resp.ctx.input(|i| i.modifiers.shift);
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
                ctx.selected_clips.iter().copied().collect()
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

fn clamp_trim_delta(
    project: &Project,
    clip: &Clip,
    edge: TrimEdge,
    ripple: bool,
    raw_delta: Time,
    unlinked: bool,
) -> Time {
    let min_dur = Time::from_millis(40);
    let mut target_ids = vec![clip.id];
    if !unlinked && let Some(link) = clip.link {
        for (_, cid) in project.timeline.linked_clip_ids(link) {
            if !target_ids.contains(&cid) {
                target_ids.push(cid);
            }
        }
    }

    let floor_div_speed = |src: Time, speed: kadr_core::Rational| -> Time {
        if src.0 <= 0 || speed.num <= 0 || speed.den <= 0 {
            return Time::ZERO;
        }
        let ticks = ((src.0 as i128) * (speed.den as i128)) / (speed.num as i128);
        Time(ticks.clamp(0, i64::MAX as i128) as i64)
    };

    let mut min_delta = Time(i64::MIN / 2);
    let mut max_delta = Time(i64::MAX / 2);

    for cid in target_ids {
        let Some((_, c)) = project.timeline.find_clip(cid) else {
            continue;
        };
        let asset = project.media.get(c.source);
        let is_image = asset.is_some_and(|a| a.is_image);
        match edge {
            TrimEdge::Left => {
                // Inward (+delta): keep at least min_dur
                let max_in = (c.duration - min_dur).max(Time::ZERO);
                max_delta = max_delta.min(max_in);
                // Outward (-delta): cannot go before source_in == 0 (or timeline_start == 0 when !ripple)
                if !is_image {
                    let max_out = floor_div_speed(c.source_in, c.speed);
                    min_delta = min_delta.max(Time(-max_out.0));
                }
                if !ripple {
                    min_delta = min_delta.max(Time(-c.timeline_start.0));
                }
            }
            TrimEdge::Right => {
                // Inward (-delta): keep at least min_dur
                let max_in = (c.duration - min_dur).max(Time::ZERO);
                min_delta = min_delta.max(Time(-max_in.0));
                // Outward (+delta): cannot exceed asset.duration
                if !is_image && let Some(a) = asset {
                    let rem_src = a.duration.saturating_sub(c.source_end());
                    let max_out = floor_div_speed(rem_src, c.speed);
                    max_delta = max_delta.min(max_out);
                }
            }
        }
    }

    if min_delta > max_delta {
        Time::ZERO
    } else {
        Time(raw_delta.0.clamp(min_delta.0, max_delta.0))
    }
}

pub(super) fn handle_trim_drag(
    ui: &egui::Ui,
    resp: &egui::Response,
    clip: &Clip,
    edge: TrimEdge,
    ctx: &TimelineCtx<'_>,
    state: &mut TimelineViewState,
    actions: &mut Vec<AppAction>,
) {
    let ripple = ctx.edit_tool == EditTool::Ripple;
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
        let target_s = ((ptr.x - ctx.canvas_left) / px_per_sec + scroll_secs).max(0.0) as f64;
        let exclude_link = if ui.input(|i| i.modifiers.alt) {
            None
        } else {
            clip.link
        };
        let (snapped_s, snap_line) = if state.snap_enabled {
            snap_time(
                target_s,
                ctx.playhead.as_secs_f64(),
                ctx.project,
                &[clip.id],
                exclude_link,
                px_per_sec,
            )
        } else {
            (target_s, None)
        };
        *snap_secs = snap_line;
        let anchor = match edge {
            TrimEdge::Left => *orig_start,
            TrimEdge::Right => *orig_start + *orig_dur,
        };
        let raw_delta = Time::from_secs_f64(snapped_s) - anchor;
        let unlinked = ui.input(|i| i.modifiers.alt);
        *preview_delta = clamp_trim_delta(ctx.project, clip, edge, ripple, raw_delta, unlinked);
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

pub(super) fn handle_rolling_drag(
    ui: &egui::Ui,
    resp: &egui::Response,
    track_id: TrackId,
    junction: (ClipId, ClipId, Time),
    ctx: &TimelineCtx<'_>,
    state: &mut TimelineViewState,
    actions: &mut Vec<AppAction>,
) {
    let (left_clip_id, right_clip_id, orig_junction) = junction;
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
        let target_s = ((ptr.x - ctx.canvas_left) / px_per_sec + scroll_secs).max(0.0) as f64;
        let (snapped_s, snap_line) = if state.snap_enabled {
            snap_time(
                target_s,
                ctx.playhead.as_secs_f64(),
                ctx.project,
                &[left_clip_id, right_clip_id],
                None,
                px_per_sec,
            )
        } else {
            (target_s, None)
        };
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
pub(super) fn handle_audio_fade_drag(
    ui: &egui::Ui,
    resp: &egui::Response,
    track_id: TrackId,
    clip: &Clip,
    clip_rect: Rect,
    is_fade_in: bool,
    state: &mut TimelineViewState,
    actions: &mut Vec<AppAction>,
) {
    let max_fade = max_audio_fade_for_clip(clip.duration);

    if resp.double_clicked() {
        state.active_drag = None;
        let mut dsp = clip.audio_dsp();
        let current = if is_fade_in {
            dsp.fade_in
        } else {
            dsp.fade_out
        };
        if current != Time::ZERO {
            if is_fade_in {
                dsp.fade_in = Time::ZERO;
            } else {
                dsp.fade_out = Time::ZERO;
            }
            actions.push(AppAction::SetClipAudioDsp {
                track_id,
                clip_id: clip.id,
                dsp,
            });
        }
        return;
    }

    if resp.drag_started_by(PointerButton::Primary)
        && state.pan_drag.is_none()
        && state.hscroll_drag.is_none()
    {
        actions.push(AppAction::SelectClip(Some(clip.id)));
        let dsp = clip.audio_dsp();
        state.active_drag = Some(if is_fade_in {
            ActiveTimelineDrag::FadeIn {
                track_id,
                clip_id: clip.id,
                orig_fade: dsp.fade_in,
                preview_fade: dsp.fade_in,
            }
        } else {
            ActiveTimelineDrag::FadeOut {
                track_id,
                clip_id: clip.id,
                orig_fade: dsp.fade_out,
                preview_fade: dsp.fade_out,
            }
        });
    }

    let px_per_sec = state.px_per_sec.max(1.0);
    if resp.dragged_by(PointerButton::Primary)
        && let Some(ptr) = ui.ctx().pointer_interact_pos()
    {
        match &mut state.active_drag {
            Some(ActiveTimelineDrag::FadeIn {
                clip_id,
                preview_fade,
                ..
            }) if is_fade_in && *clip_id == clip.id => {
                let secs = ((ptr.x - clip_rect.left()) / px_per_sec).max(0.0) as f64;
                *preview_fade = Time::from_secs_f64(secs).min(max_fade);
            }
            Some(ActiveTimelineDrag::FadeOut {
                clip_id,
                preview_fade,
                ..
            }) if !is_fade_in && *clip_id == clip.id => {
                let secs = ((clip_rect.right() - ptr.x) / px_per_sec).max(0.0) as f64;
                *preview_fade = Time::from_secs_f64(secs).min(max_fade);
            }
            _ => {}
        }
    }

    if resp.drag_stopped_by(PointerButton::Primary) {
        match state.active_drag.take() {
            Some(ActiveTimelineDrag::FadeIn {
                track_id: tid,
                clip_id,
                orig_fade,
                preview_fade,
            }) if is_fade_in && clip_id == clip.id => {
                if preview_fade != orig_fade {
                    let mut dsp = clip.audio_dsp();
                    dsp.fade_in = preview_fade;
                    actions.push(AppAction::SetClipAudioDsp {
                        track_id: tid,
                        clip_id,
                        dsp,
                    });
                }
            }
            Some(ActiveTimelineDrag::FadeOut {
                track_id: tid,
                clip_id,
                orig_fade,
                preview_fade,
            }) if !is_fade_in && clip_id == clip.id => {
                if preview_fade != orig_fade {
                    let mut dsp = clip.audio_dsp();
                    dsp.fade_out = preview_fade;
                    actions.push(AppAction::SetClipAudioDsp {
                        track_id: tid,
                        clip_id,
                        dsp,
                    });
                }
            }
            other => {
                state.active_drag = other;
            }
        }
    }
}

pub(super) fn handle_audio_volume_drag(
    ui: &egui::Ui,
    resp: &egui::Response,
    clip: &Clip,
    default_y: f32,
    state: &mut TimelineViewState,
    actions: &mut Vec<AppAction>,
) {
    if resp.double_clicked() {
        state.active_drag = None;
        if clip.audio.gain_db.abs() > 1e-4 {
            let mut snap = ClipPropsSnapshot::from_clip(clip);
            snap.audio.gain_db = 0.0;
            actions.push(AppAction::ExecuteCommand(Box::new(SetClipProps::new(
                clip.id, snap, None,
            ))));
        }
        return;
    }

    if resp.drag_started_by(PointerButton::Primary)
        && state.pan_drag.is_none()
        && state.hscroll_drag.is_none()
    {
        let start_y = resp
            .interact_pointer_pos()
            .map(|p| p.y)
            .unwrap_or(default_y);
        actions.push(AppAction::SelectClip(Some(clip.id)));
        state.active_drag = Some(ActiveTimelineDrag::VolumeDrag {
            clip_id: clip.id,
            orig_gain_db: clip.audio.gain_db,
            preview_gain_db: clip.audio.gain_db,
            start_y,
        });
    }

    if resp.dragged_by(PointerButton::Primary)
        && let Some(ActiveTimelineDrag::VolumeDrag {
            clip_id,
            orig_gain_db,
            preview_gain_db,
            start_y,
        }) = &mut state.active_drag
        && *clip_id == clip.id
        && let Some(ptr) = ui.ctx().pointer_interact_pos()
    {
        let fine = ui.input(|i| i.modifiers.shift);
        let db_per_px = if fine { 0.08 } else { 0.35 };
        let dy = ptr.y - *start_y;
        let mut next_db =
            (*orig_gain_db - dy * db_per_px).clamp(AUDIO_GAIN_MIN_DB, AUDIO_GAIN_MAX_DB);
        if !fine && next_db.abs() < 0.3 {
            next_db = 0.0;
        }
        *preview_gain_db = next_db;
    }

    if resp.drag_stopped_by(PointerButton::Primary) {
        match state.active_drag.take() {
            Some(ActiveTimelineDrag::VolumeDrag {
                clip_id,
                orig_gain_db,
                preview_gain_db,
                ..
            }) if clip_id == clip.id => {
                if (preview_gain_db - orig_gain_db).abs() > 1e-4 {
                    let mut snap = ClipPropsSnapshot::from_clip(clip);
                    snap.audio.gain_db = preview_gain_db;
                    actions.push(AppAction::ExecuteCommand(Box::new(SetClipProps::new(
                        clip_id, snap, None,
                    ))));
                }
            }
            other => {
                state.active_drag = other;
            }
        }
    }
}

pub(super) fn handle_external_drops(
    ui: &egui::Ui,
    painter: &egui::Painter,
    track_slots: &[TrackSlot],
    ctx: &TimelineCtx<'_>,
    state: &TimelineViewState,
    actions: &mut Vec<AppAction>,
    active_snap_secs: &mut Option<f64>,
) {
    let project = ctx.project;
    let canvas_left = ctx.canvas_left;
    let lang = ctx.lang;
    if !ui.is_enabled() || !ui.rect_contains_pointer(ctx.visible_canvas_rect) {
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
        if let Some(slot) = track_slots
            .iter()
            .find(|s| s.rect.intersect(ctx.visible_canvas_rect).contains(ptr))
        {
            let raw_s = state.x_to_secs(ptr.x, canvas_left);
            let (t_s, snap_line) = if state.snap_enabled && !ui.input(|i| i.modifiers.alt) {
                snap_time(
                    raw_s,
                    ctx.playhead.as_secs_f64(),
                    project,
                    &[],
                    None,
                    state.px_per_sec,
                )
            } else {
                (raw_s, None)
            };
            let drop_time = Time::from_secs_f64(t_s.max(0.0));
            let x = state.time_to_x(drop_time, canvas_left);
            painter.line_segment(
                [
                    Pos2::new(x, slot.rect.top()),
                    Pos2::new(x, slot.rect.bottom()),
                ],
                Stroke::new(2.5, Color32::from_rgb(56, 189, 248)),
            );
            *active_snap_secs = snap_line;
            if released
                && let Some(payload) = egui::DragAndDrop::take_payload::<DragAssetPayload>(ui.ctx())
            {
                actions.push(AppAction::AddAssetToTimeline {
                    asset_id: payload.0,
                    target_track: Some(slot.id),
                    at_time: Some(drop_time),
                });
            }
        }
        let _ = asset_payload;
    }

    if let Some(tr_payload) = egui::DragAndDrop::payload::<DragTransitionPayload>(ui.ctx()) {
        // Find nearest adjacent junction on hovered track
        if let Some(slot) = track_slots
            .iter()
            .find(|s| s.rect.intersect(ctx.visible_canvas_rect).contains(ptr))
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
                let min_clip_dur = Time::from_millis(160);
                let left = &trk.clips[idx];
                let right = &trk.clips[idx + 1];
                let has_existing_handles =
                    trk.max_transition_duration(idx, &project.media).is_some();
                let can_auto_trim = !slot.locked
                    && (has_existing_handles
                        || (left.duration >= min_clip_dur && right.duration >= min_clip_dur));
                if can_auto_trim {
                    painter.rect_filled(
                        Rect::from_center_size(
                            Pos2::new(jx, slot.rect.center().y),
                            Vec2::new(24.0, slot.rect.height() - 10.0),
                        ),
                        CornerRadius::same(4),
                        Color32::from_rgba_unmultiplied(250, 204, 21, 140),
                    );
                }
                if released
                    && let Some(payload) =
                        egui::DragAndDrop::take_payload::<DragTransitionPayload>(ui.ctx())
                {
                    let left_id = left.id;
                    let right_id = right.id;
                    if can_auto_trim {
                        actions.push(AppAction::ExecuteCommand(Box::new(
                            AddTransition::new_auto_trim(
                                slot.id,
                                left_id,
                                right_id,
                                payload.0,
                                Time::from_secs_f64(0.5),
                            ),
                        )));
                    } else if slot.locked {
                        actions.push(AppAction::SetStatus(
                            lang.t("Track is locked", "Дорожка заблокирована").into(),
                        ));
                    } else {
                        actions.push(AppAction::SetStatus(
                            lang.t(
                                "Clips are too short for a transition (need at least 0.16s each)",
                                "Клипы слишком короткие для перехода (нужно минимум 0.16с каждый)",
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

pub(super) fn handle_caption_body_drag(
    ui: &egui::Ui,
    resp: &egui::Response,
    cue: &kadr_core::CaptionCue,
    x0: f32,
    ctx: &TimelineCtx<'_>,
    state: &mut TimelineViewState,
    actions: &mut Vec<AppAction>,
) {
    if ctx.project.timeline.captions_locked {
        return;
    }
    if resp.drag_started_by(PointerButton::Primary)
        && state.pan_drag.is_none()
        && state.hscroll_drag.is_none()
    {
        let grab_x = resp.interact_pointer_pos().map(|p| p.x).unwrap_or(x0);
        actions.push(AppAction::SelectCaption(Some(cue.id)));
        state.active_drag = Some(ActiveTimelineDrag::CaptionMove {
            caption_id: cue.id,
            orig_start: cue.start,
            orig_end: cue.end,
            grab_offset_secs: (grab_x - x0) / state.px_per_sec.max(1.0),
            preview_start: cue.start,
            preview_end: cue.end,
            snap_secs: None,
        });
    }

    let px_per_sec = state.px_per_sec;
    let scroll_secs = state.scroll_secs;
    if resp.dragged_by(PointerButton::Primary)
        && let Some(ActiveTimelineDrag::CaptionMove {
            caption_id,
            orig_start,
            orig_end,
            grab_offset_secs,
            preview_start,
            preview_end,
            snap_secs,
        }) = &mut state.active_drag
        && *caption_id == cue.id
        && let Some(ptr) = ui.ctx().pointer_interact_pos()
    {
        let dur = *orig_end - *orig_start;
        let raw_x_secs =
            ((ptr.x - ctx.canvas_left) / px_per_sec.max(1.0) + scroll_secs).max(0.0) as f64;
        let raw_start = (raw_x_secs - *grab_offset_secs as f64).max(0.0);
        let disable_snap = !state.snap_enabled || ui.input(|i| i.modifiers.alt);
        let (snapped_start, snap_line) = if disable_snap {
            (raw_start, None)
        } else {
            let (ls, ll) = snap_time_inner(
                raw_start,
                ctx.playhead.as_secs_f64(),
                ctx.project,
                &[],
                None,
                Some(cue.id),
                px_per_sec,
            );
            let raw_end = raw_start + dur.as_secs_f64();
            let (rs, rl) = snap_time_inner(
                raw_end,
                ctx.playhead.as_secs_f64(),
                ctx.project,
                &[],
                None,
                Some(cue.id),
                px_per_sec,
            );
            match (ll, rl) {
                (Some(l), Some(r)) => {
                    if (raw_start - l).abs() <= (raw_end - r).abs() {
                        (ls, Some(l))
                    } else if rs >= dur.as_secs_f64() {
                        (rs - dur.as_secs_f64(), Some(r))
                    } else {
                        (0.0, None)
                    }
                }
                (Some(l), None) => (ls, Some(l)),
                (None, Some(r)) if rs >= dur.as_secs_f64() => (rs - dur.as_secs_f64(), Some(r)),
                _ => (raw_start, None),
            }
        };
        let mut next_start = Time::from_secs_f64(snapped_start.max(0.0));
        let prev_end = ctx
            .project
            .timeline
            .captions
            .iter()
            .filter(|c| c.id != cue.id && c.end <= *orig_start)
            .map(|c| c.end)
            .max()
            .unwrap_or(Time::ZERO);
        let next_bound = ctx
            .project
            .timeline
            .captions
            .iter()
            .filter(|c| c.id != cue.id && c.start >= *orig_end)
            .map(|c| c.start)
            .min();
        next_start = next_start.max(prev_end);
        if let Some(ns) = next_bound {
            let max_start = ns.saturating_sub(dur).max(prev_end);
            next_start = next_start.min(max_start);
        }
        *preview_start = next_start;
        *preview_end = next_start.saturating_add(dur);
        *snap_secs = snap_line;
    }

    if resp.drag_stopped_by(PointerButton::Primary) {
        match state.active_drag.take() {
            Some(ActiveTimelineDrag::CaptionMove {
                caption_id,
                orig_start,
                orig_end,
                preview_start,
                preview_end,
                ..
            }) if caption_id == cue.id => {
                if preview_start != orig_start || preview_end != orig_end {
                    actions.push(AppAction::ExecuteCommand(Box::new(
                        kadr_core::UpdateCaption::new(
                            cue.id,
                            preview_start,
                            preview_end,
                            cue.text.clone(),
                        ),
                    )));
                }
            }
            other => state.active_drag = other,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_caption_trim_drag(
    ui: &egui::Ui,
    resp: &egui::Response,
    cue: &kadr_core::CaptionCue,
    edge: TrimEdge,
    ctx: &TimelineCtx<'_>,
    state: &mut TimelineViewState,
    actions: &mut Vec<AppAction>,
) {
    if ctx.project.timeline.captions_locked {
        return;
    }
    const MIN_CAPTION_DUR_MS: i64 = 100;
    if resp.drag_started_by(PointerButton::Primary)
        && state.pan_drag.is_none()
        && state.hscroll_drag.is_none()
    {
        actions.push(AppAction::SelectCaption(Some(cue.id)));
        state.active_drag = Some(ActiveTimelineDrag::CaptionTrim {
            caption_id: cue.id,
            edge,
            orig_start: cue.start,
            orig_end: cue.end,
            preview_start: cue.start,
            preview_end: cue.end,
            snap_secs: None,
        });
    }

    let px_per_sec = state.px_per_sec;
    let scroll_secs = state.scroll_secs;
    if resp.dragged_by(PointerButton::Primary)
        && let Some(ActiveTimelineDrag::CaptionTrim {
            caption_id,
            edge: drag_edge,
            orig_start,
            orig_end,
            preview_start,
            preview_end,
            snap_secs,
        }) = &mut state.active_drag
        && *caption_id == cue.id
        && *drag_edge == edge
        && let Some(ptr) = ui.ctx().pointer_interact_pos()
    {
        let raw_s = ((ptr.x - ctx.canvas_left) / px_per_sec.max(1.0) + scroll_secs).max(0.0) as f64;
        let disable_snap = !state.snap_enabled || ui.input(|i| i.modifiers.alt);
        let (snapped_s, snap_line) = if disable_snap {
            (raw_s, None)
        } else {
            snap_time_inner(
                raw_s,
                ctx.playhead.as_secs_f64(),
                ctx.project,
                &[],
                None,
                Some(cue.id),
                px_per_sec,
            )
        };
        let min_dur = Time::from_millis(MIN_CAPTION_DUR_MS);
        let t = Time::from_secs_f64(snapped_s.max(0.0));
        match edge {
            TrimEdge::Left => {
                let prev_end = ctx
                    .project
                    .timeline
                    .captions
                    .iter()
                    .filter(|c| c.id != cue.id && c.end <= *orig_start)
                    .map(|c| c.end)
                    .max()
                    .unwrap_or(Time::ZERO);
                let max_start = orig_end.saturating_sub(min_dur).max(Time::ZERO);
                let min_start = prev_end.min(max_start);
                *preview_start = t.clamp(min_start, max_start);
                *preview_end = *orig_end;
            }
            TrimEdge::Right => {
                let next_start = ctx
                    .project
                    .timeline
                    .captions
                    .iter()
                    .filter(|c| c.id != cue.id && c.start >= *orig_end)
                    .map(|c| c.start)
                    .min();
                let min_end = orig_start.saturating_add(min_dur);
                *preview_start = *orig_start;
                *preview_end = match next_start {
                    Some(ns) => t.clamp(min_end, ns.max(min_end)),
                    None => t.max(min_end),
                };
            }
        }
        *snap_secs = snap_line;
    }

    if resp.drag_stopped_by(PointerButton::Primary) {
        match state.active_drag.take() {
            Some(ActiveTimelineDrag::CaptionTrim {
                caption_id,
                edge: drag_edge,
                orig_start,
                orig_end,
                preview_start,
                preview_end,
                ..
            }) if caption_id == cue.id && drag_edge == edge => {
                if preview_start != orig_start || preview_end != orig_end {
                    actions.push(AppAction::ExecuteCommand(Box::new(
                        kadr_core::UpdateCaption::new(
                            cue.id,
                            preview_start,
                            preview_end,
                            cue.text.clone(),
                        ),
                    )));
                }
            }
            other => state.active_drag = other,
        }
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
    snap_time_inner(
        candidate_secs,
        playhead_secs,
        project,
        exclude_clips,
        exclude_link,
        None,
        px_per_sec,
    )
}

fn snap_time_inner(
    candidate_secs: f64,
    playhead_secs: f64,
    project: &Project,
    exclude_clips: &[ClipId],
    exclude_link: Option<kadr_core::LinkId>,
    exclude_caption: Option<kadr_core::CaptionId>,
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
    // Snap to visible caption cue boundaries
    if !project.timeline.captions_hidden {
        for cue in &project.timeline.captions {
            if Some(cue.id) == exclude_caption || cue.start.0 < 0 || cue.end <= cue.start {
                continue;
            }
            check(cue.start.as_secs_f64());
            check(cue.end.as_secs_f64());
        }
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
                if right_snapped >= clip_dur_secs {
                    (right_snapped - clip_dur_secs, Some(rl))
                } else {
                    (0.0, None)
                }
            }
        }
        (Some(ll), None) => (left_snapped, Some(ll)),
        (None, Some(rl)) => {
            if right_snapped >= clip_dur_secs {
                (right_snapped - clip_dur_secs, Some(rl))
            } else {
                (0.0, None)
            }
        }
        (None, None) => (raw_start_secs, None),
    }
}

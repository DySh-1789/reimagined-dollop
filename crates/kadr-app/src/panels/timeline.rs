use super::{AppAction, DragAssetPayload, DragTransitionPayload, EditTool};
use crate::i18n::Language;
use egui::{
    Color32, CornerRadius, CursorIcon, FontId, PointerButton, Pos2, Rect, Sense, Stroke, Vec2,
};
use kadr_audio::WaveformCache;
use kadr_core::{
    AddTrack, AddTransition, ClipId, ClipMove, ClipPropsSnapshot, LinkClips, MarkerColor, MediaId,
    MoveClips, Project, RemoveMarker, RemoveTrack, RippleTrim, RollingEdit, SetClipProps,
    SetTrackFlags, SlideClip, SlipClip, Time, TrackId, TrackKind, TransitionId, TrimClip, TrimEdge,
    UnlinkClips, UpdateMarker,
};
use kadr_playback::PlaybackEngine;
use std::collections::{BTreeSet, HashMap, HashSet};

const HEADER_W: f32 = 166.0;
const RULER_H: f32 = 28.0;
const TRACK_H: f32 = 54.0;
const TRACK_GAP: f32 = 4.0;
const DIVIDER_H: f32 = 6.0;
const TRIM_HANDLE_PX: f32 = 7.0;
const HSCROLL_H: f32 = 14.0;
const HSCROLL_ROW_H: f32 = HSCROLL_H + 4.0;
const HSCROLL_MIN_THUMB_W: f32 = 28.0;

#[derive(Clone, Debug)]
enum ActiveTimelineDrag {
    Move {
        clip_id: ClipId,
        group_ids: Vec<ClipId>,
        orig_track: TrackId,
        orig_start: Time,
        grab_offset_secs: f32,
        preview_track: TrackId,
        preview_start: Time,
        snap_secs: Option<f64>,
    },
    Trim {
        clip_id: ClipId,
        edge: TrimEdge,
        ripple: bool,
        orig_start: Time,
        orig_dur: Time,
        preview_delta: Time,
        snap_secs: Option<f64>,
    },
    Rolling {
        track_id: TrackId,
        left_clip_id: ClipId,
        right_clip_id: ClipId,
        orig_junction: Time,
        preview_delta: Time,
        snap_secs: Option<f64>,
    },
    Slip {
        clip_id: ClipId,
        anchor_x: f32,
        preview_delta: Time,
    },
    Slide {
        clip_id: ClipId,
        anchor_x: f32,
        orig_start: Time,
        preview_delta: Time,
        snap_secs: Option<f64>,
    },
    Marquee {
        start: Pos2,
        current: Pos2,
        additive: bool,
    },
}

#[derive(Copy, Clone, Debug)]
struct HScrollDrag {
    grab_offset_x: f32,
    anchor_total_secs: f32,
}

#[derive(Copy, Clone, Debug, PartialEq)]
struct HScrollMetrics {
    total_secs: f32,
    max_scroll: f32,
    thumb_w: f32,
    thumb_offset_x: f32,
    travel: f32,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum WheelAction {
    None,
    Zoomed,
    ScrolledHorizontal { consumed_all: bool },
}

#[derive(Debug)]
pub struct TimelineViewState {
    pub px_per_sec: f32,
    pub scroll_secs: f32,
    active_drag: Option<ActiveTimelineDrag>,
    pan_drag: Option<(f32, f32)>,
    hscroll_drag: Option<HScrollDrag>,
    context_menu_time: Option<Time>,
    wave_scratch: Vec<(f32, f32)>,
}

impl Default for TimelineViewState {
    fn default() -> Self {
        Self {
            px_per_sec: 90.0,
            scroll_secs: 0.0,
            active_drag: None,
            pan_drag: None,
            hscroll_drag: None,
            context_menu_time: None,
            wave_scratch: Vec::new(),
        }
    }
}

impl TimelineViewState {
    pub fn clear_interaction(&mut self) {
        self.active_drag = None;
        self.pan_drag = None;
        self.hscroll_drag = None;
        self.context_menu_time = None;
    }

    fn time_to_x(&self, t: Time, canvas_left: f32) -> f32 {
        canvas_left + (t.as_secs_f64() as f32 - self.scroll_secs) * self.px_per_sec
    }

    fn x_to_secs(&self, x: f32, canvas_left: f32) -> f64 {
        ((x - canvas_left) / self.px_per_sec + self.scroll_secs).max(0.0) as f64
    }
}

fn apply_pan_drag(start_scroll: f32, anchor_x: f32, current_x: f32, px_per_sec: f32) -> f32 {
    (start_scroll - (current_x - anchor_x) / px_per_sec.max(1.0)).max(0.0)
}

fn compute_hscroll_metrics_for_total(
    total_secs: f32,
    visible_secs: f32,
    scroll_secs: f32,
    track_w: f32,
) -> HScrollMetrics {
    let visible = visible_secs.max(0.001);
    let total = total_secs.max(visible);
    let max_scroll = (total - visible).max(0.0);
    let thumb_frac = (visible / total).clamp(0.0, 1.0);
    let min_thumb = HSCROLL_MIN_THUMB_W.min(track_w);
    let thumb_w = (track_w * thumb_frac).clamp(min_thumb, track_w);
    let travel = (track_w - thumb_w).max(0.0);
    let pos_frac = if max_scroll > 1e-4 {
        (scroll_secs.max(0.0) / max_scroll).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let thumb_offset_x = pos_frac * travel;
    HScrollMetrics {
        total_secs: total,
        max_scroll,
        thumb_w,
        thumb_offset_x,
        travel,
    }
}

fn compute_hscroll_metrics(
    timeline_dur_secs: f32,
    visible_secs: f32,
    scroll_secs: f32,
    track_w: f32,
) -> HScrollMetrics {
    let visible = visible_secs.max(0.001);
    let total_secs = (timeline_dur_secs.max(0.0) + 10.0).max(visible + scroll_secs.max(0.0));
    compute_hscroll_metrics_for_total(total_secs, visible, scroll_secs, track_w)
}

fn scroll_secs_from_thumb_left(
    thumb_left: f32,
    track_left: f32,
    travel: f32,
    max_scroll: f32,
) -> f32 {
    if travel > 0.5 && max_scroll > 1e-4 {
        (((thumb_left - track_left) / travel).clamp(0.0, 1.0) * max_scroll).max(0.0)
    } else {
        0.0
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_timeline_wheel(
    state: &mut TimelineViewState,
    scroll_delta: Vec2,
    zoom_delta: f32,
    ctrl_or_cmd: bool,
    shift: bool,
    over_ruler: bool,
    hover_x: f32,
    canvas_left: f32,
) -> WheelAction {
    if (zoom_delta - 1.0).abs() > 0.001 || (ctrl_or_cmd && scroll_delta.y.abs() > 0.1) {
        let factor = if (zoom_delta - 1.0).abs() > 0.001 {
            zoom_delta.clamp(0.5, 2.0)
        } else {
            (1.0 + scroll_delta.y * 0.0025).clamp(0.5, 2.0)
        };
        let anchor_t = state.x_to_secs(hover_x, canvas_left);
        state.px_per_sec = (state.px_per_sec * factor).clamp(15.0, 400.0);
        let rel_x = (hover_x - canvas_left).max(0.0);
        state.scroll_secs = (anchor_t as f32 - rel_x / state.px_per_sec).max(0.0);
        return WheelAction::Zoomed;
    }

    if (shift || over_ruler) && (scroll_delta.x.abs() > 0.1 || scroll_delta.y.abs() > 0.1) {
        let h_delta = scroll_delta.x + scroll_delta.y;
        state.scroll_secs = (state.scroll_secs - h_delta / state.px_per_sec).max(0.0);
        return WheelAction::ScrolledHorizontal { consumed_all: true };
    }

    if scroll_delta.x.abs() > 0.1 {
        state.scroll_secs = (state.scroll_secs - scroll_delta.x / state.px_per_sec).max(0.0);
        return WheelAction::ScrolledHorizontal {
            consumed_all: false,
        };
    }

    WheelAction::None
}

struct TrackSlot {
    id: TrackId,
    name: String,
    kind: TrackKind,
    muted: bool,
    locked: bool,
    solo: bool,
    rect: Rect,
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
    edit_tool: EditTool,
    lang: Language,
    state: &mut TimelineViewState,
    actions: &mut Vec<AppAction>,
) {
    let full_rect = ui.available_rect_before_wrap();
    if full_rect.width() < HEADER_W + 40.0 || full_rect.height() < RULER_H + HSCROLL_ROW_H + 28.0 {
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

    // Reset any stuck drag state if the mouse button was released outside, the window lost focus,
    // or a dragged clip was removed (e.g., via Undo).
    let (primary_down, mmb_pressed, mmb_down, ptr_pos, focused) = if enabled {
        ui.input(|i| {
            (
                i.pointer.primary_down(),
                i.pointer.button_pressed(PointerButton::Middle),
                i.pointer.button_down(PointerButton::Middle),
                i.pointer.interact_pos().or_else(|| i.pointer.hover_pos()),
                i.focused,
            )
        })
    } else {
        (false, false, false, None, false)
    };
    if enabled {
        if !focused || !primary_down {
            if state.active_drag.is_some()
                && !matches!(state.active_drag, Some(ActiveTimelineDrag::Marquee { .. }))
                && (!focused || ui.input(|i| !i.pointer.primary_released()))
            {
                state.active_drag = None;
            }
            if state.hscroll_drag.is_some() {
                state.hscroll_drag = None;
            }
        }
        if !focused {
            state.pan_drag = None;
            if matches!(state.active_drag, Some(ActiveTimelineDrag::Marquee { .. })) {
                state.active_drag = None;
            }
        }
        let drag_valid = match &state.active_drag {
            None | Some(ActiveTimelineDrag::Marquee { .. }) => true,
            Some(ActiveTimelineDrag::Move { clip_id, .. })
            | Some(ActiveTimelineDrag::Trim { clip_id, .. })
            | Some(ActiveTimelineDrag::Slip { clip_id, .. })
            | Some(ActiveTimelineDrag::Slide { clip_id, .. }) => {
                project.timeline.find_clip(*clip_id).is_some()
            }
            Some(ActiveTimelineDrag::Rolling {
                left_clip_id,
                right_clip_id,
                ..
            }) => {
                project.timeline.find_clip(*left_clip_id).is_some()
                    && project.timeline.find_clip(*right_clip_id).is_some()
            }
        };
        if !drag_valid {
            state.active_drag = None;
        }
        if mmb_pressed
            && state.active_drag.is_none()
            && state.hscroll_drag.is_none()
            && let Some(ptr) = ptr_pos
            && canvas_rect.contains(ptr)
        {
            state.pan_drag = Some((ptr.x, state.scroll_secs));
        }
        if let Some((anchor_x, start_scroll)) = state.pan_drag {
            if mmb_down {
                if let Some(ptr) = ptr_pos {
                    state.scroll_secs =
                        apply_pan_drag(start_scroll, anchor_x, ptr.x, state.px_per_sec);
                }
                ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            } else {
                state.pan_drag = None;
            }
        }
    }

    // 1. Top row: Track toolbar + Edit mode selector + Ruler
    ui.horizontal(|ui| {
        ui.allocate_ui(Vec2::new(HEADER_W - 6.0, RULER_H), |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if ui
                    .small_button("+V")
                    .on_hover_text(lang.t("Add Video Track", "Добавить видеодорожку"))
                    .clicked()
                {
                    let n = project.timeline.video_tracks.len() + 1;
                    actions.push(AppAction::ExecuteCommand(Box::new(AddTrack::new(
                        TrackKind::Video,
                        format!("V{n}"),
                    ))));
                }
                if ui
                    .small_button("+A")
                    .on_hover_text(lang.t("Add Audio Track", "Добавить аудиодорожку"))
                    .clicked()
                {
                    let n = project.timeline.audio_tracks.len() + 1;
                    actions.push(AppAction::ExecuteCommand(Box::new(AddTrack::new(
                        TrackKind::Audio,
                        format!("A{n}"),
                    ))));
                }
                if ui
                    .small_button("+M")
                    .on_hover_text(lang.t("Add Marker at Playhead (M)", "Добавить маркер (M)"))
                    .clicked()
                {
                    actions.push(AppAction::AddMarkerAt {
                        time: playback.playhead(),
                        clip_id: None,
                    });
                }
                ui.separator();
                for tool in EditTool::ALL {
                    if ui
                        .selectable_label(edit_tool == tool, tool.short_label())
                        .on_hover_text(tool.tooltip(lang))
                        .clicked()
                    {
                        actions.push(AppAction::SetEditTool(tool));
                    }
                }
            });
        });

        let (ruler_rect, ruler_resp) =
            ui.allocate_exact_size(Vec2::new(canvas_w, RULER_H), Sense::click_and_drag());

        // Handle wheel zoom (Ctrl/Cmd+wheel) and horizontal wheel/Shift+wheel/ruler-wheel scroll
        // before drawing the ruler and before ScrollArea::vertical() consumes wheel deltas.
        if enabled
            && state.active_drag.is_none()
            && state.pan_drag.is_none()
            && state.hscroll_drag.is_none()
            && let Some(hover_pos) = ui.ctx().pointer_hover_pos()
            && full_rect.contains(hover_pos)
        {
            let (scroll_delta, zoom_delta, modifiers) =
                ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta(), i.modifiers));
            let action = apply_timeline_wheel(
                state,
                scroll_delta,
                zoom_delta,
                modifiers.command || modifiers.ctrl,
                modifiers.shift,
                ruler_rect.contains(hover_pos),
                hover_pos.x,
                canvas_left,
            );
            match action {
                WheelAction::Zoomed | WheelAction::ScrolledHorizontal { consumed_all: true } => {
                    ui.input_mut(|i| i.smooth_scroll_delta = Vec2::ZERO);
                }
                WheelAction::ScrolledHorizontal {
                    consumed_all: false,
                } => {
                    ui.input_mut(|i| i.smooth_scroll_delta.x = 0.0);
                }
                WheelAction::None => {}
            }
        }

        draw_ruler(ui, ruler_rect, project, playback, state, lang, actions);

        let snap_ruler = |raw_s: f64| -> Time {
            if ui.input(|i| i.modifiers.alt) {
                return Time::from_secs_f64(raw_s);
            }
            let thresh = (8.0 / state.px_per_sec.max(1.0)) as f64;
            let mut best = raw_s;
            let mut best_d = thresh;
            for (mt, _) in project.timeline.resolved_markers() {
                let ms = mt.as_secs_f64();
                let d = (raw_s - ms).abs();
                if d < best_d {
                    best_d = d;
                    best = ms;
                }
            }
            Time::from_secs_f64(best)
        };

        if enabled && state.pan_drag.is_none() && state.hscroll_drag.is_none() {
            if ruler_resp.drag_started_by(PointerButton::Primary) {
                playback.begin_scrub();
                if let Some(pos) = ruler_resp.interact_pointer_pos() {
                    let t = snap_ruler(state.x_to_secs(pos.x, canvas_left));
                    playback.scrub_to(t);
                }
            } else if ruler_resp.dragged_by(PointerButton::Primary) {
                if let Some(pos) = ruler_resp.interact_pointer_pos() {
                    let t = snap_ruler(state.x_to_secs(pos.x, canvas_left));
                    playback.scrub_to(t);
                }
            } else if ruler_resp.drag_stopped_by(PointerButton::Primary) {
                playback.end_scrub();
            } else if ruler_resp.clicked_by(PointerButton::Primary) {
                playback.pause();
                if let Some(pos) = ruler_resp.interact_pointer_pos() {
                    let t = snap_ruler(state.x_to_secs(pos.x, canvas_left));
                    playback.seek(t);
                }
            }
        }
    });

    ui.separator();

    // 2. Scrollable tracks area (reserve exact space at the bottom for the horizontal scrollbar)
    let mut track_slots: Vec<TrackSlot> = Vec::new();
    let tracks_max_h = (ui.available_height() - HSCROLL_ROW_H - 2.0).max(16.0);
    let tracks_area = egui::ScrollArea::vertical()
        .min_scrolled_height(16.0)
        .max_height(tracks_max_h)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let mut build_row = |ui: &mut egui::Ui, trk: &kadr_core::Track| {
                ui.horizontal(|ui| {
                    let hdr_resp = ui
                        .allocate_ui(Vec2::new(HEADER_W - 6.0, TRACK_H), |ui| {
                            ui.horizontal(|ui| {
                                let col = if trk.kind == TrackKind::Video {
                                    Color32::from_rgb(96, 165, 250)
                                } else {
                                    Color32::from_rgb(52, 211, 153)
                                };
                                ui.colored_label(col, &trk.name);
                                if ui
                                    .selectable_label(trk.muted, "M")
                                    .on_hover_text(lang.t("Mute", "Выключить звук/видео"))
                                    .clicked()
                                {
                                    actions.push(AppAction::ExecuteCommand(Box::new(
                                        SetTrackFlags::new(trk.id, Some(!trk.muted), None, None),
                                    )));
                                }
                                if ui
                                    .selectable_label(trk.solo, "S")
                                    .on_hover_text(lang.t("Solo", "Соло"))
                                    .clicked()
                                {
                                    actions.push(AppAction::ExecuteCommand(Box::new(
                                        SetTrackFlags::new(trk.id, None, None, Some(!trk.solo)),
                                    )));
                                }
                                if ui
                                    .selectable_label(trk.locked, "L")
                                    .on_hover_text(lang.t("Lock", "Заблокировать"))
                                    .clicked()
                                {
                                    actions.push(AppAction::ExecuteCommand(Box::new(
                                        SetTrackFlags::new(trk.id, None, Some(!trk.locked), None),
                                    )));
                                }
                            });
                        })
                        .response;

                    let hdr_menu = ui.interact(
                        hdr_resp.rect,
                        ui.make_persistent_id(("trk_hdr_ctx", trk.id)),
                        Sense::click(),
                    );
                    hdr_menu.context_menu(|ui| {
                        if ui
                            .button(if trk.muted {
                                lang.t("Unmute Track", "Включить дорожку")
                            } else {
                                lang.t("Mute Track", "Заглушить дорожку")
                            })
                            .clicked()
                        {
                            actions.push(AppAction::ExecuteCommand(Box::new(SetTrackFlags::new(
                                trk.id,
                                Some(!trk.muted),
                                None,
                                None,
                            ))));
                            ui.close();
                        }
                        if ui
                            .button(if trk.solo {
                                lang.t("Unsolo Track", "Снять соло")
                            } else {
                                lang.t("Solo Track", "Соло дорожки")
                            })
                            .clicked()
                        {
                            actions.push(AppAction::ExecuteCommand(Box::new(SetTrackFlags::new(
                                trk.id,
                                None,
                                None,
                                Some(!trk.solo),
                            ))));
                            ui.close();
                        }
                        if ui
                            .button(if trk.locked {
                                lang.t("Unlock Track", "Разблокировать дорожку")
                            } else {
                                lang.t("Lock Track", "Заблокировать дорожку")
                            })
                            .clicked()
                        {
                            actions.push(AppAction::ExecuteCommand(Box::new(SetTrackFlags::new(
                                trk.id,
                                None,
                                Some(!trk.locked),
                                None,
                            ))));
                            ui.close();
                        }
                        ui.separator();
                        if ui
                            .button(lang.t("Add Video Track", "Добавить видеодорожку"))
                            .clicked()
                        {
                            let n = project.timeline.video_tracks.len() + 1;
                            actions.push(AppAction::ExecuteCommand(Box::new(AddTrack::new(
                                TrackKind::Video,
                                format!("V{n}"),
                            ))));
                            ui.close();
                        }
                        if ui
                            .button(lang.t("Add Audio Track", "Добавить аудиодорожку"))
                            .clicked()
                        {
                            let n = project.timeline.audio_tracks.len() + 1;
                            actions.push(AppAction::ExecuteCommand(Box::new(AddTrack::new(
                                TrackKind::Audio,
                                format!("A{n}"),
                            ))));
                            ui.close();
                        }
                        let can_remove = !trk.locked
                            && match trk.kind {
                                TrackKind::Video => project.timeline.video_tracks.len() > 1,
                                TrackKind::Audio => project.timeline.audio_tracks.len() > 1,
                            };
                        if ui
                            .add_enabled(
                                can_remove,
                                egui::Button::new(lang.t("Remove Track", "Удалить дорожку")),
                            )
                            .clicked()
                        {
                            actions.push(AppAction::ExecuteCommand(Box::new(RemoveTrack::new(
                                trk.id,
                            ))));
                            ui.close();
                        }
                    });

                    let (lane_rect, _) =
                        ui.allocate_exact_size(Vec2::new(canvas_w, TRACK_H), Sense::hover());
                    track_slots.push(TrackSlot {
                        id: trk.id,
                        name: trk.name.clone(),
                        kind: trk.kind,
                        muted: trk.muted,
                        locked: trk.locked,
                        solo: trk.solo,
                        rect: lane_rect,
                    });
                });
                ui.add_space(TRACK_GAP);
            };

            for trk in project.timeline.video_tracks.iter().rev() {
                build_row(ui, trk);
            }
            ui.add_space(DIVIDER_H * 0.5);
            ui.separator();
            ui.add_space(DIVIDER_H * 0.5);
            for trk in &project.timeline.audio_tracks {
                build_row(ui, trk);
            }
        });

    let tracks_clip_rect = tracks_area.inner_rect;
    let visible_canvas_rect = Rect::from_min_max(
        Pos2::new(canvas_left, tracks_clip_rect.top()),
        Pos2::new(canvas_right, tracks_clip_rect.bottom()),
    );
    let painter = ui.painter().with_clip_rect(visible_canvas_rect);

    // 3. Paint track backgrounds, clips, waveforms, thumbnails, clip markers, and transitions
    let mut active_snap_secs: Option<f64> = match &state.active_drag {
        Some(ActiveTimelineDrag::Move { snap_secs, .. })
        | Some(ActiveTimelineDrag::Trim { snap_secs, .. })
        | Some(ActiveTimelineDrag::Rolling { snap_secs, .. })
        | Some(ActiveTimelineDrag::Slide { snap_secs, .. }) => *snap_secs,
        Some(ActiveTimelineDrag::Slip { .. }) | Some(ActiveTimelineDrag::Marquee { .. }) | None => {
            None
        }
    };

    let vis_t0 = Time::from_secs_f64(state.scroll_secs as f64);
    let vis_t1 = Time::from_secs_f64(state.x_to_secs(canvas_right, canvas_left));
    let mut rendered_clip_rects: Vec<(ClipId, Rect)> = Vec::new();
    let mut any_clip_interacted = false;

    for slot in &track_slots {
        let lane_bg = if slot.locked {
            Color32::from_rgb(24, 24, 28)
        } else if slot.muted {
            Color32::from_rgb(20, 22, 26)
        } else {
            Color32::from_rgb(26, 29, 36)
        };
        painter.rect_filled(slot.rect, 3.0, lane_bg);
        let _ = (&slot.name, slot.solo);

        let Some(trk) = project.timeline.find_track(slot.id) else {
            continue;
        };

        let vis_range = trk.visible_clip_range(vis_t0, vis_t1);
        let dragged_clip_id = match &state.active_drag {
            Some(ActiveTimelineDrag::Move { clip_id, .. })
            | Some(ActiveTimelineDrag::Trim { clip_id, .. })
            | Some(ActiveTimelineDrag::Slip { clip_id, .. })
            | Some(ActiveTimelineDrag::Slide { clip_id, .. }) => Some(*clip_id),
            Some(ActiveTimelineDrag::Rolling { left_clip_id, .. }) => Some(*left_clip_id),
            Some(ActiveTimelineDrag::Marquee { .. }) | None => None,
        };
        let extra_drag_idx = dragged_clip_id.and_then(|cid| {
            trk.clips
                .iter()
                .position(|c| c.id == cid)
                .filter(|idx| !vis_range.contains(idx))
        });

        for clip_idx in vis_range.chain(extra_drag_idx) {
            let clip = &trk.clips[clip_idx];
            let (disp_start, disp_dur, disp_track) = match &state.active_drag {
                Some(ActiveTimelineDrag::Move {
                    clip_id,
                    group_ids,
                    orig_start,
                    preview_track,
                    preview_start,
                    ..
                }) if *clip_id == clip.id => (*preview_start, clip.duration, *preview_track),
                Some(ActiveTimelineDrag::Move {
                    group_ids,
                    orig_start,
                    preview_start,
                    ..
                }) if group_ids.contains(&clip.id) => {
                    let delta = *preview_start - *orig_start;
                    (
                        Time((clip.timeline_start + delta).0.max(0)),
                        clip.duration,
                        slot.id,
                    )
                }
                Some(ActiveTimelineDrag::Trim {
                    clip_id,
                    edge,
                    ripple,
                    orig_start,
                    orig_dur,
                    preview_delta,
                    ..
                }) if *clip_id == clip.id => match edge {
                    TrimEdge::Left => {
                        if *ripple {
                            (
                                *orig_start,
                                (*orig_dur - *preview_delta).max(Time::from_millis(40)),
                                slot.id,
                            )
                        } else {
                            (
                                *orig_start + *preview_delta,
                                (*orig_dur - *preview_delta).max(Time::from_millis(40)),
                                slot.id,
                            )
                        }
                    }
                    TrimEdge::Right => (
                        *orig_start,
                        (*orig_dur + *preview_delta).max(Time::from_millis(40)),
                        slot.id,
                    ),
                },
                Some(ActiveTimelineDrag::Rolling {
                    left_clip_id,
                    right_clip_id,
                    preview_delta,
                    ..
                }) if *left_clip_id == clip.id => (
                    clip.timeline_start,
                    (clip.duration + *preview_delta).max(Time::from_millis(40)),
                    slot.id,
                ),
                Some(ActiveTimelineDrag::Rolling {
                    right_clip_id,
                    preview_delta,
                    ..
                }) if *right_clip_id == clip.id => (
                    clip.timeline_start + *preview_delta,
                    (clip.duration - *preview_delta).max(Time::from_millis(40)),
                    slot.id,
                ),
                Some(ActiveTimelineDrag::Slide {
                    clip_id,
                    orig_start,
                    preview_delta,
                    ..
                }) if *clip_id == clip.id => (
                    Time((*orig_start + *preview_delta).0.max(0)),
                    clip.duration,
                    slot.id,
                ),
                _ => (clip.timeline_start, clip.duration, slot.id),
            };

            let target_rect = track_slots
                .iter()
                .find(|s| s.id == disp_track)
                .map(|s| s.rect)
                .unwrap_or(slot.rect);

            let x0 = state.time_to_x(disp_start, canvas_left);
            let x1 = state.time_to_x(disp_start + disp_dur, canvas_left);
            let clip_rect = Rect::from_min_max(
                Pos2::new(x0, target_rect.top() + 3.0),
                Pos2::new(x1.max(x0 + 6.0), target_rect.bottom() - 3.0),
            );
            if !trk.locked {
                rendered_clip_rects.push((clip.id, clip_rect));
            }

            let is_dragged_clip = dragged_clip_id == Some(clip.id);
            let clip_visible = clip_rect.intersect(visible_canvas_rect);
            if !clip_visible.is_positive() && !is_dragged_clip {
                continue;
            }

            let is_selected = selected_clips.contains(&clip.id);
            let is_missing = missing_media.contains(&clip.source);
            let fill = if is_missing {
                Color32::from_rgb(122, 34, 38)
            } else if trk.kind == TrackKind::Video {
                Color32::from_rgb(38, 71, 117)
            } else {
                Color32::from_rgb(28, 92, 78)
            };
            painter.rect_filled(clip_rect, CornerRadius::same(4), fill);

            // Paint thumbnail strip or waveform inside visible clip bounds only
            let clip_painter = painter.with_clip_rect(clip_visible);
            let vis_left = clip_rect.left().max(canvas_left);
            let vis_right = clip_rect.right().min(canvas_right);
            if trk.kind == TrackKind::Video {
                if let Some(tex) = thumbnails.get(&clip.source) {
                    let thumb_w = (clip_rect.height() * 16.0 / 9.0).max(28.0);
                    let step = thumb_w + 1.0;
                    let first_idx = ((vis_left - clip_rect.left()) / step).floor().max(0.0);
                    let mut tx = clip_rect.left() + first_idx * step;
                    while tx < vis_right {
                        let r = Rect::from_min_max(
                            Pos2::new(tx, clip_rect.top() + 14.0),
                            Pos2::new(
                                (tx + thumb_w).min(clip_rect.right()),
                                clip_rect.bottom() - 2.0,
                            ),
                        );
                        clip_painter.image(
                            tex.id(),
                            r,
                            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                            Color32::from_rgba_unmultiplied(255, 255, 255, 190),
                        );
                        tx += step;
                    }
                }
            } else if let Some(peaks) = waveforms.entries.get(&clip.source) {
                let vis_w = (vis_right - vis_left).max(0.0);
                if vis_w >= 1.0 && clip_rect.width() > 0.0 {
                    let bins = (vis_w / 2.0).clamp(4.0, 300.0) as usize;
                    let clip_s0 = clip.source_in.as_secs_f64();
                    let clip_s1 = clip.source_end().as_secs_f64();
                    let span = (clip_s1 - clip_s0).max(0.0);
                    let frac0 =
                        ((vis_left - clip_rect.left()) / clip_rect.width()).clamp(0.0, 1.0) as f64;
                    let frac1 =
                        ((vis_right - clip_rect.left()) / clip_rect.width()).clamp(0.0, 1.0) as f64;
                    let s0 = clip_s0 + span * frac0;
                    let s1 = clip_s0 + span * frac1;
                    peaks.query_range_into(
                        s0,
                        s1,
                        project.settings.sample_rate,
                        bins,
                        &mut state.wave_scratch,
                    );
                    let cy = clip_rect.center().y + 5.0;
                    let half_h = (clip_rect.height() - 18.0).max(6.0) * 0.45;
                    let dx = vis_w / bins.max(1) as f32;
                    let bar_half_w = 0.75_f32;
                    let col = Color32::from_rgb(134, 239, 172);
                    let mut mesh = egui::Mesh::default();
                    mesh.vertices.reserve(state.wave_scratch.len() * 4);
                    mesh.indices.reserve(state.wave_scratch.len() * 6);
                    for (bi, &(mn, mx)) in state.wave_scratch.iter().enumerate() {
                        let bx = vis_left + (bi as f32 + 0.5) * dx;
                        let y_top = cy - mx.abs().min(1.0) * half_h;
                        let y_bot = (cy + mn.abs().min(1.0) * half_h).max(y_top + 1.0);
                        let base = mesh.vertices.len() as u32;
                        let uv = Pos2::ZERO;
                        mesh.vertices.push(egui::epaint::Vertex {
                            pos: Pos2::new(bx - bar_half_w, y_top),
                            uv,
                            color: col,
                        });
                        mesh.vertices.push(egui::epaint::Vertex {
                            pos: Pos2::new(bx + bar_half_w, y_top),
                            uv,
                            color: col,
                        });
                        mesh.vertices.push(egui::epaint::Vertex {
                            pos: Pos2::new(bx + bar_half_w, y_bot),
                            uv,
                            color: col,
                        });
                        mesh.vertices.push(egui::epaint::Vertex {
                            pos: Pos2::new(bx - bar_half_w, y_bot),
                            uv,
                            color: col,
                        });
                        mesh.indices.extend_from_slice(&[
                            base,
                            base + 1,
                            base + 2,
                            base,
                            base + 2,
                            base + 3,
                        ]);
                    }
                    if !mesh.indices.is_empty() {
                        clip_painter.add(egui::Shape::mesh(mesh));
                    }
                }
            }

            // Clip label header bar
            let hdr_rect = Rect::from_min_max(
                clip_rect.min,
                Pos2::new(
                    clip_rect.right(),
                    (clip_rect.top() + 14.0).min(clip_rect.bottom()),
                ),
            );
            clip_painter.rect_filled(
                hdr_rect,
                CornerRadius::ZERO,
                Color32::from_rgba_unmultiplied(12, 16, 22, 175),
            );
            let asset_name = project
                .media
                .get(clip.source)
                .map(|a| a.name.as_str())
                .unwrap_or(lang.t("clip", "клип"));
            let base_label = if clip.link.is_some() {
                format!("<> {asset_name}")
            } else {
                asset_name.to_string()
            };
            let label = if is_missing {
                format!("! {}: {base_label}", lang.t("Offline", "Нет файла"))
            } else {
                base_label
            };
            clip_painter.text(
                Pos2::new(clip_rect.left() + 5.0, clip_rect.top() + 1.0),
                egui::Align2::LEFT_TOP,
                label,
                FontId::proportional(10.5),
                if is_missing {
                    Color32::from_rgb(254, 202, 202)
                } else {
                    Color32::from_rgb(235, 240, 248)
                },
            );

            // Clip-attached markers (small colored diamond on top header)
            for m in &project.timeline.markers {
                if m.clip_id == Some(clip.id)
                    && let Some(mt) = project.timeline.marker_timeline_time(m)
                {
                    let mx = state.time_to_x(mt, canvas_left);
                    if mx >= vis_left && mx <= vis_right {
                        let [r, g, b] = m.color.rgb();
                        let mc = Color32::from_rgb(r, g, b);
                        let cy = clip_rect.top() + 7.0;
                        let diamond = vec![
                            Pos2::new(mx, cy - 4.5),
                            Pos2::new(mx + 4.5, cy),
                            Pos2::new(mx, cy + 4.5),
                            Pos2::new(mx - 4.5, cy),
                        ];
                        clip_painter.add(egui::Shape::convex_polygon(diamond, mc, Stroke::NONE));
                    }
                }
            }

            // Slip / Slide live readout badge on dragged clip
            if let Some(ActiveTimelineDrag::Slip {
                clip_id,
                preview_delta,
                ..
            }) = &state.active_drag
                && *clip_id == clip.id
            {
                clip_painter.text(
                    clip_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    format!("Slip {:+.2}s", preview_delta.as_secs_f64()),
                    FontId::monospace(11.0),
                    Color32::from_rgb(250, 204, 21),
                );
            } else if let Some(ActiveTimelineDrag::Slide {
                clip_id,
                preview_delta,
                ..
            }) = &state.active_drag
                && *clip_id == clip.id
            {
                clip_painter.text(
                    clip_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    format!("Slide {:+.2}s", preview_delta.as_secs_f64()),
                    FontId::monospace(11.0),
                    Color32::from_rgb(250, 204, 21),
                );
            }

            // Border
            let stroke = if is_selected {
                Stroke::new(2.0, Color32::from_rgb(56, 189, 248))
            } else {
                Stroke::new(1.0, Color32::from_rgb(70, 82, 102))
            };
            painter.rect_stroke(
                clip_rect,
                CornerRadius::same(4),
                stroke,
                egui::StrokeKind::Inside,
            );

            // Clip interactions (select, trim/ripple/rolling, move/group-move/slip/slide, RMB menu)
            if enabled && clip_rect.width() >= 6.0 && !trk.locked {
                let left_edge_r = Rect::from_min_max(
                    clip_rect.min,
                    Pos2::new(
                        (clip_rect.left() + TRIM_HANDLE_PX).min(clip_rect.center().x),
                        clip_rect.bottom(),
                    ),
                );
                let right_edge_r = Rect::from_min_max(
                    Pos2::new(
                        (clip_rect.right() - TRIM_HANDLE_PX).max(clip_rect.center().x),
                        clip_rect.top(),
                    ),
                    clip_rect.max,
                );

                // Neighbor lookup for Rolling Edit
                let left_touching = if clip_idx > 0
                    && trk.clips[clip_idx - 1].timeline_end() == clip.timeline_start
                {
                    Some((trk.clips[clip_idx - 1].id, clip.id, clip.timeline_start))
                } else {
                    None
                };
                let right_touching = if clip_idx + 1 < trk.clips.len()
                    && clip.timeline_end() == trk.clips[clip_idx + 1].timeline_start
                {
                    Some((clip.id, trk.clips[clip_idx + 1].id, clip.timeline_end()))
                } else {
                    None
                };

                let left_edge_vis = left_edge_r.intersect(visible_canvas_rect);
                if left_edge_vis.is_positive() || is_dragged_clip {
                    let l_resp = ui.interact(
                        if left_edge_vis.is_positive() {
                            left_edge_vis
                        } else {
                            Rect::NOTHING
                        },
                        ui.make_persistent_id(("trim_l", clip.id)),
                        Sense::drag(),
                    );
                    if l_resp.dragged() || l_resp.hovered() {
                        any_clip_interacted = true;
                    }
                    if (l_resp.hovered() || l_resp.dragged_by(PointerButton::Primary))
                        && state.pan_drag.is_none()
                        && state.hscroll_drag.is_none()
                    {
                        ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                    }
                    if edit_tool == EditTool::Rolling
                        && let Some((lid, rid, junc)) = left_touching
                    {
                        handle_rolling_drag(
                            ui,
                            &l_resp,
                            slot.id,
                            lid,
                            rid,
                            junc,
                            canvas_left,
                            playback.playhead(),
                            project,
                            state,
                            actions,
                        );
                    } else {
                        handle_trim_drag(
                            ui,
                            &l_resp,
                            clip,
                            TrimEdge::Left,
                            edit_tool == EditTool::Ripple,
                            canvas_left,
                            playback.playhead(),
                            project,
                            state,
                            actions,
                        );
                    }
                }

                let right_edge_vis = right_edge_r.intersect(visible_canvas_rect);
                if right_edge_vis.is_positive() || is_dragged_clip {
                    let r_resp = ui.interact(
                        if right_edge_vis.is_positive() {
                            right_edge_vis
                        } else {
                            Rect::NOTHING
                        },
                        ui.make_persistent_id(("trim_r", clip.id)),
                        Sense::drag(),
                    );
                    if r_resp.dragged() || r_resp.hovered() {
                        any_clip_interacted = true;
                    }
                    if (r_resp.hovered() || r_resp.dragged_by(PointerButton::Primary))
                        && state.pan_drag.is_none()
                        && state.hscroll_drag.is_none()
                    {
                        ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                    }
                    if edit_tool == EditTool::Rolling
                        && let Some((lid, rid, junc)) = right_touching
                    {
                        handle_rolling_drag(
                            ui,
                            &r_resp,
                            slot.id,
                            lid,
                            rid,
                            junc,
                            canvas_left,
                            playback.playhead(),
                            project,
                            state,
                            actions,
                        );
                    } else {
                        handle_trim_drag(
                            ui,
                            &r_resp,
                            clip,
                            TrimEdge::Right,
                            edit_tool == EditTool::Ripple,
                            canvas_left,
                            playback.playhead(),
                            project,
                            state,
                            actions,
                        );
                    }
                }

                let body_r = Rect::from_min_max(
                    Pos2::new(left_edge_r.right(), clip_rect.top()),
                    Pos2::new(
                        right_edge_r.left().max(left_edge_r.right()),
                        clip_rect.bottom(),
                    ),
                );
                let body_vis = body_r.intersect(visible_canvas_rect);
                if body_vis.is_positive() || is_dragged_clip {
                    let b_resp = ui.interact(
                        if body_vis.is_positive() {
                            body_vis
                        } else {
                            Rect::NOTHING
                        },
                        ui.make_persistent_id(("clip_body", clip.id)),
                        Sense::click_and_drag(),
                    );
                    if b_resp.hovered() || b_resp.dragged() || b_resp.clicked() {
                        any_clip_interacted = true;
                    }

                    // Multi-select click handling (Shift+Click adds, Ctrl+Click toggles, plain click selects)
                    if b_resp.clicked_by(PointerButton::Primary) {
                        let mods = ui.input(|i| i.modifiers);
                        if mods.ctrl || mods.command {
                            actions.push(AppAction::ToggleSelectClip(clip.id));
                        } else if mods.shift {
                            actions.push(AppAction::AddSelectClip(clip.id));
                        } else {
                            actions.push(AppAction::SelectClip(Some(clip.id)));
                        }
                    }

                    // Right-click context menu on clip
                    b_resp.context_menu(|ui| {
                        if !is_selected {
                            actions.push(AppAction::SelectClip(Some(clip.id)));
                        }
                        if ui
                            .button(lang.t("Split at Playhead (S)", "Разрезать по курсору (S)"))
                            .clicked()
                        {
                            actions.push(AppAction::SplitAtPlayhead);
                            ui.close();
                        }
                        if ui
                            .button(lang.t("Copy (Ctrl+C)", "Копировать (Ctrl+C)"))
                            .clicked()
                        {
                            actions.push(AppAction::CopySelected);
                            ui.close();
                        }
                        ui.separator();
                        if ui.button(lang.t("Delete (Del)", "Удалить (Del)")).clicked() {
                            actions.push(AppAction::DeleteSelected);
                            ui.close();
                        }
                        if ui
                            .button(lang.t(
                                "Ripple Delete (Shift+Del)",
                                "Удалить со сдвигом (Shift+Del)",
                            ))
                            .clicked()
                        {
                            actions.push(AppAction::RippleDeleteSelected);
                            ui.close();
                        }
                        ui.separator();
                        if clip.link.is_some() {
                            if ui
                                .button(lang.t("Unlink Clips", "Развязать клипы"))
                                .clicked()
                            {
                                actions.push(AppAction::ExecuteCommand(Box::new(
                                    UnlinkClips::new(vec![clip.id]),
                                )));
                                ui.close();
                            }
                        } else if selected_clips.len() >= 2
                            && ui
                                .button(lang.t("Link Selected Clips", "Связать выбранные"))
                                .clicked()
                        {
                            actions.push(AppAction::ExecuteCommand(Box::new(LinkClips::new(
                                selected_clips.iter().copied().collect(),
                            ))));
                            ui.close();
                        }
                        if ui
                            .button(lang.t("Add Clip Marker", "Добавить маркер на клип"))
                            .clicked()
                        {
                            let ph = playback.playhead();
                            let src_t = if clip.contains(ph) {
                                clip.timeline_to_source(ph)
                            } else {
                                clip.source_in
                                    + clip.source_duration().scale(kadr_core::Rational::new(1, 2))
                            };
                            actions.push(AppAction::AddMarkerAt {
                                time: src_t,
                                clip_id: Some(clip.id),
                            });
                            ui.close();
                        }
                        if trk.kind == TrackKind::Video
                            && ui
                                .button(lang.t("Reset Transform", "Сбросить трансформацию"))
                                .clicked()
                        {
                            actions.push(AppAction::ExecuteCommand(Box::new(SetClipProps::new(
                                clip.id,
                                ClipPropsSnapshot {
                                    transform: Default::default(),
                                    opacity: 1.0,
                                    audio: clip.audio,
                                    color_adjust: clip.color_adjust(),
                                },
                                None,
                            ))));
                            ui.close();
                        }
                    });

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
                                let group_ids = if selected_clips.contains(&clip.id)
                                    && selected_clips.len() > 1
                                {
                                    selected_clips.iter().copied().collect()
                                } else {
                                    actions.push(AppAction::SelectClip(Some(clip.id)));
                                    vec![clip.id]
                                };
                                state.active_drag = Some(ActiveTimelineDrag::Move {
                                    clip_id: clip.id,
                                    group_ids,
                                    orig_track: slot.id,
                                    orig_start: clip.timeline_start,
                                    grab_offset_secs: (grab_x - x0) / state.px_per_sec,
                                    preview_track: slot.id,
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
                                let raw_x_secs = ((ptr.x - canvas_left) / px_per_sec + scroll_secs)
                                    .max(0.0)
                                    as f64;
                                let unlinked = ui.input(|i| i.modifiers.alt);
                                // Compute earliest clip start in the moved group (including linked
                                // siblings when !unlinked) so the whole group stops together at t = 0
                                // without collapsing clips onto each other.
                                let mut excluded_clips: Vec<ClipId> =
                                    Vec::with_capacity(group_ids.len() + 2);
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
                                            for (_, sib_id) in
                                                project.timeline.linked_clip_ids(link)
                                            {
                                                if !excluded_clips.contains(&sib_id) {
                                                    excluded_clips.push(sib_id);
                                                }
                                                if let Some((_, sclip)) =
                                                    project.timeline.find_clip(sib_id)
                                                    && sclip.timeline_start < min_group_start
                                                {
                                                    min_group_start = sclip.timeline_start;
                                                }
                                            }
                                        }
                                    }
                                }
                                let min_allowed_start =
                                    Time((*orig_start - min_group_start).0.max(0));
                                let min_allowed_s = min_allowed_start.as_secs_f64();
                                let raw_s =
                                    (raw_x_secs - *grab_offset_secs as f64).max(min_allowed_s);
                                let (snapped, mut snap_line) = snap_clip_move(
                                    raw_s,
                                    clip.duration.as_secs_f64(),
                                    playback.playhead().as_secs_f64(),
                                    project,
                                    &excluded_clips,
                                    px_per_sec,
                                );
                                let clamped_start =
                                    Time(Time::from_secs_f64(snapped).0.max(min_allowed_start.0));
                                if clamped_start.as_secs_f64() > snapped + 1e-6 {
                                    snap_line = None;
                                }
                                *preview_start = clamped_start;
                                *snap_secs = snap_line;
                                if let Some(target_slot) = track_slots.iter().find(|s| {
                                    s.kind == trk.kind
                                        && !s.locked
                                        && s.rect.y_range().contains(ptr.y)
                                }) {
                                    *preview_track = target_slot.id;
                                }
                            }
                            Some(ActiveTimelineDrag::Slip {
                                clip_id,
                                anchor_x,
                                preview_delta,
                            }) if *clip_id == clip.id => {
                                ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                                let dx_secs =
                                    (ptr.x - *anchor_x) as f64 / px_per_sec.max(1.0) as f64;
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
                                let dx_secs =
                                    (ptr.x - *anchor_x) as f64 / px_per_sec.max(1.0) as f64;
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
                                                for (_, sib_id) in
                                                    project.timeline.linked_clip_ids(link)
                                                {
                                                    if let Some((_, sclip)) =
                                                        project.timeline.find_clip(sib_id)
                                                        && sclip.timeline_start < min_group_start
                                                    {
                                                        min_group_start = sclip.timeline_start;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    let delta = Time(
                                        (preview_start - orig_start).0.max(-min_group_start.0),
                                    );
                                    let mut moves = Vec::with_capacity(group_ids.len());
                                    if group_ids.len() <= 1 {
                                        moves.push(ClipMove {
                                            clip_id,
                                            new_track: preview_track,
                                            new_start: Time((orig_start + delta).0.max(0)),
                                        });
                                    } else {
                                        for gid in group_ids {
                                            if let Some((gtrk, gclip)) =
                                                project.timeline.find_clip(gid)
                                            {
                                                let new_trk = if gid == clip_id {
                                                    preview_track
                                                } else {
                                                    gtrk.id
                                                };
                                                let new_s =
                                                    Time((gclip.timeline_start + delta).0.max(0));
                                                moves.push(ClipMove {
                                                    clip_id: gid,
                                                    new_track: new_trk,
                                                    new_start: new_s,
                                                });
                                            }
                                        }
                                    }
                                    actions.push(AppAction::ExecuteCommand(Box::new(
                                        MoveClips::new(moves, unlinked),
                                    )));
                                }
                            }
                            Some(ActiveTimelineDrag::Slip {
                                clip_id,
                                preview_delta,
                                ..
                            }) if clip_id == clip.id => {
                                if preview_delta != Time::ZERO {
                                    actions.push(AppAction::ExecuteCommand(Box::new(
                                        SlipClip::new(clip_id, preview_delta, unlinked),
                                    )));
                                }
                            }
                            Some(ActiveTimelineDrag::Slide {
                                clip_id,
                                preview_delta,
                                ..
                            }) if clip_id == clip.id => {
                                if preview_delta != Time::ZERO {
                                    actions.push(AppAction::ExecuteCommand(Box::new(
                                        SlideClip::new(clip_id, preview_delta, unlinked),
                                    )));
                                }
                            }
                            other => {
                                state.active_drag = other;
                            }
                        }
                    }
                }
            }
        }

        // Paint transition overlays on this track (culled & clamped to visible canvas)
        for tr in &trk.transitions {
            if let Some(left) = trk.find_clip(tr.left) {
                let (t0, t1) = tr.span_at_junction(left.timeline_end());
                let x0 = state.time_to_x(t0, canvas_left);
                let x1 = state.time_to_x(t1, canvas_left);
                let tr_rect = Rect::from_min_max(
                    Pos2::new(x0, slot.rect.top() + 6.0),
                    Pos2::new(x1.max(x0 + 12.0), slot.rect.bottom() - 6.0),
                );
                let tr_vis = tr_rect.intersect(visible_canvas_rect);
                if !tr_vis.is_positive() {
                    continue;
                }
                let sel = selected_transition == Some((slot.id, tr.id));
                let bg = if sel {
                    Color32::from_rgba_unmultiplied(251, 191, 36, 175)
                } else {
                    Color32::from_rgba_unmultiplied(56, 189, 248, 120)
                };
                painter.rect_filled(tr_rect, CornerRadius::same(3), bg);
                painter.rect_stroke(
                    tr_rect,
                    CornerRadius::same(3),
                    Stroke::new(1.5, Color32::from_rgb(250, 204, 21)),
                    egui::StrokeKind::Inside,
                );
                painter.text(
                    tr_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "><",
                    FontId::proportional(13.0),
                    Color32::WHITE,
                );
                if enabled {
                    let tr_resp = ui.interact(
                        tr_vis,
                        ui.make_persistent_id(("tr_sel", tr.id)),
                        Sense::click(),
                    );
                    if tr_resp.clicked_by(PointerButton::Primary) {
                        any_clip_interacted = true;
                        actions.push(AppAction::SelectTransition(Some((slot.id, tr.id))));
                    }
                }
            }
        }
    }

    // 3b. Empty-canvas interactions: Marquee box multi-selection & empty-lane RMB context menu
    if enabled {
        let bg_resp = ui.interact(
            visible_canvas_rect,
            ui.make_persistent_id("timeline_empty_canvas"),
            Sense::click_and_drag(),
        );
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
                for (cid, crect) in &rendered_clip_rects {
                    if mrect.intersects(*crect) && !hits.contains(cid) {
                        hits.push(*cid);
                    }
                }
                actions.push(AppAction::SelectClips(hits));
                state.active_drag = None;
            }
        }

        if bg_resp.secondary_clicked()
            && let Some(pos) = bg_resp.interact_pointer_pos().or(ptr_pos)
        {
            state.context_menu_time =
                Some(Time::from_secs_f64(state.x_to_secs(pos.x, canvas_left)));
        }
        let rmb_time = state
            .context_menu_time
            .unwrap_or_else(|| playback.playhead());
        bg_resp.context_menu(|ui| {
            if ui
                .button(lang.t("Paste Clips Here (Ctrl+V)", "Вставить клипы сюда (Ctrl+V)"))
                .clicked()
            {
                actions.push(AppAction::PasteAt(Some(rmb_time)));
                ui.close();
            }
            if ui
                .button(lang.t("Add Marker Here (M)", "Добавить маркер здесь (M)"))
                .clicked()
            {
                actions.push(AppAction::AddMarkerAt {
                    time: rmb_time,
                    clip_id: None,
                });
                ui.close();
            }
        });

        // 4. Drag-and-drop from Media Pool or Transitions onto timeline
        handle_external_drops(
            ui,
            project,
            &track_slots,
            &painter,
            canvas_left,
            state,
            lang,
            actions,
            &mut active_snap_secs,
        );
    }

    // 4b. Vertical dashed/subtle lines for timeline markers across tracks
    for m in &project.timeline.markers {
        if m.clip_id.is_none() {
            let mx = state.time_to_x(m.time, canvas_left);
            if mx >= canvas_left && mx <= canvas_right {
                let [r, g, b] = m.color.rgb();
                painter.line_segment(
                    [
                        Pos2::new(mx, tracks_clip_rect.top()),
                        Pos2::new(mx, tracks_clip_rect.bottom()),
                    ],
                    Stroke::new(1.0, Color32::from_rgba_unmultiplied(r, g, b, 90)),
                );
            }
        }
    }

    // 5. Snap guide line
    if let Some(snap_s) = active_snap_secs {
        let sx = state.time_to_x(Time::from_secs_f64(snap_s), canvas_left);
        painter.line_segment(
            [
                Pos2::new(sx, tracks_clip_rect.top()),
                Pos2::new(sx, tracks_clip_rect.bottom()),
            ],
            Stroke::new(1.5, Color32::from_rgb(250, 204, 21)),
        );
    }

    // 6. Playhead vertical line across tracks
    let ph_x = state.time_to_x(playback.playhead(), canvas_left);
    if ph_x >= canvas_left && ph_x <= canvas_right {
        painter.line_segment(
            [
                Pos2::new(ph_x, tracks_clip_rect.top()),
                Pos2::new(ph_x, tracks_clip_rect.bottom()),
            ],
            Stroke::new(1.8, Color32::from_rgb(248, 113, 113)),
        );
    }

    // 7. Interactive horizontal scrollbar along canvas_left..canvas_right (anchored at full_rect bottom)
    let track_bottom = full_rect.bottom() - 1.0;
    let track_top = (track_bottom - HSCROLL_H).max(tracks_clip_rect.bottom() + 2.0);
    let track_rect = Rect::from_min_max(
        Pos2::new(canvas_left, track_top),
        Pos2::new(canvas_right, track_bottom),
    );
    if track_rect.width() >= 12.0 && track_rect.height() >= 8.0 {
        let visible_secs = canvas_w / state.px_per_sec.max(1.0);
        let timeline_dur_secs = project.timeline.duration().as_secs_f64() as f32;
        let hscroll_resp = ui.interact(
            track_rect,
            ui.make_persistent_id("timeline_hscroll"),
            Sense::click_and_drag(),
        );
        let (primary_pressed, primary_down, hs_ptr) = if enabled {
            ui.input(|i| {
                (
                    i.pointer.button_pressed(PointerButton::Primary),
                    i.pointer.button_down(PointerButton::Primary),
                    i.pointer.interact_pos().or_else(|| i.pointer.hover_pos()),
                )
            })
        } else {
            (false, false, None)
        };

        if enabled && state.active_drag.is_none() && state.pan_drag.is_none() {
            if primary_pressed
                && hscroll_resp.hovered()
                && let Some(ptr) = hs_ptr
                && track_rect.contains(ptr)
            {
                let m = compute_hscroll_metrics(
                    timeline_dur_secs,
                    visible_secs,
                    state.scroll_secs,
                    track_rect.width(),
                );
                let thumb_left = track_rect.left() + m.thumb_offset_x;
                let thumb_right = thumb_left + m.thumb_w;
                if ptr.x >= thumb_left && ptr.x <= thumb_right {
                    state.hscroll_drag = Some(HScrollDrag {
                        grab_offset_x: ptr.x - thumb_left,
                        anchor_total_secs: m.total_secs,
                    });
                } else {
                    let target_left = (ptr.x - m.thumb_w * 0.5)
                        .clamp(track_rect.left(), track_rect.left() + m.travel);
                    state.scroll_secs = scroll_secs_from_thumb_left(
                        target_left,
                        track_rect.left(),
                        m.travel,
                        m.max_scroll,
                    );
                    state.hscroll_drag = Some(HScrollDrag {
                        grab_offset_x: m.thumb_w * 0.5,
                        anchor_total_secs: m.total_secs,
                    });
                }
            }

            if let Some(drag) = state.hscroll_drag {
                if primary_down {
                    let m = compute_hscroll_metrics_for_total(
                        drag.anchor_total_secs,
                        visible_secs,
                        state.scroll_secs,
                        track_rect.width(),
                    );
                    if let Some(ptr) = hs_ptr {
                        let target_left = (ptr.x - drag.grab_offset_x)
                            .clamp(track_rect.left(), track_rect.left() + m.travel);
                        state.scroll_secs = scroll_secs_from_thumb_left(
                            target_left,
                            track_rect.left(),
                            m.travel,
                            m.max_scroll,
                        );
                    }
                } else {
                    state.hscroll_drag = None;
                }
            }
        } else {
            state.hscroll_drag = None;
        }

        let m_disp = if let Some(drag) = state.hscroll_drag {
            compute_hscroll_metrics_for_total(
                drag.anchor_total_secs,
                visible_secs,
                state.scroll_secs,
                track_rect.width(),
            )
        } else {
            compute_hscroll_metrics(
                timeline_dur_secs,
                visible_secs,
                state.scroll_secs,
                track_rect.width(),
            )
        };
        let t_left = track_rect.left() + m_disp.thumb_offset_x + 1.0;
        let t_right = (track_rect.left() + m_disp.thumb_offset_x + m_disp.thumb_w - 1.0)
            .max(t_left + 8.0)
            .min(track_rect.right() - 1.0);
        let thumb_rect = Rect::from_min_max(
            Pos2::new(t_left, track_rect.top() + 2.0),
            Pos2::new(t_right, track_rect.bottom() - 2.0),
        );
        let thumb_hovered =
            hscroll_resp.hovered() && hs_ptr.is_some_and(|p| thumb_rect.contains(p));
        if state.hscroll_drag.is_some() {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        } else if thumb_hovered {
            ui.ctx().set_cursor_icon(CursorIcon::Grab);
        } else if hscroll_resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }

        let sb_painter = ui.painter();
        sb_painter.rect_filled(
            track_rect,
            CornerRadius::same(4),
            Color32::from_rgb(16, 18, 24),
        );
        sb_painter.rect_stroke(
            track_rect,
            CornerRadius::same(4),
            Stroke::new(1.0, Color32::from_rgb(42, 47, 58)),
            egui::StrokeKind::Inside,
        );
        let thumb_col = if state.hscroll_drag.is_some() {
            Color32::from_rgb(56, 189, 248)
        } else if thumb_hovered {
            Color32::from_rgb(110, 124, 148)
        } else {
            Color32::from_rgb(72, 82, 102)
        };
        sb_painter.rect_filled(thumb_rect, CornerRadius::same(4), thumb_col);
    }

    state.scroll_secs = state.scroll_secs.max(0.0);
    if state.pan_drag.is_some() {
        ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_trim_drag(
    ui: &egui::Ui,
    resp: &egui::Response,
    clip: &kadr_core::Clip,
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
fn handle_rolling_drag(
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
fn handle_external_drops(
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

#[allow(clippy::too_many_arguments)]
fn draw_ruler(
    ui: &mut egui::Ui,
    rect: Rect,
    project: &Project,
    playback: &mut PlaybackEngine,
    state: &TimelineViewState,
    lang: Language,
    actions: &mut Vec<AppAction>,
) {
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, 0.0, Color32::from_rgb(20, 22, 28));
    painter.line_segment(
        [rect.left_bottom(), rect.right_bottom()],
        Stroke::new(1.0, Color32::from_rgb(55, 62, 76)),
    );

    let step_secs = choose_tick_step(state.px_per_sec);
    let start_s = (state.scroll_secs as f64 / step_secs).floor().max(0.0) * step_secs;
    let end_s = state.x_to_secs(rect.right(), rect.left()) + step_secs;

    let mut t = start_s;
    while t <= end_s {
        let x = state.time_to_x(Time::from_secs_f64(t), rect.left());
        painter.line_segment(
            [
                Pos2::new(x, rect.bottom() - 10.0),
                Pos2::new(x, rect.bottom()),
            ],
            Stroke::new(1.0, Color32::from_rgb(130, 140, 158)),
        );
        let label = Time::from_secs_f64(t).format_timecode(project.settings.fps);
        painter.text(
            Pos2::new(x + 3.0, rect.top() + 3.0),
            egui::Align2::LEFT_TOP,
            label,
            FontId::monospace(10.0),
            Color32::from_rgb(165, 175, 192),
        );
        t += step_secs;
    }

    // Timeline markers rendered as colored flags along the bottom half of the ruler
    let enabled = ui.is_enabled();
    for m in &project.timeline.markers {
        if m.clip_id.is_some() {
            continue;
        }
        let mx = state.time_to_x(m.time, rect.left());
        if mx < rect.left() - 8.0 || mx > rect.right() + 8.0 {
            continue;
        }
        let [r, g, b] = m.color.rgb();
        let mc = Color32::from_rgb(r, g, b);
        let flag_poly = vec![
            Pos2::new(mx - 5.0, rect.bottom() - 12.0),
            Pos2::new(mx + 5.0, rect.bottom() - 12.0),
            Pos2::new(mx + 5.0, rect.bottom() - 5.0),
            Pos2::new(mx, rect.bottom()),
            Pos2::new(mx - 5.0, rect.bottom() - 5.0),
        ];
        painter.add(egui::Shape::convex_polygon(flag_poly, mc, Stroke::NONE));

        if !enabled {
            continue;
        }
        let hit_r = Rect::from_min_max(
            Pos2::new(mx - 6.0, rect.bottom() - 14.0),
            Pos2::new(mx + 6.0, rect.bottom()),
        );
        let m_resp = ui.interact(
            hit_r,
            ui.make_persistent_id(("marker_flag", m.id)),
            Sense::click(),
        );
        let tip = if m.label.is_empty() {
            m.time.format_timecode(project.settings.fps)
        } else {
            format!(
                "{} ({})",
                m.label,
                m.time.format_timecode(project.settings.fps)
            )
        };
        if m_resp
            .clone()
            .on_hover_text(tip)
            .clicked_by(PointerButton::Primary)
        {
            playback.pause();
            playback.seek(m.time);
        }
        let marker_id = m.id;
        m_resp.context_menu(|ui| {
            if ui
                .button(lang.t("Edit Marker Comment...", "Изменить комментарий..."))
                .clicked()
            {
                actions.push(AppAction::EditMarkerPrompt(marker_id));
                ui.close();
            }
            ui.horizontal(|ui| {
                for col in MarkerColor::ALL {
                    let [cr, cg, cb] = col.rgb();
                    let btn = egui::Button::new("  ").fill(Color32::from_rgb(cr, cg, cb));
                    if ui.add(btn).on_hover_text(col.name()).clicked() {
                        actions.push(AppAction::ExecuteCommand(Box::new(UpdateMarker::new(
                            marker_id,
                            None,
                            None,
                            Some(col),
                        ))));
                        ui.close();
                    }
                }
            });
            ui.separator();
            if ui
                .button(lang.t("Delete Marker", "Удалить маркер"))
                .clicked()
            {
                actions.push(AppAction::ExecuteCommand(Box::new(RemoveMarker::new(
                    marker_id,
                ))));
                ui.close();
            }
        });
    }

    // Playhead cap on ruler
    let ph_x = state.time_to_x(playback.playhead(), rect.left());
    if ph_x >= rect.left() && ph_x <= rect.right() {
        let head = [
            Pos2::new(ph_x - 6.0, rect.top() + 2.0),
            Pos2::new(ph_x + 6.0, rect.top() + 2.0),
            Pos2::new(ph_x, rect.bottom()),
        ];
        painter.add(egui::Shape::convex_polygon(
            head.to_vec(),
            Color32::from_rgb(248, 113, 113),
            Stroke::NONE,
        ));
    }
}

fn choose_tick_step(px_per_sec: f32) -> f64 {
    for step in [0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 30.0, 60.0] {
        if step as f32 * px_per_sec >= 72.0 {
            return step;
        }
    }
    60.0
}

fn snap_time(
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

fn snap_clip_move(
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

#[cfg(test)]
mod tests {
    use super::*;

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
}

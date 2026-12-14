use super::context_menu::{show_clip_context_menu, show_track_header_context_menu};
use super::drag::{handle_clip_body_drag, handle_rolling_drag, handle_trim_drag};
use super::state::{
    ActiveTimelineDrag, DIVIDER_H, HEADER_W, HSCROLL_H, HSCROLL_ROW_H, HScrollDrag, TRACK_GAP,
    TRACK_H, TRIM_HANDLE_PX, TimelineViewState, TrackSlot, compute_hscroll_metrics,
    compute_hscroll_metrics_for_total, scroll_secs_from_thumb_left,
};
use crate::i18n::Language;
use crate::panels::{AppAction, EditTool};
use egui::{
    Color32, CornerRadius, CursorIcon, FontId, PointerButton, Pos2, Rect, Sense, Stroke, Vec2,
};
use kadr_audio::WaveformCache;
use kadr_core::{
    Clip, ClipId, MediaId, Project, SetTrackFlags, Time, Track, TrackId, TrackKind, TransitionId,
    TrimEdge,
};
use std::collections::{BTreeSet, HashMap, HashSet};

/// Renders the scrollable V/A track rows with headers and returns the collected `TrackSlot`s
/// alongside the scroll area's inner clipping rectangle.
pub(super) fn build_track_rows(
    ui: &mut egui::Ui,
    project: &Project,
    canvas_w: f32,
    lang: Language,
    actions: &mut Vec<AppAction>,
) -> (Vec<TrackSlot>, Rect) {
    let mut track_slots: Vec<TrackSlot> = Vec::new();
    let tracks_max_h = (ui.available_height() - HSCROLL_ROW_H - 2.0).max(16.0);
    let tracks_area = egui::ScrollArea::vertical()
        .min_scrolled_height(16.0)
        .max_height(tracks_max_h)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let mut build_row = |ui: &mut egui::Ui, trk: &Track| {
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
                    show_track_header_context_menu(&hdr_menu, trk, project, lang, actions);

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

    (track_slots, tracks_area.inner_rect)
}

fn compute_clip_display_geometry(
    clip: &Clip,
    slot_id: TrackId,
    active_drag: &Option<ActiveTimelineDrag>,
) -> (Time, Time, TrackId) {
    match active_drag {
        Some(ActiveTimelineDrag::Move {
            clip_id,
            orig_start: _,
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
                slot_id,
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
                        slot_id,
                    )
                } else {
                    (
                        *orig_start + *preview_delta,
                        (*orig_dur - *preview_delta).max(Time::from_millis(40)),
                        slot_id,
                    )
                }
            }
            TrimEdge::Right => (
                *orig_start,
                (*orig_dur + *preview_delta).max(Time::from_millis(40)),
                slot_id,
            ),
        },
        Some(ActiveTimelineDrag::Rolling {
            left_clip_id,
            preview_delta,
            ..
        }) if *left_clip_id == clip.id => (
            clip.timeline_start,
            (clip.duration + *preview_delta).max(Time::from_millis(40)),
            slot_id,
        ),
        Some(ActiveTimelineDrag::Rolling {
            right_clip_id,
            preview_delta,
            ..
        }) if *right_clip_id == clip.id => (
            clip.timeline_start + *preview_delta,
            (clip.duration - *preview_delta).max(Time::from_millis(40)),
            slot_id,
        ),
        Some(ActiveTimelineDrag::Slide {
            clip_id,
            orig_start,
            preview_delta,
            ..
        }) if *clip_id == clip.id => (
            Time((*orig_start + *preview_delta).0.max(0)),
            clip.duration,
            slot_id,
        ),
        _ => (clip.timeline_start, clip.duration, slot_id),
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_clip_visuals(
    painter: &egui::Painter,
    clip: &Clip,
    trk_kind: TrackKind,
    clip_rect: Rect,
    clip_visible: Rect,
    canvas_left: f32,
    canvas_right: f32,
    is_selected: bool,
    is_missing: bool,
    project: &Project,
    thumbnails: &HashMap<MediaId, egui::TextureHandle>,
    waveforms: &WaveformCache,
    lang: Language,
    state: &mut TimelineViewState,
) {
    let fill = if is_missing {
        Color32::from_rgb(122, 34, 38)
    } else if trk_kind == TrackKind::Video {
        Color32::from_rgb(38, 71, 117)
    } else {
        Color32::from_rgb(28, 92, 78)
    };
    painter.rect_filled(clip_rect, CornerRadius::same(4), fill);

    // Paint thumbnail strip or waveform inside visible clip bounds only
    let clip_painter = painter.with_clip_rect(clip_visible);
    let vis_left = clip_rect.left().max(canvas_left);
    let vis_right = clip_rect.right().min(canvas_right);
    if trk_kind == TrackKind::Video {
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
            let frac0 = ((vis_left - clip_rect.left()) / clip_rect.width()).clamp(0.0, 1.0) as f64;
            let frac1 = ((vis_right - clip_rect.left()) / clip_rect.width()).clamp(0.0, 1.0) as f64;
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
}

#[allow(clippy::too_many_arguments)]
fn interact_clip(
    ui: &mut egui::Ui,
    trk: &Track,
    clip_idx: usize,
    slot: &TrackSlot,
    clip_rect: Rect,
    visible_canvas_rect: Rect,
    x0: f32,
    canvas_left: f32,
    is_selected: bool,
    is_dragged_clip: bool,
    playhead: Time,
    project: &Project,
    track_slots: &[TrackSlot],
    selected_clips: &BTreeSet<ClipId>,
    edit_tool: EditTool,
    lang: Language,
    state: &mut TimelineViewState,
    actions: &mut Vec<AppAction>,
    any_clip_interacted: &mut bool,
) {
    let clip = &trk.clips[clip_idx];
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
    let left_touching =
        if clip_idx > 0 && trk.clips[clip_idx - 1].timeline_end() == clip.timeline_start {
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
            *any_clip_interacted = true;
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
                playhead,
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
                playhead,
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
            *any_clip_interacted = true;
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
                playhead,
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
                playhead,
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
            *any_clip_interacted = true;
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

        show_clip_context_menu(
            &b_resp,
            clip,
            trk.kind,
            is_selected,
            selected_clips,
            playhead,
            lang,
            actions,
        );

        handle_clip_body_drag(
            ui,
            &b_resp,
            clip,
            slot.id,
            trk.kind,
            x0,
            canvas_left,
            playhead,
            project,
            track_slots,
            selected_clips,
            edit_tool,
            state,
            actions,
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint_and_interact_tracks(
    ui: &mut egui::Ui,
    painter: &egui::Painter,
    track_slots: &[TrackSlot],
    visible_canvas_rect: Rect,
    canvas_left: f32,
    canvas_right: f32,
    enabled: bool,
    playhead: Time,
    project: &Project,
    thumbnails: &HashMap<MediaId, egui::TextureHandle>,
    waveforms: &WaveformCache,
    missing_media: &HashSet<MediaId>,
    selected_clips: &BTreeSet<ClipId>,
    selected_transition: Option<(TrackId, TransitionId)>,
    edit_tool: EditTool,
    lang: Language,
    state: &mut TimelineViewState,
    actions: &mut Vec<AppAction>,
) -> (Vec<(ClipId, Rect)>, bool) {
    let vis_t0 = Time::from_secs_f64(state.scroll_secs as f64);
    let vis_t1 = Time::from_secs_f64(state.x_to_secs(canvas_right, canvas_left));
    let mut rendered_clip_rects: Vec<(ClipId, Rect)> = Vec::new();
    let mut any_clip_interacted = false;

    for slot in track_slots {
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
        let dragged_clip_id = state.dragged_clip_id();
        let extra_drag_idx = dragged_clip_id.and_then(|cid| {
            trk.clips
                .iter()
                .position(|c| c.id == cid)
                .filter(|idx| !vis_range.contains(idx))
        });

        for clip_idx in vis_range.chain(extra_drag_idx) {
            let clip = &trk.clips[clip_idx];
            let (disp_start, disp_dur, disp_track) =
                compute_clip_display_geometry(clip, slot.id, &state.active_drag);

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
            paint_clip_visuals(
                painter,
                clip,
                trk.kind,
                clip_rect,
                clip_visible,
                canvas_left,
                canvas_right,
                is_selected,
                is_missing,
                project,
                thumbnails,
                waveforms,
                lang,
                state,
            );

            if enabled && clip_rect.width() >= 6.0 && !trk.locked {
                interact_clip(
                    ui,
                    trk,
                    clip_idx,
                    slot,
                    clip_rect,
                    visible_canvas_rect,
                    x0,
                    canvas_left,
                    is_selected,
                    is_dragged_clip,
                    playhead,
                    project,
                    track_slots,
                    selected_clips,
                    edit_tool,
                    lang,
                    state,
                    actions,
                    &mut any_clip_interacted,
                );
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

    (rendered_clip_rects, any_clip_interacted)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint_canvas_overlays(
    painter: &egui::Painter,
    project: &Project,
    playhead: Time,
    active_snap_secs: Option<f64>,
    canvas_left: f32,
    canvas_right: f32,
    tracks_clip_rect: Rect,
    state: &TimelineViewState,
) {
    // Vertical lines for timeline markers across tracks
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

    // Snap guide line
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

    // Playhead vertical line across tracks
    let ph_x = state.time_to_x(playhead, canvas_left);
    if ph_x >= canvas_left && ph_x <= canvas_right {
        painter.line_segment(
            [
                Pos2::new(ph_x, tracks_clip_rect.top()),
                Pos2::new(ph_x, tracks_clip_rect.bottom()),
            ],
            Stroke::new(1.8, Color32::from_rgb(248, 113, 113)),
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn show_horizontal_scrollbar(
    ui: &mut egui::Ui,
    full_rect: Rect,
    tracks_clip_rect: Rect,
    canvas_left: f32,
    canvas_right: f32,
    canvas_w: f32,
    enabled: bool,
    project: &Project,
    state: &mut TimelineViewState,
) {
    let track_bottom = full_rect.bottom() - 1.0;
    let track_top = (track_bottom - HSCROLL_H).max(tracks_clip_rect.bottom() + 2.0);
    let track_rect = Rect::from_min_max(
        Pos2::new(canvas_left, track_top),
        Pos2::new(canvas_right, track_bottom),
    );
    if track_rect.width() < 12.0 || track_rect.height() < 8.0 {
        return;
    }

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
    let thumb_hovered = hscroll_resp.hovered() && hs_ptr.is_some_and(|p| thumb_rect.contains(p));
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

use super::TimelineCtx;
use super::state::{HEADER_W, RULER_H, TimelineViewState, WheelAction, apply_timeline_wheel};
use crate::i18n::Language;
use crate::panels::{AppAction, EditTool};
use egui::{Color32, FontId, PointerButton, Pos2, Rect, Sense, Stroke, Vec2};
use kadr_core::{AddTrack, MarkerColor, Project, RemoveMarker, Time, TrackKind, UpdateMarker};
use kadr_playback::PlaybackEngine;

pub(super) fn show_top_toolbar_and_ruler(
    ui: &mut egui::Ui,
    ctx: &TimelineCtx<'_>,
    playback: &mut PlaybackEngine,
    state: &mut TimelineViewState,
    actions: &mut Vec<AppAction>,
) {
    let project = ctx.project;
    let lang = ctx.lang;
    let edit_tool = ctx.edit_tool;
    let enabled = ctx.enabled;
    let canvas_left = ctx.canvas_left;
    let canvas_w = ctx.canvas_w;
    let full_rect = ctx.full_rect;
    let (row_rect, _) =
        ui.allocate_exact_size(Vec2::new(full_rect.width(), RULER_H), Sense::hover());
    let toolbar_rect =
        Rect::from_min_size(row_rect.min, Vec2::new((HEADER_W - 4.0).max(1.0), RULER_H));
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(toolbar_rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
        |ui| {
            ui.set_clip_rect(toolbar_rect);
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.spacing_mut().button_padding = Vec2::new(4.0, 2.0);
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
            ui.separator();
            if ui
                .selectable_label(state.follow_playhead, ">>")
                .on_hover_text(lang.t(
                    "Auto-scroll timeline with playhead",
                    "Автоскролл таймлайна за воспроизведением",
                ))
                .clicked()
            {
                state.follow_playhead = !state.follow_playhead;
            }
        },
    );

    let ruler_rect = Rect::from_min_size(
        Pos2::new(canvas_left, row_rect.top()),
        Vec2::new(canvas_w, RULER_H),
    );
    let ruler_resp = ui.interact(
        ruler_rect,
        ui.make_persistent_id("timeline_ruler"),
        Sense::click_and_drag(),
    );

    // Handle wheel zoom (Ctrl/Cmd+wheel) and horizontal wheel/Shift+wheel/ruler-wheel scroll
    // before drawing the ruler and before ScrollArea::vertical() consumes wheel deltas.
    // Use `rect_contains_pointer(canvas_rect)` so floating windows/popups and the left track-header
    // column are never hijacked by the timeline canvas.
    let wheel_canvas_rect = Rect::from_min_max(
        Pos2::new(canvas_left, full_rect.top()),
        Pos2::new(ctx.canvas_right, full_rect.bottom()),
    );
    if enabled
        && state.active_drag.is_none()
        && state.pan_drag.is_none()
        && state.hscroll_drag.is_none()
        && ui.rect_contains_pointer(wheel_canvas_rect)
        && let Some(hover_pos) = ui.ctx().pointer_hover_pos()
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
        for cs in project.timeline.caption_bounds_secs() {
            let d = (raw_s - cs).abs();
            if d < best_d {
                best_d = d;
                best = cs;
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
        if m_resp.hovered() {
            let tip = if m.label.is_empty() {
                m.time.format_timecode(project.settings.fps)
            } else {
                format!(
                    "{} ({})",
                    m.label,
                    m.time.format_timecode(project.settings.fps)
                )
            };
            m_resp.clone().on_hover_text(tip);
        }
        if m_resp.clicked_by(PointerButton::Primary) {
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

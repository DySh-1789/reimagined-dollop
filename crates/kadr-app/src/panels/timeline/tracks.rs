use super::TimelineCtx;
use super::context_menu::{
    show_clip_context_menu, show_track_header_context_menu, show_transition_context_menu,
};
use super::drag::{
    DragClipInfo, handle_audio_fade_drag, handle_audio_volume_drag, handle_caption_body_drag,
    handle_caption_trim_drag, handle_clip_body_drag, handle_rolling_drag, handle_trim_drag,
};
use super::state::{
    ActiveTimelineDrag, DIVIDER_H, HEADER_W, HSCROLL_H, HSCROLL_ROW_H, HScrollDrag, STATUS_BAR_H,
    TRACK_GAP, TRACK_H, TRIM_HANDLE_PX, TimelineViewState, TrackSlot, audio_gain_db_to_y,
    compute_hscroll_metrics, compute_hscroll_metrics_for_total, scroll_secs_from_thumb_left,
};
use crate::i18n::Language;
use crate::panels::{AppAction, EditTool};
use crate::theme;
use egui::{
    Color32, CornerRadius, CursorIcon, FontId, PointerButton, Pos2, Rect, Sense, Stroke, Vec2,
};
use kadr_core::{
    AddCaption, CaptionCue, Clip, ClipId, Project, RemoveCaption, ReplaceCaptions,
    SetCaptionsTrackFlags, SetTrackFlags, Time, Track, TrackId, TrackKind, TrimEdge,
};

const TITLE_ROW_H: f32 = 24.0;

pub(super) struct TrackRowsLayout {
    pub(super) track_slots: Vec<TrackSlot>,
    pub(super) titles_lane: Option<Rect>,
    pub(super) captions_lane: Option<Rect>,
    pub(super) pinned_top: f32,
    pub(super) tracks_clip_rect: Rect,
}

fn paint_header_stripe(ui: &egui::Ui, rect: Rect, color: Color32) {
    let stripe = Rect::from_min_max(
        rect.min,
        Pos2::new((rect.left() + 3.0).min(rect.right()), rect.bottom()),
    );
    ui.painter()
        .rect_filled(stripe, CornerRadius::same(1), color);
}

/// Renders pinned optional Titles & Captions strips above the vertically scrollable V/A track rows
/// with 3px colored left header stripes and returns the collected layout rects.
pub(super) fn build_track_rows(
    ui: &mut egui::Ui,
    project: &Project,
    canvas_w: f32,
    playhead: Time,
    lang: Language,
    actions: &mut Vec<AppAction>,
) -> TrackRowsLayout {
    let mut track_slots: Vec<TrackSlot> = Vec::new();
    let mut titles_lane: Option<Rect> = None;
    let mut captions_lane: Option<Rect> = None;
    let mut pinned_top: Option<f32> = None;

    // Pin compact Titles strip above scrollable V/A tracks when timeline has title overlays.
    if !project.timeline.titles.is_empty() {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let hdr_resp = ui
                .allocate_ui_with_layout(
                    Vec2::new(HEADER_W, TITLE_ROW_H),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.add_space(8.0);
                        ui.colored_label(theme::ACCENT_PURPLE, lang.t("T1 Titles", "T1 Титры"));
                    },
                )
                .response;
            paint_header_stripe(ui, hdr_resp.rect, theme::ACCENT_PURPLE);
            let (lane_rect, _) =
                ui.allocate_exact_size(Vec2::new(canvas_w, TITLE_ROW_H), Sense::hover());
            pinned_top.get_or_insert(lane_rect.top());
            titles_lane = Some(lane_rect);
        });
        ui.add_space(TRACK_GAP);
    }

    // Pin compact Captions strip above scrollable V/A tracks when timeline has subtitles.
    if !project.timeline.captions.is_empty()
        || project.timeline.captions_hidden
        || project.timeline.captions_locked
    {
        let cap_hidden = project.timeline.captions_hidden;
        let cap_locked = project.timeline.captions_locked;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let hdr_resp = ui
                .allocate_ui_with_layout(
                    Vec2::new(HEADER_W, TITLE_ROW_H),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        ui.add_space(8.0);
                        ui.colored_label(theme::ACCENT_AMBER, lang.t("CC Captions", "CC Субтитры"));
                        if ui
                            .selectable_label(cap_hidden, "M")
                            .on_hover_text(
                                lang.t("Hide / Show Captions", "Скрыть / Показать субтитры"),
                            )
                            .clicked()
                        {
                            actions.push(AppAction::ExecuteCommand(Box::new(
                                SetCaptionsTrackFlags::new(Some(!cap_hidden), None),
                            )));
                        }
                        if ui
                            .selectable_label(cap_locked, "L")
                            .on_hover_text(lang.t(
                                "Lock / Unlock Captions Track",
                                "Заблокировать / Разблокировать дорожку субтитров",
                            ))
                            .clicked()
                        {
                            actions.push(AppAction::ExecuteCommand(Box::new(
                                SetCaptionsTrackFlags::new(None, Some(!cap_locked)),
                            )));
                        }
                    },
                )
                .response;
            paint_header_stripe(ui, hdr_resp.rect, theme::ACCENT_AMBER);
            let hdr_menu = ui.interact(
                hdr_resp.rect,
                ui.make_persistent_id("cc_hdr_ctx"),
                Sense::click(),
            );
            hdr_menu.context_menu(|ui| {
                if !cap_locked
                    && ui
                        .button(lang.t("Add Caption at Playhead", "Добавить субтитр по курсору"))
                        .clicked()
                {
                    let cue = CaptionCue::new(
                        playhead,
                        playhead + Time::from_secs_f64(2.0),
                        lang.t("New caption", "Новый субтитр"),
                    );
                    let cid = cue.id;
                    actions.push(AppAction::ExecuteCommand(Box::new(AddCaption::new(cue))));
                    actions.push(AppAction::SelectCaption(Some(cid)));
                    ui.close();
                }
                if ui
                    .button(if cap_hidden {
                        lang.t("Show Captions", "Показать субтитры")
                    } else {
                        lang.t("Hide Captions", "Скрыть субтитры")
                    })
                    .clicked()
                {
                    actions.push(AppAction::ExecuteCommand(Box::new(
                        SetCaptionsTrackFlags::new(Some(!cap_hidden), None),
                    )));
                    ui.close();
                }
                if ui
                    .button(if cap_locked {
                        lang.t("Unlock Captions Track", "Разблокировать субтитры")
                    } else {
                        lang.t("Lock Captions Track", "Заблокировать субтитры")
                    })
                    .clicked()
                {
                    actions.push(AppAction::ExecuteCommand(Box::new(
                        SetCaptionsTrackFlags::new(None, Some(!cap_locked)),
                    )));
                    ui.close();
                }
                if !cap_locked {
                    ui.separator();
                    if ui
                        .button(lang.t("Clear All Captions", "Очистить все субтитры"))
                        .clicked()
                    {
                        actions.push(AppAction::ExecuteCommand(Box::new(ReplaceCaptions::new(
                            Vec::new(),
                        ))));
                        actions.push(AppAction::SelectCaption(None));
                        ui.close();
                    }
                }
            });

            let (lane_rect, _) =
                ui.allocate_exact_size(Vec2::new(canvas_w, TITLE_ROW_H), Sense::hover());
            pinned_top.get_or_insert(lane_rect.top());
            captions_lane = Some(lane_rect);
        });
        ui.add_space(TRACK_GAP);
    }

    let tracks_max_h = (ui.available_height() - HSCROLL_ROW_H - 2.0).max(16.0);
    let tracks_area = egui::ScrollArea::vertical()
        .min_scrolled_height(16.0)
        .max_height(tracks_max_h)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let mut build_row = |ui: &mut egui::Ui, trk: &Track| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    let stripe_col = if trk.kind == TrackKind::Video {
                        theme::ACCENT_BLUE
                    } else {
                        theme::ACCENT_EMERALD
                    };
                    let hdr_resp = ui
                        .allocate_ui_with_layout(
                            Vec2::new(HEADER_W, TRACK_H),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                ui.add_space(8.0);
                                ui.colored_label(stripe_col, &trk.name);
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
                            },
                        )
                        .response;
                    paint_header_stripe(ui, hdr_resp.rect, stripe_col);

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

    let tracks_clip_rect = tracks_area.inner_rect;
    TrackRowsLayout {
        track_slots,
        titles_lane,
        captions_lane,
        pinned_top: pinned_top.unwrap_or(tracks_clip_rect.top()),
        tracks_clip_rect,
    }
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

fn effective_audio_overlay_values(
    clip: &Clip,
    active_drag: &Option<ActiveTimelineDrag>,
) -> (Time, Time, f32) {
    let dsp = clip.audio_dsp();
    let mut fade_in = dsp.fade_in;
    let mut fade_out = dsp.fade_out;
    let mut gain_db = clip.audio.gain_db;
    match active_drag {
        Some(ActiveTimelineDrag::FadeIn {
            clip_id,
            preview_fade,
            ..
        }) if *clip_id == clip.id => {
            fade_in = *preview_fade;
        }
        Some(ActiveTimelineDrag::FadeOut {
            clip_id,
            preview_fade,
            ..
        }) if *clip_id == clip.id => {
            fade_out = *preview_fade;
        }
        Some(ActiveTimelineDrag::VolumeDrag {
            clip_id,
            preview_gain_db,
            ..
        }) if *clip_id == clip.id => {
            gain_db = *preview_gain_db;
        }
        _ => {}
    }
    (fade_in, fade_out, gain_db)
}

fn audio_fade_handle_geometry(
    clip_rect: Rect,
    fade_in: Time,
    fade_out: Time,
    px_per_sec: f32,
) -> (f32, f32, Pos2, Pos2) {
    let half_w = (clip_rect.width() * 0.5).max(0.0);
    let fade_in_px = (fade_in.as_secs_f64() as f32 * px_per_sec).clamp(0.0, half_w);
    let fade_out_px = (fade_out.as_secs_f64() as f32 * px_per_sec).clamp(0.0, half_w);
    let handle_y = (clip_rect.top() + 14.0).min(clip_rect.bottom() - 4.0);
    let fi_min = (clip_rect.left() + 5.0).min(clip_rect.center().x);
    let fo_max = (clip_rect.right() - 5.0).max(clip_rect.center().x);
    let fi_x = (clip_rect.left() + fade_in_px).clamp(fi_min, clip_rect.center().x);
    let fo_x = (clip_rect.right() - fade_out_px).clamp(clip_rect.center().x, fo_max);
    (
        fade_in_px,
        fade_out_px,
        Pos2::new(fi_x, handle_y),
        Pos2::new(fo_x, handle_y),
    )
}

fn paint_clip_visuals(
    painter: &egui::Painter,
    target: &ClipRenderTarget<'_>,
    ctx: &TimelineCtx<'_>,
    state: &mut TimelineViewState,
) {
    let clip = &target.trk.clips[target.clip_idx];
    let trk_kind = target.trk.kind;
    let clip_rect = target.rect;
    let clip_visible = target.visible;
    let canvas_left = ctx.canvas_left;
    let canvas_right = ctx.canvas_right;
    let is_selected = ctx.selected_clips.contains(&clip.id);
    let is_missing = ctx.missing_media.contains(&clip.source);
    let project = ctx.project;
    let thumbnails = ctx.thumbnails;
    let waveforms = ctx.waveforms;
    let lang = ctx.lang;
    let fill = if is_missing {
        Color32::from_rgb(112, 38, 40)
    } else if trk_kind == TrackKind::Video {
        Color32::from_rgb(44, 70, 102)
    } else {
        Color32::from_rgb(32, 76, 63)
    };
    painter.rect_filled(clip_rect, CornerRadius::same(3), fill);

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
            let col = Color32::from_rgb(92, 184, 154);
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
    let label: std::borrow::Cow<'_, str> = if is_missing {
        let offline = lang.t("Offline", "Нет файла");
        if clip.link.is_some() {
            std::borrow::Cow::Owned(format!("! {offline}: <> {asset_name}"))
        } else {
            std::borrow::Cow::Owned(format!("! {offline}: {asset_name}"))
        }
    } else if clip.link.is_some() {
        std::borrow::Cow::Owned(format!("<> {asset_name}"))
    } else {
        std::borrow::Cow::Borrowed(asset_name)
    };
    clip_painter.text(
        Pos2::new(clip_rect.left() + 5.0, clip_rect.top() + 1.0),
        egui::Align2::LEFT_TOP,
        label.as_ref(),
        FontId::proportional(10.5),
        if is_missing {
            Color32::from_rgb(254, 202, 202)
        } else {
            Color32::from_rgb(235, 240, 248)
        },
    );

    // Compact top-right clip badges: FX (effects/color), ◆ (keyframes), EQ (audio DSP)
    if clip_rect.width() >= 48.0 {
        let (cb, cc, cs) = clip.color_adjust();
        let has_color = cb.abs() > 1e-4 || (cc - 1.0).abs() > 1e-4 || (cs - 1.0).abs() > 1e-4;
        let has_fx = has_color || !clip.effects_params().is_default();
        let has_kf = !clip.keyframes.is_empty();
        let has_eq = !clip.audio_dsp().is_default();
        let mut badge_right = clip_rect.right() - 3.0;
        let badge_top = clip_rect.top() + 1.5;
        let badge_h = 11.0;
        let draw_badge =
            |badge_right: &mut f32, text: &str, width: f32, bg: Color32, fg: Color32| {
                let left = *badge_right - width;
                if left > clip_rect.left() + 28.0 {
                    let r =
                        Rect::from_min_size(Pos2::new(left, badge_top), Vec2::new(width, badge_h));
                    clip_painter.rect_filled(r, CornerRadius::same(2), bg);
                    clip_painter.text(
                        r.center(),
                        egui::Align2::CENTER_CENTER,
                        text,
                        FontId::monospace(8.5),
                        fg,
                    );
                    *badge_right = left - 2.0;
                }
            };
        if has_eq {
            draw_badge(
                &mut badge_right,
                "EQ",
                17.0,
                theme::ACCENT_EMERALD,
                Color32::WHITE,
            );
        }
        if has_kf {
            let left = badge_right - 12.0;
            if left > clip_rect.left() + 28.0 {
                let r = Rect::from_min_size(Pos2::new(left, badge_top), Vec2::new(12.0, badge_h));
                clip_painter.rect_filled(r, CornerRadius::same(2), theme::ACCENT_AMBER);
                crate::icons::draw_diamond(
                    &clip_painter,
                    r.center(),
                    6.5,
                    Color32::from_rgb(16, 17, 20),
                );
                badge_right = left - 2.0;
            }
        }
        if has_fx {
            draw_badge(
                &mut badge_right,
                "FX",
                17.0,
                theme::ACCENT_BLUE,
                Color32::WHITE,
            );
        }
    }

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

    // Keyframe diamonds along the bottom strip of the clip
    if !clip.keyframes.is_empty() {
        let cy = (clip_rect.bottom() - 6.0).max(clip_rect.top() + 14.0);
        let kf_fill = Color32::from_rgb(250, 204, 21);
        let kf_stroke = Stroke::new(0.8, Color32::from_rgb(120, 75, 10));
        for local_t in clip.keyframes.all_times() {
            let kx = state.time_to_x(clip.timeline_start + local_t, canvas_left);
            if kx >= vis_left && kx <= vis_right {
                let r = 3.5;
                let diamond = vec![
                    Pos2::new(kx, cy - r),
                    Pos2::new(kx + r, cy),
                    Pos2::new(kx, cy + r),
                    Pos2::new(kx - r, cy),
                ];
                clip_painter.add(egui::Shape::convex_polygon(diamond, kf_fill, kf_stroke));
            }
        }
    }

    // Audio clip on-clip overlays: fade ramps, volume rubber-band line, and fade handles
    if trk_kind == TrackKind::Audio && clip_rect.width() >= 36.0 {
        let (disp_fade_in, disp_fade_out, disp_gain_db) =
            effective_audio_overlay_values(clip, &state.active_drag);
        let (fade_in_px, fade_out_px, fi_pos, fo_pos) =
            audio_fade_handle_geometry(clip_rect, disp_fade_in, disp_fade_out, state.px_per_sec);
        let wave_top = (clip_rect.top() + 14.0).min(clip_rect.bottom() - 2.0);
        let wave_bot = (clip_rect.bottom() - 1.0).max(wave_top);

        // Shaded fade-in ramp triangle
        if fade_in_px > 0.5 {
            let x_end = (clip_rect.left() + fade_in_px).min(clip_rect.right());
            let tri = vec![
                Pos2::new(clip_rect.left(), wave_top),
                Pos2::new(x_end, wave_top),
                Pos2::new(clip_rect.left(), wave_bot),
            ];
            clip_painter.add(egui::Shape::convex_polygon(
                tri,
                Color32::from_rgba_unmultiplied(10, 14, 20, 125),
                Stroke::NONE,
            ));
            clip_painter.line_segment(
                [
                    Pos2::new(clip_rect.left(), wave_bot),
                    Pos2::new(x_end, wave_top),
                ],
                Stroke::new(1.5, Color32::from_rgb(125, 211, 252)),
            );
        }

        // Shaded fade-out ramp triangle
        if fade_out_px > 0.5 {
            let x_start = (clip_rect.right() - fade_out_px).max(clip_rect.left());
            let tri = vec![
                Pos2::new(x_start, wave_top),
                Pos2::new(clip_rect.right(), wave_top),
                Pos2::new(clip_rect.right(), wave_bot),
            ];
            clip_painter.add(egui::Shape::convex_polygon(
                tri,
                Color32::from_rgba_unmultiplied(10, 14, 20, 125),
                Stroke::NONE,
            ));
            clip_painter.line_segment(
                [
                    Pos2::new(x_start, wave_top),
                    Pos2::new(clip_rect.right(), wave_bot),
                ],
                Stroke::new(1.5, Color32::from_rgb(125, 211, 252)),
            );
        }

        // Volume rubber-band line across the waveform band
        let vol_y = audio_gain_db_to_y(disp_gain_db, clip_rect);
        let vol_dragging = matches!(
            &state.active_drag,
            Some(ActiveTimelineDrag::VolumeDrag { clip_id, .. }) if *clip_id == clip.id
        );
        let vol_hovered = !vol_dragging
            && !target.slot.locked
            && ctx.edit_tool == EditTool::Select
            && ctx.enabled
            && target.pointer_in_clip
            && target.ptr_pos.is_some_and(|p| {
                p.x >= clip_rect.left() + TRIM_HANDLE_PX
                    && p.x <= clip_rect.right() - TRIM_HANDLE_PX
                    && (p.y - vol_y).abs() <= 4.5
            });
        let vol_stroke = if vol_dragging {
            Stroke::new(2.0, Color32::from_rgb(250, 204, 21))
        } else if vol_hovered {
            Stroke::new(2.0, Color32::WHITE)
        } else {
            Stroke::new(1.2, Color32::from_rgba_unmultiplied(167, 243, 208, 220))
        };
        clip_painter.line_segment(
            [Pos2::new(vis_left, vol_y), Pos2::new(vis_right, vol_y)],
            vol_stroke,
        );

        // Fade In / Fade Out circular grab handles (unlocked tracks in Select tool only)
        if !target.slot.locked && ctx.edit_tool == EditTool::Select {
            let fi_dragging = matches!(
                &state.active_drag,
                Some(ActiveTimelineDrag::FadeIn { clip_id, .. }) if *clip_id == clip.id
            );
            let fo_dragging = matches!(
                &state.active_drag,
                Some(ActiveTimelineDrag::FadeOut { clip_id, .. }) if *clip_id == clip.id
            );
            let fi_hovered = !fi_dragging
                && ctx.enabled
                && target.pointer_in_clip
                && target.ptr_pos.is_some_and(|p| {
                    (p.x - fi_pos.x).abs() <= 6.5 && (p.y - fi_pos.y).abs() <= 6.5
                });
            let fo_hovered = !fo_dragging
                && ctx.enabled
                && target.pointer_in_clip
                && target.ptr_pos.is_some_and(|p| {
                    (p.x - fo_pos.x).abs() <= 6.5 && (p.y - fo_pos.y).abs() <= 6.5
                });

            let paint_fade_handle = |pos: Pos2, dragging: bool, hovered: bool, active: bool| {
                let (radius, fill_col, stroke_col) = if dragging {
                    (
                        5.0,
                        Color32::from_rgb(250, 204, 21),
                        Color32::from_rgb(16, 17, 20),
                    )
                } else if hovered || active {
                    (
                        4.5,
                        Color32::from_rgb(224, 242, 254),
                        Color32::from_rgb(56, 189, 248),
                    )
                } else {
                    (
                        3.0,
                        Color32::from_rgba_unmultiplied(224, 242, 254, 145),
                        Color32::from_rgba_unmultiplied(56, 189, 248, 175),
                    )
                };
                clip_painter.circle_filled(pos, radius, fill_col);
                clip_painter.circle_stroke(pos, radius, Stroke::new(1.1, stroke_col));
            };
            paint_fade_handle(fi_pos, fi_dragging, fi_hovered, disp_fade_in > Time::ZERO);
            paint_fade_handle(fo_pos, fo_dragging, fo_hovered, disp_fade_out > Time::ZERO);
        }
    }

    // Slip / Slide / Audio Fade / Volume live readout badge on dragged clip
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
    } else {
        // Visual cut preview for Ripple Left Trim so trimming the start of a clip is immediately visible
        if let Some(ActiveTimelineDrag::Trim {
            clip_id,
            edge: TrimEdge::Left,
            ripple: true,
            orig_start,
            preview_delta,
            ..
        }) = &state.active_drag
            && *clip_id == clip.id
            && preview_delta.0 > 0
        {
            let cut_x0 = state.time_to_x(*orig_start, canvas_left);
            let cut_x1 = state.time_to_x(*orig_start + *preview_delta, canvas_left);
            if cut_x1 > cut_x0 + 1.0 {
                let cut_rect = Rect::from_min_max(
                    Pos2::new(cut_x0, clip_rect.top()),
                    Pos2::new(cut_x1, clip_rect.bottom()),
                )
                .intersect(ctx.visible_canvas_rect);
                if cut_rect.is_positive() {
                    painter.rect_filled(
                        cut_rect,
                        CornerRadius::same(2),
                        Color32::from_rgba_unmultiplied(239, 68, 68, 70),
                    );
                }
                if cut_x1 >= canvas_left && cut_x1 <= canvas_right {
                    painter.line_segment(
                        [
                            Pos2::new(cut_x1, clip_rect.top()),
                            Pos2::new(cut_x1, clip_rect.bottom()),
                        ],
                        Stroke::new(2.0, Color32::from_rgb(250, 204, 21)),
                    );
                }
            }
        }

        let audio_pill = match &state.active_drag {
            Some(ActiveTimelineDrag::Trim {
                clip_id,
                edge,
                ripple,
                preview_delta,
                ..
            }) if *clip_id == clip.id && *preview_delta != Time::ZERO => {
                let prefix = match (*ripple, *edge) {
                    (true, TrimEdge::Left) => "Ripple In",
                    (true, TrimEdge::Right) => "Ripple Out",
                    (false, TrimEdge::Left) => "Trim In",
                    (false, TrimEdge::Right) => "Trim Out",
                };
                Some(format!("{prefix} {:+.2}s", preview_delta.as_secs_f64()))
            }
            Some(ActiveTimelineDrag::FadeIn {
                clip_id,
                preview_fade,
                ..
            }) if *clip_id == clip.id => {
                Some(format!("Fade In {:.2}s", preview_fade.as_secs_f64()))
            }
            Some(ActiveTimelineDrag::FadeOut {
                clip_id,
                preview_fade,
                ..
            }) if *clip_id == clip.id => {
                Some(format!("Fade Out {:.2}s", preview_fade.as_secs_f64()))
            }
            Some(ActiveTimelineDrag::VolumeDrag {
                clip_id,
                preview_gain_db,
                ..
            }) if *clip_id == clip.id => Some(format!("{:+.1} dB", preview_gain_db)),
            _ => None,
        };
        if let Some(readout) = audio_pill {
            let pill_w = (readout.len() as f32 * 6.4 + 12.0).max(52.0);
            let min_x = canvas_left + pill_w * 0.5 + 2.0;
            let max_x = (canvas_right - pill_w * 0.5 - 2.0).max(min_x);
            let pill_center = Pos2::new(
                clip_rect.center().x.clamp(min_x, max_x),
                clip_rect.top() + 14.0 + (clip_rect.height() - 14.0) * 0.5,
            );
            let pill_rect = Rect::from_center_size(pill_center, Vec2::new(pill_w, 16.0));
            painter.rect_filled(
                pill_rect,
                CornerRadius::same(3),
                Color32::from_rgba_unmultiplied(12, 16, 22, 230),
            );
            painter.rect_stroke(
                pill_rect,
                CornerRadius::same(3),
                Stroke::new(1.0, Color32::from_rgb(56, 189, 248)),
                egui::StrokeKind::Inside,
            );
            painter.text(
                pill_rect.center(),
                egui::Align2::CENTER_CENTER,
                readout,
                FontId::monospace(10.0),
                Color32::from_rgb(250, 204, 21),
            );
        }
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

struct ClipRenderTarget<'a> {
    trk: &'a Track,
    clip_idx: usize,
    slot: &'a TrackSlot,
    rect: Rect,
    visible: Rect,
    ptr_pos: Option<Pos2>,
    pointer_in_clip: bool,
}

fn interact_clip(
    ui: &mut egui::Ui,
    target: &ClipRenderTarget<'_>,
    track_slots: &[TrackSlot],
    ctx: &TimelineCtx<'_>,
    state: &mut TimelineViewState,
    actions: &mut Vec<AppAction>,
) -> bool {
    let trk = target.trk;
    let clip_idx = target.clip_idx;
    let slot = target.slot;
    let clip_rect = target.rect;
    let clip = &trk.clips[clip_idx];
    let is_dragged_clip = state.dragged_clip_id() == Some(clip.id);
    let mut interacted = false;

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

    let left_edge_vis = left_edge_r.intersect(ctx.visible_canvas_rect);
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
            interacted = true;
        }
        if (l_resp.hovered() || l_resp.dragged_by(PointerButton::Primary))
            && state.pan_drag.is_none()
            && state.hscroll_drag.is_none()
        {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
        }
        if ctx.edit_tool == EditTool::Rolling
            && let Some(junction) = left_touching
        {
            handle_rolling_drag(ui, &l_resp, slot.id, junction, ctx, state, actions);
        } else {
            handle_trim_drag(ui, &l_resp, clip, TrimEdge::Left, ctx, state, actions);
        }
    }

    let right_edge_vis = right_edge_r.intersect(ctx.visible_canvas_rect);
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
            interacted = true;
        }
        if (r_resp.hovered() || r_resp.dragged_by(PointerButton::Primary))
            && state.pan_drag.is_none()
            && state.hscroll_drag.is_none()
        {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
        }
        if ctx.edit_tool == EditTool::Rolling
            && let Some(junction) = right_touching
        {
            handle_rolling_drag(ui, &r_resp, slot.id, junction, ctx, state, actions);
        } else {
            handle_trim_drag(ui, &r_resp, clip, TrimEdge::Right, ctx, state, actions);
        }
    }

    let body_r = Rect::from_min_max(
        Pos2::new(left_edge_r.right(), clip_rect.top()),
        Pos2::new(
            right_edge_r.left().max(left_edge_r.right()),
            clip_rect.bottom(),
        ),
    );
    let body_vis = body_r.intersect(ctx.visible_canvas_rect);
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
            interacted = true;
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

        show_clip_context_menu(&b_resp, clip, slot.id, trk.kind, ctx, actions);

        let info = DragClipInfo {
            clip,
            slot,
            x0: clip_rect.left(),
        };
        handle_clip_body_drag(ui, &b_resp, &info, track_slots, ctx, state, actions);
    }

    // Audio clip on-clip controls registered AFTER clip_body so they win hit-testing when grabbed
    let is_audio_overlay_drag = matches!(
        &state.active_drag,
        Some(
            ActiveTimelineDrag::FadeIn { clip_id, .. }
                | ActiveTimelineDrag::FadeOut { clip_id, .. }
                | ActiveTimelineDrag::VolumeDrag { clip_id, .. }
        ) if *clip_id == clip.id
    );
    if trk.kind == TrackKind::Audio
        && !slot.locked
        && (ctx.edit_tool == EditTool::Select || is_audio_overlay_drag)
        && (clip_rect.width() >= 36.0 || is_audio_overlay_drag)
    {
        let (disp_fade_in, disp_fade_out, disp_gain_db) =
            effective_audio_overlay_values(clip, &state.active_drag);
        let (_, _, fi_pos, fo_pos) =
            audio_fade_handle_geometry(clip_rect, disp_fade_in, disp_fade_out, state.px_per_sec);
        let vol_y = audio_gain_db_to_y(disp_gain_db, clip_rect);

        // 1. Volume rubber-band line (8 px tall, inset from trim handles)
        let vol_left = (body_r.left() + 2.0).min(body_r.right());
        let vol_right = (body_r.right() - 2.0).max(vol_left);
        let vol_r = Rect::from_min_max(
            Pos2::new(vol_left, vol_y - 4.0),
            Pos2::new(vol_right, vol_y + 4.0),
        );
        let vol_vis = vol_r.intersect(ctx.visible_canvas_rect);
        let is_vol_drag = matches!(
            &state.active_drag,
            Some(ActiveTimelineDrag::VolumeDrag { clip_id, .. }) if *clip_id == clip.id
        );
        if vol_vis.is_positive() || is_vol_drag {
            let v_resp = ui.interact(
                if vol_vis.is_positive() {
                    vol_vis
                } else {
                    Rect::NOTHING
                },
                ui.make_persistent_id(("clip_vol", clip.id)),
                Sense::click_and_drag(),
            );
            if v_resp.hovered() || v_resp.dragged() || v_resp.clicked() || v_resp.double_clicked() {
                interacted = true;
            }
            if (v_resp.hovered() || v_resp.dragged_by(PointerButton::Primary))
                && state.pan_drag.is_none()
                && state.hscroll_drag.is_none()
            {
                ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical);
            }
            handle_audio_volume_drag(ui, &v_resp, clip, vol_y, state, actions);
        }

        // 2. Fade In handle (12x12 px, top-most)
        let fi_r = Rect::from_center_size(fi_pos, Vec2::splat(12.0));
        let fi_vis = fi_r.intersect(ctx.visible_canvas_rect);
        let is_fi_drag = matches!(
            &state.active_drag,
            Some(ActiveTimelineDrag::FadeIn { clip_id, .. }) if *clip_id == clip.id
        );
        if fi_vis.is_positive() || is_fi_drag {
            let fi_resp = ui.interact(
                if fi_vis.is_positive() {
                    fi_vis
                } else {
                    Rect::NOTHING
                },
                ui.make_persistent_id(("clip_fade_in", clip.id)),
                Sense::click_and_drag(),
            );
            if fi_resp.hovered()
                || fi_resp.dragged()
                || fi_resp.clicked()
                || fi_resp.double_clicked()
            {
                interacted = true;
            }
            if (fi_resp.hovered() || fi_resp.dragged_by(PointerButton::Primary))
                && state.pan_drag.is_none()
                && state.hscroll_drag.is_none()
            {
                ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
            }
            handle_audio_fade_drag(ui, &fi_resp, slot.id, clip, clip_rect, true, state, actions);
        }

        // 3. Fade Out handle (12x12 px, top-most)
        let fo_r = Rect::from_center_size(fo_pos, Vec2::splat(12.0));
        let fo_vis = fo_r.intersect(ctx.visible_canvas_rect);
        let is_fo_drag = matches!(
            &state.active_drag,
            Some(ActiveTimelineDrag::FadeOut { clip_id, .. }) if *clip_id == clip.id
        );
        if fo_vis.is_positive() || is_fo_drag {
            let fo_resp = ui.interact(
                if fo_vis.is_positive() {
                    fo_vis
                } else {
                    Rect::NOTHING
                },
                ui.make_persistent_id(("clip_fade_out", clip.id)),
                Sense::click_and_drag(),
            );
            if fo_resp.hovered()
                || fo_resp.dragged()
                || fo_resp.clicked()
                || fo_resp.double_clicked()
            {
                interacted = true;
            }
            if (fo_resp.hovered() || fo_resp.dragged_by(PointerButton::Primary))
                && state.pan_drag.is_none()
                && state.hscroll_drag.is_none()
            {
                ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
            }
            handle_audio_fade_drag(
                ui, &fo_resp, slot.id, clip, clip_rect, false, state, actions,
            );
        }
    }

    interacted
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint_and_interact_tracks(
    ui: &mut egui::Ui,
    pinned_painter: &egui::Painter,
    pinned_canvas_rect: Rect,
    painter: &egui::Painter,
    track_slots: &[TrackSlot],
    titles_lane: Option<Rect>,
    captions_lane: Option<Rect>,
    ctx: &TimelineCtx<'_>,
    state: &mut TimelineViewState,
    actions: &mut Vec<AppAction>,
) -> (Vec<(ClipId, Rect)>, bool) {
    let vis_t0 = Time::from_secs_f64(state.scroll_secs as f64);
    let vis_t1 = Time::from_secs_f64(state.x_to_secs(ctx.canvas_right, ctx.canvas_left));
    let ptr_pos = ui
        .ctx()
        .pointer_interact_pos()
        .or_else(|| ui.ctx().pointer_hover_pos());
    let mut rendered_clip_rects: Vec<(ClipId, Rect)> = Vec::new();
    let mut any_clip_interacted = false;

    // Paint pinned Titles strip if present
    if let Some(lane_rect) = titles_lane {
        let lane_vis = lane_rect.intersect(pinned_canvas_rect);
        if lane_vis.is_positive() {
            pinned_painter.rect_filled(lane_vis, 3.0, Color32::from_rgb(28, 24, 36));
        }
        for title in &ctx.project.timeline.titles {
            let x0 = state.time_to_x(title.start, ctx.canvas_left);
            let x1 = state.time_to_x(title.end(), ctx.canvas_left);
            let pill = Rect::from_min_max(
                Pos2::new(x0, lane_rect.top() + 2.0),
                Pos2::new(x1.max(x0 + 18.0), lane_rect.bottom() - 2.0),
            );
            let vis = pill.intersect(pinned_canvas_rect);
            if !vis.is_positive() {
                continue;
            }
            let selected = ctx.selected_title == Some(title.id);
            let fill = if selected {
                Color32::from_rgb(190, 24, 93)
            } else {
                Color32::from_rgb(112, 26, 75)
            };
            pinned_painter.rect_filled(pill, CornerRadius::same(3), fill);
            pinned_painter.rect_stroke(
                pill,
                CornerRadius::same(3),
                Stroke::new(
                    if selected { 1.8 } else { 1.0 },
                    if selected {
                        Color32::from_rgb(251, 207, 232)
                    } else {
                        Color32::from_rgb(244, 114, 182)
                    },
                ),
                egui::StrokeKind::Inside,
            );
            let first_line = title
                .text
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("Title");
            let clip_painter = pinned_painter.with_clip_rect(vis);
            clip_painter.text(
                Pos2::new(pill.left().max(vis.left()) + 5.0, pill.center().y),
                egui::Align2::LEFT_CENTER,
                format!("T  {first_line}"),
                FontId::proportional(10.5),
                Color32::from_rgb(253, 242, 248),
            );
            if ctx.enabled {
                let resp = ui.interact(
                    vis,
                    ui.make_persistent_id(("title_pill", title.id)),
                    Sense::click(),
                );
                if resp.clicked_by(PointerButton::Primary) {
                    any_clip_interacted = true;
                    actions.push(AppAction::SelectTitle(Some(title.id)));
                }
                if resp.hovered() {
                    any_clip_interacted = true;
                }
                let title_id = title.id;
                let lang = ctx.lang;
                resp.context_menu(|ui| {
                    if ui
                        .button(lang.t("Edit in Inspector", "Редактировать в инспекторе"))
                        .clicked()
                    {
                        actions.push(AppAction::SelectTitle(Some(title_id)));
                        ui.close();
                    }
                    if ui.button(lang.t("Remove Title", "Удалить титр")).clicked() {
                        actions.push(AppAction::RemoveTitle(title_id));
                        ui.close();
                    }
                });
            }
        }
    }

    // Paint pinned interactive Captions strip if present (amber pills)
    if let Some(lane_rect) = captions_lane {
        let cap_hidden = ctx.project.timeline.captions_hidden;
        let cap_locked = ctx.project.timeline.captions_locked;
        let lane_vis = lane_rect.intersect(pinned_canvas_rect);
        if lane_vis.is_positive() {
            let lane_bg = if cap_locked {
                Color32::from_rgb(26, 24, 22)
            } else if cap_hidden {
                Color32::from_rgb(22, 20, 18)
            } else {
                Color32::from_rgb(32, 28, 20)
            };
            pinned_painter.rect_filled(lane_vis, 3.0, lane_bg);
        }

        let dragged_caption_id = state.dragged_caption_id();
        for cue in &ctx.project.timeline.captions {
            if cue.start.0 < 0 || cue.end <= cue.start {
                continue;
            }
            let (disp_start, disp_end) = match &state.active_drag {
                Some(ActiveTimelineDrag::CaptionMove {
                    caption_id,
                    preview_start,
                    preview_end,
                    ..
                })
                | Some(ActiveTimelineDrag::CaptionTrim {
                    caption_id,
                    preview_start,
                    preview_end,
                    ..
                }) if *caption_id == cue.id => (*preview_start, *preview_end),
                _ => (cue.start, cue.end),
            };

            let x0 = state.time_to_x(disp_start, ctx.canvas_left);
            let x1 = state.time_to_x(disp_end, ctx.canvas_left);
            let pill = Rect::from_min_max(
                Pos2::new(x0, lane_rect.top() + 2.0),
                Pos2::new(x1.max(x0 + 14.0), lane_rect.bottom() - 2.0),
            );
            let vis = pill.intersect(pinned_canvas_rect);
            let is_dragged_cue = dragged_caption_id == Some(cue.id);
            if !vis.is_positive() && !is_dragged_cue {
                continue;
            }

            let selected = ctx.selected_caption == Some(cue.id);
            let fill = if cap_hidden {
                if selected {
                    Color32::from_rgb(92, 68, 30)
                } else {
                    Color32::from_rgb(56, 44, 24)
                }
            } else if selected {
                Color32::from_rgb(180, 118, 24)
            } else {
                Color32::from_rgb(122, 80, 18)
            };
            let stroke = if selected {
                Stroke::new(1.8, Color32::from_rgb(254, 240, 138))
            } else if cap_hidden {
                Stroke::new(1.0, Color32::from_rgb(120, 96, 52))
            } else {
                Stroke::new(1.0, theme::ACCENT_AMBER)
            };
            pinned_painter.rect_filled(pill, CornerRadius::same(3), fill);
            pinned_painter.rect_stroke(
                pill,
                CornerRadius::same(3),
                stroke,
                egui::StrokeKind::Inside,
            );

            if vis.is_positive() {
                let first_line = cue
                    .text
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("CC");
                let text_col = if cap_hidden {
                    theme::TEXT_MUTED
                } else {
                    theme::TEXT_PRIMARY
                };
                let clip_painter = pinned_painter.with_clip_rect(vis);
                clip_painter.text(
                    Pos2::new(pill.left().max(vis.left()) + 5.0, pill.center().y),
                    egui::Align2::LEFT_CENTER,
                    first_line,
                    FontId::proportional(10.0),
                    text_col,
                );
            }

            if ctx.enabled {
                let edge_w = (TRIM_HANDLE_PX - 2.0).min(pill.width() * 0.25);
                let left_edge_r = Rect::from_min_max(
                    pill.min,
                    Pos2::new((pill.left() + edge_w).min(pill.center().x), pill.bottom()),
                );
                let right_edge_r = Rect::from_min_max(
                    Pos2::new((pill.right() - edge_w).max(pill.center().x), pill.top()),
                    pill.max,
                );
                let body_r = Rect::from_min_max(
                    Pos2::new(left_edge_r.right(), pill.top()),
                    Pos2::new(right_edge_r.left().max(left_edge_r.right()), pill.bottom()),
                );

                if !cap_locked && (pill.width() >= 20.0 || is_dragged_cue) {
                    let l_vis = left_edge_r.intersect(pinned_canvas_rect);
                    if l_vis.is_positive() || is_dragged_cue {
                        let l_resp = ui.interact(
                            if l_vis.is_positive() {
                                l_vis
                            } else {
                                Rect::NOTHING
                            },
                            ui.make_persistent_id(("cap_trim_l", cue.id)),
                            Sense::drag(),
                        );
                        if l_resp.hovered() || l_resp.dragged() {
                            any_clip_interacted = true;
                        }
                        if (l_resp.hovered() || l_resp.dragged_by(PointerButton::Primary))
                            && state.pan_drag.is_none()
                            && state.hscroll_drag.is_none()
                        {
                            ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                        }
                        handle_caption_trim_drag(
                            ui,
                            &l_resp,
                            cue,
                            TrimEdge::Left,
                            ctx,
                            state,
                            actions,
                        );
                    }

                    let r_vis = right_edge_r.intersect(pinned_canvas_rect);
                    if r_vis.is_positive() || is_dragged_cue {
                        let r_resp = ui.interact(
                            if r_vis.is_positive() {
                                r_vis
                            } else {
                                Rect::NOTHING
                            },
                            ui.make_persistent_id(("cap_trim_r", cue.id)),
                            Sense::drag(),
                        );
                        if r_resp.hovered() || r_resp.dragged() {
                            any_clip_interacted = true;
                        }
                        if (r_resp.hovered() || r_resp.dragged_by(PointerButton::Primary))
                            && state.pan_drag.is_none()
                            && state.hscroll_drag.is_none()
                        {
                            ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                        }
                        handle_caption_trim_drag(
                            ui,
                            &r_resp,
                            cue,
                            TrimEdge::Right,
                            ctx,
                            state,
                            actions,
                        );
                    }
                }

                let body_vis = if cap_locked || pill.width() < 20.0 {
                    vis
                } else {
                    body_r.intersect(pinned_canvas_rect)
                };
                if body_vis.is_positive() || is_dragged_cue {
                    let resp = ui.interact(
                        if body_vis.is_positive() {
                            body_vis
                        } else {
                            Rect::NOTHING
                        },
                        ui.make_persistent_id(("caption_pill", cue.id)),
                        Sense::click_and_drag(),
                    );
                    if resp.hovered() || resp.clicked() || resp.dragged() {
                        any_clip_interacted = true;
                    }
                    if resp.hovered() && !is_dragged_cue {
                        let tip = format!(
                            "{} -> {}\n{}",
                            cue.start.format_timecode(ctx.project.settings.fps),
                            cue.end.format_timecode(ctx.project.settings.fps),
                            cue.text
                        );
                        resp.clone().on_hover_text(tip);
                    }
                    if resp.double_clicked() {
                        actions.push(AppAction::FocusCaptionEditor(cue.id));
                    } else if resp.clicked_by(PointerButton::Primary) {
                        actions.push(AppAction::SelectCaption(Some(cue.id)));
                    }
                    if !cap_locked {
                        handle_caption_body_drag(ui, &resp, cue, pill.left(), ctx, state, actions);
                    }
                    let cue_id = cue.id;
                    let cue_start = cue.start;
                    let cue_end = cue.end;
                    let cue_text = cue.text.clone();
                    let lang = ctx.lang;
                    resp.context_menu(|ui| {
                        if ui
                            .button(lang.t("Edit in Subtitles Panel", "Редактировать текст"))
                            .clicked()
                        {
                            actions.push(AppAction::FocusCaptionEditor(cue_id));
                            ui.close();
                        }
                        if !cap_locked {
                            if ui
                                .button(lang.t("Duplicate Caption", "Дублировать субтитр"))
                                .clicked()
                            {
                                let dur = (cue_end - cue_start).max(Time::from_millis(500));
                                let mut later: Vec<(Time, Time)> = ctx
                                    .project
                                    .timeline
                                    .captions
                                    .iter()
                                    .filter(|c| c.id != cue_id && c.end > cue_end)
                                    .map(|c| (c.start, c.end))
                                    .collect();
                                later.sort_by_key(|(s, _)| *s);
                                let mut dup_start = cue_end;
                                for (s, e) in later {
                                    if dup_start.saturating_add(dur) <= s {
                                        break;
                                    }
                                    if e > dup_start {
                                        dup_start = e;
                                    }
                                }
                                let dup = CaptionCue::new(
                                    dup_start,
                                    dup_start.saturating_add(dur),
                                    cue_text.clone(),
                                );
                                let dup_id = dup.id;
                                actions.push(AppAction::ExecuteCommand(Box::new(AddCaption::new(
                                    dup,
                                ))));
                                actions.push(AppAction::SelectCaption(Some(dup_id)));
                                ui.close();
                            }
                            ui.separator();
                            if ui
                                .button(lang.t("Delete Caption", "Удалить субтитр"))
                                .clicked()
                            {
                                actions.push(AppAction::ExecuteCommand(Box::new(
                                    RemoveCaption::new(cue_id),
                                )));
                                if ctx.selected_caption == Some(cue_id) {
                                    actions.push(AppAction::SelectCaption(None));
                                }
                                ui.close();
                            }
                        }
                    });
                }
            }
        }
    }

    for slot in track_slots {
        let is_drag_target = matches!(
            &state.active_drag,
            Some(ActiveTimelineDrag::Move {
                preview_track,
                orig_track,
                ..
            }) if *preview_track == slot.id || *orig_track == slot.id
        ) || matches!(
            &state.active_drag,
            Some(ActiveTimelineDrag::Rolling { track_id, .. }) if *track_id == slot.id
        );
        if !is_drag_target
            && (slot.rect.bottom() < ctx.visible_canvas_rect.top()
                || slot.rect.top() > ctx.visible_canvas_rect.bottom())
        {
            continue;
        }
        let lane_bg = if slot.locked {
            Color32::from_rgb(24, 24, 28)
        } else if slot.muted {
            Color32::from_rgb(20, 22, 26)
        } else {
            Color32::from_rgb(26, 29, 36)
        };
        painter.rect_filled(slot.rect, 3.0, lane_bg);
        let _ = (&slot.name, slot.solo);

        let Some(trk) = ctx.project.timeline.find_track(slot.id) else {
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

            let x0 = state.time_to_x(disp_start, ctx.canvas_left);
            let x1 = state.time_to_x(disp_start + disp_dur, ctx.canvas_left);
            let clip_rect = Rect::from_min_max(
                Pos2::new(x0, target_rect.top() + 3.0),
                Pos2::new(x1.max(x0 + 6.0), target_rect.bottom() - 3.0),
            );
            if !trk.locked {
                rendered_clip_rects.push((clip.id, clip_rect));
            }

            let is_dragged_clip = dragged_clip_id == Some(clip.id);
            let clip_visible = clip_rect.intersect(ctx.visible_canvas_rect);
            if !clip_visible.is_positive() && !is_dragged_clip {
                continue;
            }

            let target = ClipRenderTarget {
                trk,
                clip_idx,
                slot,
                rect: clip_rect,
                visible: clip_visible,
                ptr_pos,
                pointer_in_clip: clip_visible.is_positive()
                    && ui.rect_contains_pointer(clip_visible),
            };
            paint_clip_visuals(painter, &target, ctx, state);

            if ctx.enabled && clip_rect.width() >= 6.0 && !trk.locked {
                any_clip_interacted |= interact_clip(ui, &target, track_slots, ctx, state, actions);
            }
        }

        // Paint transition overlays on this track (culled & clamped to visible canvas)
        for tr in &trk.transitions {
            if let Some(left) = trk.find_clip(tr.left) {
                let (t0, t1) = tr.span_at_junction(left.timeline_end());
                let x0 = state.time_to_x(t0, ctx.canvas_left);
                let x1 = state.time_to_x(t1, ctx.canvas_left);
                let tr_rect = Rect::from_min_max(
                    Pos2::new(x0, slot.rect.top() + 6.0),
                    Pos2::new(x1.max(x0 + 12.0), slot.rect.bottom() - 6.0),
                );
                let tr_vis = tr_rect.intersect(ctx.visible_canvas_rect);
                if !tr_vis.is_positive() {
                    continue;
                }
                let sel = ctx.selected_transition == Some((slot.id, tr.id));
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
                if ctx.enabled {
                    let mut tr_resp = ui.interact(
                        tr_vis,
                        ui.make_persistent_id(("tr_sel", tr.id)),
                        Sense::click(),
                    );
                    if tr_resp.hovered() {
                        tr_resp = tr_resp.on_hover_text(format!(
                            "{} ({:.2}s)",
                            tr.kind.name(),
                            tr.duration.as_secs_f64()
                        ));
                    }
                    if tr_resp.clicked_by(PointerButton::Primary) {
                        any_clip_interacted = true;
                        actions.push(AppAction::SelectTransition(Some((slot.id, tr.id))));
                    }
                    show_transition_context_menu(&tr_resp, slot.id, tr, ctx.lang, actions);
                }
            }
        }
    }

    (rendered_clip_rects, any_clip_interacted)
}

pub(super) fn paint_canvas_overlays(
    painter: &egui::Painter,
    ctx: &TimelineCtx<'_>,
    active_snap_secs: Option<f64>,
    tracks_clip_rect: Rect,
    state: &TimelineViewState,
) {
    let project = ctx.project;
    let playhead = ctx.playhead;
    let canvas_left = ctx.canvas_left;
    let canvas_right = ctx.canvas_right;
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
            Stroke::new(1.8, theme::ACCENT_VERMILION),
        );
    }
}

pub(super) fn show_horizontal_scrollbar(
    ui: &mut egui::Ui,
    ctx: &TimelineCtx<'_>,
    tracks_clip_rect: Rect,
    state: &mut TimelineViewState,
) {
    let full_rect = ctx.full_rect;
    let canvas_left = ctx.canvas_left;
    let canvas_right = ctx.canvas_right;
    let canvas_w = ctx.canvas_w;
    let enabled = ctx.enabled;
    let project = ctx.project;
    let track_bottom = full_rect.bottom() - STATUS_BAR_H - 2.0;
    let track_top = (track_bottom - HSCROLL_H).max(tracks_clip_rect.bottom() + 2.0);
    let track_rect = Rect::from_min_max(
        Pos2::new(canvas_left, track_top),
        Pos2::new(canvas_right, track_bottom),
    );
    if track_rect.width() < 12.0 || track_rect.height() < 6.0 {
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
    sb_painter.rect_filled(track_rect, CornerRadius::same(2), theme::BG_CANVAS);
    sb_painter.rect_stroke(
        track_rect,
        CornerRadius::same(2),
        Stroke::new(1.0, theme::BORDER_HAIRLINE),
        egui::StrokeKind::Inside,
    );
    let thumb_col = if state.hscroll_drag.is_some() {
        theme::ACCENT_VIDEO
    } else if thumb_hovered {
        theme::TEXT_MUTED
    } else {
        Color32::from_rgb(64, 68, 78)
    };
    sb_painter.rect_filled(thumb_rect, CornerRadius::same(2), thumb_col);
}

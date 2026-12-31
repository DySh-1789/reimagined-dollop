use super::AppAction;
use crate::i18n::Language;
use crate::icons;
use crate::theme;
use egui::{
    Align2, Color32, CornerRadius, CursorIcon, FontId, PointerButton, Pos2, Rect, Sense, Stroke,
    Vec2,
};
use kadr_core::captions::{
    CaptionAppearance, CaptionCue, CaptionStyle, caption_active_word_index, caption_pop_scale,
};
use kadr_core::{
    ActiveVideoSource, Clip, ClipId, ClipPropsSnapshot, Project, SetClipProps, Time, TitleAlign,
    TitleAnimation, TitleId, TitleOverlay, TitlePreset, Transform,
};
use kadr_playback::{PlaybackEngine, PlaybackState};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum PreviewQuality {
    #[default]
    Full,
    Half,
    Quarter,
}

impl PreviewQuality {
    pub const fn scale(self) -> f32 {
        match self {
            Self::Full => 1.0,
            Self::Half => 0.5,
            Self::Quarter => 0.25,
        }
    }

    pub const fn decode_scale_div(self) -> u32 {
        match self {
            Self::Full => 1,
            Self::Half => 2,
            Self::Quarter => 4,
        }
    }

    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Half => "half",
            Self::Quarter => "quarter",
        }
    }

    pub fn from_key(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "full" => Some(Self::Full),
            "half" | "1/2" => Some(Self::Half),
            "quarter" | "1/4" => Some(Self::Quarter),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
enum GizmoDrag {
    Move {
        clip_id: ClipId,
        start_ptr: Pos2,
        orig_x: f32,
        orig_y: f32,
        merge_key: u64,
        snap_x: Option<f32>,
        snap_y: Option<f32>,
    },
    Scale {
        clip_id: ClipId,
        center: Pos2,
        start_dist: f32,
        start_dx: f32,
        start_dy: f32,
        orig_sx: f32,
        orig_sy: f32,
        merge_key: u64,
    },
    Rotate {
        clip_id: ClipId,
        center: Pos2,
        start_angle: f32,
        orig_rot_deg: f32,
        merge_key: u64,
    },
}

#[derive(Default, Debug)]
pub struct PreviewGizmoState {
    drag: Option<GizmoDrag>,
    next_merge_key: u64,
    dragging_title: Option<(TitleId, f32, f32, Pos2)>,
    editing_title_id: Option<TitleId>,
    editing_title_buf: String,
    editing_title_needs_focus: bool,
    selected_title_hint: Option<TitleId>,
    tc_editing: bool,
    tc_buf: String,
    tc_needs_focus: bool,
}

impl PreviewGizmoState {
    pub fn clear(&mut self) {
        self.drag = None;
        self.dragging_title = None;
        self.editing_title_id = None;
        self.editing_title_buf.clear();
        self.editing_title_needs_focus = false;
        self.selected_title_hint = None;
        self.tc_editing = false;
        self.tc_buf.clear();
        self.tc_needs_focus = false;
    }

    fn alloc_merge_key(&mut self) -> u64 {
        self.next_merge_key = self.next_merge_key.wrapping_add(1);
        0xA5A5_0000_0000_0000 ^ self.next_merge_key
    }
}

/// Computes an aspect-preserving preview render target size bounded by the physical
/// preview pane size, project sequence resolution, and user `quality_scale` (`1.0`, `0.5`, `0.25`),
/// quantized so resizing panes does not thrash GPU target allocations.
pub fn compute_preview_target_dims(
    seq_w: u32,
    seq_h: u32,
    phys_w: u32,
    phys_h: u32,
    quality_scale: f32,
) -> (u32, u32) {
    let sw = seq_w.max(2);
    let sh = seq_h.max(2);
    let req_w = phys_w.clamp(64, sw);
    let req_h = phys_h.clamp(64, sh);
    let fit_scale = (req_w as f32 / sw as f32)
        .min(req_h as f32 / sh as f32)
        .min(1.0);
    let (base_w, base_h) = if fit_scale >= 0.92 {
        (sw, sh)
    } else {
        let raw_w = ((sw as f32 * fit_scale).ceil() as u32).max(64);
        let q_w = raw_w.div_ceil(64).saturating_mul(64).min(sw);
        let q_h = (((q_w as f64) * (sh as f64) / (sw as f64)).round() as u32).clamp(64, sh);
        ((q_w & !1).max(2), (q_h & !1).max(2))
    };

    let q_scale = quality_scale.clamp(0.25, 1.0);
    if q_scale >= 0.99 {
        return (base_w, base_h);
    }
    let min_w = 64.min(sw);
    let scaled_w = ((base_w as f32 * q_scale).round() as u32)
        .div_ceil(16)
        .saturating_mul(16)
        .clamp(min_w, sw);
    let scaled_h =
        (((scaled_w as f64) * (sh as f64) / (sw as f64)).round() as u32).clamp(36.min(sh), sh);
    ((scaled_w & !1).max(2), (scaled_h & !1).max(2))
}

/// Computes the 4 screen-space corners `[TL, TR, BR, BL]` and center of a transformed clip
/// inside `video_rect`, matching `composite.wgsl` exactly.
pub fn compute_clip_screen_quad(
    video_rect: Rect,
    canvas_w: f32,
    canvas_h: f32,
    src_w: f32,
    src_h: f32,
    base_rotation_deg: i32,
    transform: Transform,
) -> ([Pos2; 4], Pos2) {
    let cw = canvas_w.max(1.0);
    let ch = canvas_h.max(1.0);
    let sw = src_w.max(1.0);
    let sh = src_h.max(1.0);

    let base_rad = (base_rotation_deg as f32).to_radians();
    let cos_b = base_rad.cos();
    let sin_b = base_rad.sin();
    let base_w = sw * cos_b.abs() + sh * sin_b.abs();
    let base_h = sw * sin_b.abs() + sh * cos_b.abs();
    let fit = (cw / base_w.max(1.0)).min(ch / base_h.max(1.0));

    let half_w = 0.5 * base_w * fit * transform.scale_x;
    let half_h = 0.5 * base_h * fit * transform.scale_y;
    let rot_rad = transform.rotation_deg.to_radians();
    let cos_u = rot_rad.cos();
    let sin_u = rot_rad.sin();

    // Order in wgpu Y-up space: TL(-, +), TR(+, +), BR(+, -), BL(-, -)
    let local = [
        (-half_w, half_h),
        (half_w, half_h),
        (half_w, -half_h),
        (-half_w, -half_h),
    ];

    let ndc_to_screen = |nx: f32, ny: f32| -> Pos2 {
        Pos2::new(
            video_rect.center().x + nx * (video_rect.width() * 0.5),
            video_rect.center().y - ny * (video_rect.height() * 0.5),
        )
    };

    let mut corners = [Pos2::ZERO; 4];
    for (i, (lx, ly)) in local.into_iter().enumerate() {
        let rx = lx * cos_u - ly * sin_u;
        let ry = lx * sin_u + ly * cos_u;
        let nx = rx / (cw * 0.5) + transform.x;
        let ny = ry / (ch * 0.5) + transform.y;
        corners[i] = ndc_to_screen(nx, ny);
    }
    let center = ndc_to_screen(transform.x, transform.y);
    (corners, center)
}

fn point_in_convex_quad(p: Pos2, q: &[Pos2; 4]) -> bool {
    let mut sign = 0.0_f32;
    for i in 0..4 {
        let a = q[i];
        let b = q[(i + 1) % 4];
        let cross = (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
        if cross.abs() > 1e-3 {
            if sign == 0.0 {
                sign = cross.signum();
            } else if cross.signum() != sign {
                return false;
            }
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut egui::Ui,
    project: &Project,
    playback: &mut PlaybackEngine,
    preview_tex_id: egui::TextureId,
    quality: &mut PreviewQuality,
    preview_zoom: &mut Option<f32>,
    preview_muted: &mut bool,
    selected_clip: Option<ClipId>,
    show_gizmos: &mut bool,
    show_safe_margins: &mut bool,
    show_rule_of_thirds: &mut bool,
    scopes_open: bool,
    gizmo_state: &mut PreviewGizmoState,
    active_caption: Option<&CaptionCue>,
    lang: Language,
    actions: &mut Vec<AppAction>,
) -> (u32, u32) {
    let fps = project.settings.fps;
    let total_dur = project.timeline.duration();
    let seq_w = project.settings.width.max(1) as f32;
    let seq_h = project.settings.height.max(1) as f32;

    let avail = ui.available_size();
    let two_row_transport = avail.x < 640.0;
    let controls_h = if two_row_transport { 68.0 } else { 38.0 };
    let video_avail = Vec2::new(avail.x.max(64.0), (avail.y - controls_h - 6.0).max(64.0));

    let ppp = ui.ctx().pixels_per_point().max(1.0);
    // Letterboxed Fit or explicit zoom (50% / 100%)
    let aspect = seq_w / seq_h;
    let mut fit_size = Vec2::new(video_avail.x, video_avail.x / aspect);
    if fit_size.y > video_avail.y {
        fit_size = Vec2::new(video_avail.y * aspect, video_avail.y);
    }
    let draw_size = if let Some(z) = *preview_zoom {
        Vec2::new((seq_w * z / ppp).max(32.0), (seq_h * z / ppp).max(32.0))
    } else {
        fit_size
    };

    let target_dims = compute_preview_target_dims(
        project.settings.width,
        project.settings.height,
        (draw_size.x * ppp).ceil() as u32,
        (draw_size.y * ppp).ceil() as u32,
        quality.scale(),
    );

    let mut video_rect = Rect::NOTHING;
    let mut canvas_clip_rect = Rect::NOTHING;
    egui::Frame::NONE.fill(theme::BG_CANVAS).show(ui, |ui| {
        let (canvas_rect, _) = ui.allocate_exact_size(video_avail, Sense::hover());
        canvas_clip_rect = canvas_rect;
        let centered_rect = Rect::from_center_size(canvas_rect.center(), draw_size);
        let painter = ui.painter().with_clip_rect(canvas_rect);
        painter.image(
            preview_tex_id,
            centered_rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
        video_rect = centered_rect;
    });

    let playhead = playback.playhead();
    if video_rect.is_positive() {
        let clipped_painter = ui
            .painter()
            .with_clip_rect(video_rect.intersect(canvas_clip_rect));
        let ui_enabled = ui.is_enabled();
        let (primary_down, ptr_pos) = if ui_enabled {
            ui.input(|i| {
                (
                    i.pointer.primary_down(),
                    i.pointer.interact_pos().or_else(|| i.pointer.hover_pos()),
                )
            })
        } else {
            (false, None)
        };

        if selected_clip.is_some()
            && gizmo_state.dragging_title.is_none()
            && gizmo_state.editing_title_id.is_none()
        {
            gizmo_state.selected_title_hint = None;
        }
        let is_playing_now = matches!(playback.state(), PlaybackState::Playing { .. });
        let active_titles = project.timeline.titles_at(playhead);
        if !ui_enabled || is_playing_now {
            gizmo_state.dragging_title = None;
            gizmo_state.editing_title_id = None;
            gizmo_state.editing_title_buf.clear();
            gizmo_state.editing_title_needs_focus = false;
        } else if let Some((drag_id, ..)) = gizmo_state.dragging_title
            && !active_titles.iter().any(|t| t.id == drag_id)
        {
            gizmo_state.dragging_title = None;
        }
        if let Some(edit_id) = gizmo_state.editing_title_id
            && !active_titles.iter().any(|t| t.id == edit_id)
        {
            gizmo_state.editing_title_id = None;
            gizmo_state.editing_title_buf.clear();
            gizmo_state.editing_title_needs_focus = false;
        }

        // Active Title Overlays with FadeInOut / SlideUp / Typewriter animation + live drag preview
        let mut drawn_titles: Vec<(&TitleOverlay, Rect)> = Vec::with_capacity(active_titles.len());
        for &title in &active_titles {
            let live_pos = if let Some((drag_id, orig_x, orig_y, grab_pos)) =
                gizmo_state.dragging_title
                && drag_id == title.id
                && let Some(ptr) = ptr_pos
            {
                let dx = (ptr.x - grab_pos.x) / video_rect.width().max(1.0);
                let dy = (ptr.y - grab_pos.y) / video_rect.height().max(1.0);
                Some((
                    (orig_x + dx).clamp(0.02, 0.98),
                    (orig_y + dy).clamp(0.02, 0.98),
                ))
            } else {
                None
            };
            let is_editing = gizmo_state.editing_title_id == Some(title.id);
            if let Some(title_rect) = draw_title_overlay(
                &clipped_painter,
                video_rect,
                seq_h,
                title,
                playhead,
                live_pos,
                is_editing,
            ) {
                drawn_titles.push((title, title_rect));
            }
        }

        // Direct on-preview title interaction: click to select, drag to move, double-click to edit
        let mut title_consumed_pointer = false;
        if ui_enabled && !is_playing_now {
            for &(title, title_rect) in drawn_titles.iter().rev() {
                if gizmo_state.editing_title_id == Some(title.id) {
                    title_consumed_pointer = true;
                    continue;
                }
                let resp = ui.interact(
                    title_rect,
                    ui.make_persistent_id(("preview_title_hit", title.id.0)),
                    Sense::click_and_drag(),
                );
                let is_dragging_this = gizmo_state
                    .dragging_title
                    .is_some_and(|(id, ..)| id == title.id);
                let is_hovered = resp.hovered();
                let is_selected =
                    gizmo_state.selected_title_hint == Some(title.id) || is_dragging_this;

                if is_hovered || is_dragging_this || resp.clicked() || resp.double_clicked() {
                    title_consumed_pointer = true;
                }
                if is_dragging_this {
                    ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                } else if is_hovered {
                    ui.ctx().set_cursor_icon(CursorIcon::Move);
                }

                if is_selected {
                    clipped_painter.rect_stroke(
                        title_rect.expand(2.0),
                        CornerRadius::same(3),
                        Stroke::new(1.5, theme::ACCENT_PURPLE),
                        egui::StrokeKind::Outside,
                    );
                } else if is_hovered {
                    clipped_painter.rect_stroke(
                        title_rect.expand(2.0),
                        CornerRadius::same(3),
                        Stroke::new(1.0, theme::ACCENT_PURPLE.gamma_multiply(0.7)),
                        egui::StrokeKind::Outside,
                    );
                }

                if resp.double_clicked() {
                    gizmo_state.dragging_title = None;
                    gizmo_state.drag = None;
                    gizmo_state.editing_title_id = Some(title.id);
                    gizmo_state.editing_title_buf = title.text.clone();
                    gizmo_state.editing_title_needs_focus = true;
                    gizmo_state.selected_title_hint = Some(title.id);
                    actions.push(AppAction::SelectTitle(Some(title.id)));
                } else if resp.drag_started_by(PointerButton::Primary)
                    && let Some(grab_pos) = resp.interact_pointer_pos()
                {
                    gizmo_state.dragging_title =
                        Some((title.id, title.pos_x, title.pos_y, grab_pos));
                    gizmo_state.selected_title_hint = Some(title.id);
                    gizmo_state.drag = None;
                    actions.push(AppAction::SelectTitle(Some(title.id)));
                } else if resp.clicked() {
                    gizmo_state.selected_title_hint = Some(title.id);
                    actions.push(AppAction::SelectTitle(Some(title.id)));
                }

                if is_dragging_this
                    && (resp.drag_stopped_by(PointerButton::Primary) || !primary_down)
                    && let Some((_, orig_x, orig_y, grab_pos)) = gizmo_state.dragging_title.take()
                    && let Some(ptr) = ptr_pos
                {
                    let dx = (ptr.x - grab_pos.x) / video_rect.width().max(1.0);
                    let dy = (ptr.y - grab_pos.y) / video_rect.height().max(1.0);
                    let new_x = (orig_x + dx).clamp(0.02, 0.98);
                    let new_y = (orig_y + dy).clamp(0.02, 0.98);
                    if (new_x - title.pos_x).abs() > 1e-4 || (new_y - title.pos_y).abs() > 1e-4 {
                        let mut updated = title.clone();
                        updated.pos_x = new_x;
                        updated.pos_y = new_y;
                        actions.push(AppAction::UpdateTitle(updated));
                    }
                }
            }
        }

        if ui_enabled
            && !title_consumed_pointer
            && gizmo_state.editing_title_id.is_none()
            && ptr_pos.is_some_and(|p| video_rect.contains(p))
            && ui.input(|i| i.pointer.primary_clicked())
        {
            gizmo_state.selected_title_hint = None;
        }

        // Inline floating text editor when double-clicking a title on the preview
        if let Some(edit_id) = gizmo_state.editing_title_id {
            if let Some((edit_title, edit_rect)) =
                drawn_titles.iter().find(|(t, _)| t.id == edit_id)
            {
                title_consumed_pointer = true;
                let editor_w = edit_rect
                    .width()
                    .clamp(210.0, (video_rect.width() - 16.0).max(210.0));
                let min_x = video_rect.left() + 8.0;
                let max_x = (video_rect.right() - editor_w - 8.0).max(min_x);
                let area_x = edit_rect.left().clamp(min_x, max_x);
                let min_y = video_rect.top() + 8.0;
                let max_y = (video_rect.bottom() - 96.0).max(min_y);
                let area_y = edit_rect.top().clamp(min_y, max_y);

                let mut commit = false;
                let mut cancel = false;
                let was_needs_focus = gizmo_state.editing_title_needs_focus;
                let area_resp =
                    egui::Area::new(egui::Id::unique(("preview_title_inline_editor", edit_id.0)))
                        .order(egui::Order::Foreground)
                        .fixed_pos(Pos2::new(area_x, area_y))
                        .show(ui.ctx(), |ui| {
                            egui::Frame::NONE
                                .fill(theme::BG_PANEL)
                                .stroke(Stroke::new(1.0, theme::ACCENT_PURPLE))
                                .corner_radius(CornerRadius::same(3))
                                .inner_margin(egui::Margin::same(6))
                                .show(ui, |ui| {
                                    ui.set_width(editor_w);
                                    let te_resp = ui.add(
                                        egui::TextEdit::multiline(
                                            &mut gizmo_state.editing_title_buf,
                                        )
                                        .desired_rows(2)
                                        .desired_width(editor_w)
                                        .font(egui::TextStyle::Body),
                                    );
                                    if gizmo_state.editing_title_needs_focus {
                                        te_resp.request_focus();
                                        gizmo_state.editing_title_needs_focus = false;
                                    }
                                    let (ctrl_enter, esc) = ui.input(|i| {
                                        (
                                            (i.modifiers.ctrl || i.modifiers.command)
                                                && i.key_pressed(egui::Key::Enter),
                                            i.key_pressed(egui::Key::Escape),
                                        )
                                    });
                                    if ctrl_enter {
                                        commit = true;
                                    } else if esc {
                                        cancel = true;
                                    }
                                    ui.add_space(4.0);
                                    ui.horizontal(|ui| {
                                        if ui
                                            .small_button(
                                                lang.t("OK (Ctrl+Enter)", "ОК (Ctrl+Enter)"),
                                            )
                                            .clicked()
                                        {
                                            commit = true;
                                        }
                                        if ui.small_button(lang.t("Esc", "Отмена")).clicked()
                                        {
                                            cancel = true;
                                        }
                                    });
                                });
                        });
                if !was_needs_focus
                    && !commit
                    && !cancel
                    && ui.input(|i| i.pointer.primary_clicked())
                    && !area_resp.response.contains_pointer()
                {
                    cancel = true;
                }

                if commit {
                    let mut updated = TitleOverlay::clone(edit_title);
                    updated.text = gizmo_state.editing_title_buf.clone();
                    actions.push(AppAction::UpdateTitle(updated));
                    gizmo_state.editing_title_id = None;
                    gizmo_state.editing_title_buf.clear();
                    gizmo_state.editing_title_needs_focus = false;
                } else if cancel {
                    gizmo_state.editing_title_id = None;
                    gizmo_state.editing_title_buf.clear();
                    gizmo_state.editing_title_needs_focus = false;
                }
            } else {
                gizmo_state.editing_title_id = None;
                gizmo_state.editing_title_buf.clear();
                gizmo_state.editing_title_needs_focus = false;
            }
        }

        if let Some(active_cue) = active_caption {
            draw_caption_overlay(
                &clipped_painter,
                video_rect,
                seq_w,
                seq_h,
                active_cue,
                &project.timeline.caption_appearance,
                playhead,
            );
        }

        // Re-draw selected title outline above captions so title handles remain clearly visible
        if let Some(sel_tid) = gizmo_state.selected_title_hint
            && let Some((_, title_rect)) = drawn_titles.iter().find(|(t, _)| t.id == sel_tid)
        {
            clipped_painter.rect_stroke(
                title_rect.expand(2.0),
                CornerRadius::same(3),
                Stroke::new(1.5, theme::ACCENT_PURPLE),
                egui::StrokeKind::Outside,
            );
        }

        let overlay_painter = ui.painter().with_clip_rect(canvas_clip_rect);
        if *show_rule_of_thirds {
            draw_rule_of_thirds(&clipped_painter, video_rect);
        }
        if *show_safe_margins {
            draw_safe_margins(&overlay_painter, video_rect);
        }
        if playback.effects_bypass() {
            let badge =
                Rect::from_min_size(video_rect.min + Vec2::new(8.0, 8.0), Vec2::new(100.0, 20.0));
            clipped_painter.rect_filled(badge, CornerRadius::same(3), theme::ACCENT_AMBER);
            clipped_painter.text(
                badge.center(),
                Align2::CENTER_CENTER,
                lang.t("FX BYPASSED", "FX ВЫКЛ"),
                FontId::monospace(10.0),
                theme::BG_CANVAS,
            );
        }
        let is_playing = matches!(playback.state(), PlaybackState::Playing { .. });
        let allow_clip_gizmo_interact = !title_consumed_pointer
            && gizmo_state.dragging_title.is_none()
            && gizmo_state.editing_title_id.is_none();
        if *show_gizmos && !is_playing {
            handle_and_draw_gizmo(
                ui,
                &overlay_painter,
                video_rect,
                project,
                playhead,
                selected_clip,
                gizmo_state,
                allow_clip_gizmo_interact,
                actions,
            );
        } else {
            gizmo_state.drag = None;
        }
    }

    ui.add_space(4.0);
    // Single-row Precision Film-Table transport bar (Figure 1, Section 2.3)
    let bar_rect = ui.available_rect_before_wrap();
    egui::Frame::NONE
        .fill(theme::BG_PANEL)
        .stroke(Stroke::new(1.0, theme::BORDER_HAIRLINE))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(egui::Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.set_min_width((bar_rect.width() - 16.0).max(64.0));
            ui.horizontal_centered(|ui| {
                // Left: clickable monospace timecode jump + / total duration
                let tc = playhead.format_timecode(fps);
                let dur_tc = total_dur.format_timecode(fps);
                if gizmo_state.tc_editing {
                    let te = ui.add(
                        egui::TextEdit::singleline(&mut gizmo_state.tc_buf)
                            .desired_width(82.0)
                            .font(FontId::monospace(11.5)),
                    );
                    if gizmo_state.tc_needs_focus {
                        te.request_focus();
                        gizmo_state.tc_needs_focus = false;
                    }
                    let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
                    let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if esc {
                        gizmo_state.tc_editing = false;
                    } else if enter || te.lost_focus() {
                        if let Some(secs) = parse_timecode_jump(&gizmo_state.tc_buf, fps.as_f64()) {
                            let target = Time::from_secs_f64(secs.max(0.0)).min(total_dur);
                            playback.seek(target);
                        }
                        gizmo_state.tc_editing = false;
                    }
                } else if ui
                    .add(
                        egui::Button::new(
                            egui::RichText::new(&tc)
                                .monospace()
                                .size(12.0)
                                .strong()
                                .color(theme::TEXT_PRIMARY),
                        )
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::NONE),
                    )
                    .on_hover_text(lang.t(
                        "Click to type timecode or seconds and jump",
                        "Кликните, чтобы ввести таймкод или секунды",
                    ))
                    .clicked()
                {
                    gizmo_state.tc_buf = tc;
                    gizmo_state.tc_editing = true;
                    gizmo_state.tc_needs_focus = true;
                }
                ui.label(
                    egui::RichText::new(format!("/ {dur_tc}"))
                        .monospace()
                        .size(11.0)
                        .color(theme::TEXT_MUTED),
                );
                if let PlaybackState::Playing { rate } = playback.state()
                    && (rate - 1.0).abs() > 0.01
                {
                    ui.colored_label(theme::ACCENT_VERMILION, format!("{rate:.1}x"));
                }

                // Right: Overlays menu + Zoom dropdown + inline horizontal VU & Mute + Quality segmented control
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;

                    // Overlays & View popover menu (replaces button wall)
                    let any_overlay = *show_safe_margins
                        || *show_rule_of_thirds
                        || playback.effects_bypass()
                        || scopes_open;
                    icons::menu_button_with_chevron(
                        ui,
                        lang.t("Overlays", "Оверлеи"),
                        11.0,
                        if any_overlay {
                            theme::TEXT_PRIMARY
                        } else {
                            theme::TEXT_MUTED
                        },
                        |ui| {
                            ui.set_min_width(185.0);
                            ui.checkbox(
                                show_gizmos,
                                lang.t("Transform Gizmos", "Гизмо трансформации"),
                            );
                            ui.checkbox(
                                show_safe_margins,
                                lang.t("Safe Margins (80/90%)", "Безопасные поля"),
                            );
                            ui.checkbox(
                                show_rule_of_thirds,
                                lang.t("Rule of Thirds (3×3)", "Правило третей (3×3)"),
                            );
                            let mut bypassed = playback.effects_bypass();
                            if ui
                                .checkbox(
                                    &mut bypassed,
                                    lang.t("FX Bypass (Before/After)", "Обход эффектов (FX)"),
                                )
                                .changed()
                            {
                                actions.push(AppAction::ToggleEffectsBypass);
                            }
                            let mut scopes_val = scopes_open;
                            if ui
                                .checkbox(&mut scopes_val, lang.t("Video Scopes", "Видеоскопы"))
                                .changed()
                            {
                                actions.push(AppAction::ToggleScopes);
                            }
                            ui.separator();
                            if ui
                                .button(lang.t("+ Add Lower Third Title", "+ Добавить титр"))
                                .clicked()
                            {
                                actions.push(AppAction::AddTitlePreset(TitlePreset::LowerThird));
                                ui.close();
                            }
                        },
                    );

                    // Zoom dropdown: Fit / 50% / 100%
                    let zoom_lbl = match *preview_zoom {
                        None => lang.t("Fit", "Авто"),
                        Some(z) if (z - 0.5).abs() < 0.05 => "50%",
                        Some(z) if (z - 1.0).abs() < 0.05 => "100%",
                        Some(_) => "Custom",
                    };
                    icons::menu_button_with_chevron(ui, zoom_lbl, 11.0, theme::TEXT_MUTED, |ui| {
                        ui.set_min_width(90.0);
                        if ui
                            .selectable_label(preview_zoom.is_none(), lang.t("Fit", "Вписать"))
                            .clicked()
                        {
                            *preview_zoom = None;
                            ui.close();
                        }
                        if ui
                            .selectable_label(
                                preview_zoom.is_some_and(|z| (z - 0.5).abs() < 0.05),
                                "50%",
                            )
                            .clicked()
                        {
                            *preview_zoom = Some(0.5);
                            ui.close();
                        }
                        if ui
                            .selectable_label(
                                preview_zoom.is_some_and(|z| (z - 1.0).abs() < 0.05),
                                "100%",
                            )
                            .clicked()
                        {
                            *preview_zoom = Some(1.0);
                            ui.close();
                        }
                    });

                    // Preview Mute toggle + inline compact horizontal stereo VU meter
                    let muted = *preview_muted;
                    let mute_col = if muted {
                        theme::ACCENT_VERMILION
                    } else {
                        theme::TEXT_MUTED
                    };
                    let mute_resp = icons::icon_button(
                        ui,
                        Vec2::new(22.0, 20.0),
                        if muted {
                            theme::BG_ELEVATED
                        } else {
                            Color32::TRANSPARENT
                        },
                        Stroke::new(1.0, theme::BORDER_HAIRLINE),
                        CornerRadius::same(3),
                        mute_col,
                        |painter, center, col| {
                            icons::draw_speaker(painter, center, 12.0, muted, col);
                        },
                    );
                    if mute_resp
                        .on_hover_text(lang.t("Mute preview audio", "Выключить звук превью"))
                        .clicked()
                    {
                        *preview_muted = !*preview_muted;
                    }

                    if !two_row_transport {
                        let meter = playback.audio_meter();
                        draw_inline_vu_meter(ui, &meter, *preview_muted);
                    }

                    // Joined Quality segmented control: Full | 1/2 | 1/4
                    ui.allocate_ui_with_layout(
                        Vec2::new(104.0, 20.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            theme::segmented_control(
                                ui,
                                quality,
                                &[
                                    (PreviewQuality::Full, "Full"),
                                    (PreviewQuality::Half, "1/2"),
                                    (PreviewQuality::Quarter, "1/4"),
                                ],
                            );
                        },
                    );
                });
            });

            // Centered joined transport cluster
            let draw_transport_buttons =
                |ui: &mut egui::Ui, playback: &mut PlaybackEngine, actions: &mut Vec<AppAction>| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    ui.horizontal(|ui| {
                        let mk_btn = |lbl: &str| {
                            egui::Button::new(
                                egui::RichText::new(lbl)
                                    .size(11.0)
                                    .color(theme::TEXT_PRIMARY),
                            )
                            .fill(theme::BG_ELEVATED)
                            .stroke(Stroke::new(1.0, theme::BORDER_HAIRLINE))
                            .corner_radius(CornerRadius::same(2))
                            .min_size(Vec2::new(24.0, 22.0))
                        };
                        if ui
                            .add(mk_btn("|<"))
                            .on_hover_text(lang.t("Jump to Start", "В начало"))
                            .clicked()
                        {
                            playback.pause();
                            playback.seek(Time::ZERO);
                        }
                        if ui
                            .add(mk_btn("<|"))
                            .on_hover_text(lang.t("Previous Frame (←)", "Предыдущий кадр (←)"))
                            .clicked()
                        {
                            playback.step_frames(-1);
                        }
                        let is_playing = matches!(playback.state(), PlaybackState::Playing { .. });
                        let play_btn = egui::Button::new("")
                            .fill(if is_playing {
                                theme::ACCENT_VERMILION
                            } else {
                                theme::BG_ELEVATED
                            })
                            .stroke(Stroke::new(
                                1.0,
                                if is_playing {
                                    theme::ACCENT_VERMILION
                                } else {
                                    theme::BORDER_HAIRLINE
                                },
                            ))
                            .corner_radius(CornerRadius::same(2))
                            .min_size(Vec2::new(34.0, 22.0));
                        let play_resp = ui.add(play_btn).on_hover_text(
                            lang.t("Play / Pause (Space)", "Воспроизведение / Пауза (Space)"),
                        );
                        let icon_col = if is_playing {
                            Color32::WHITE
                        } else {
                            theme::TEXT_PRIMARY
                        };
                        let c = play_resp.rect.center();
                        if is_playing {
                            let bar_w = 2.4;
                            let bar_h = 9.5;
                            let gap = 2.4;
                            ui.painter().rect_filled(
                                Rect::from_center_size(
                                    Pos2::new(c.x - gap, c.y),
                                    Vec2::new(bar_w, bar_h),
                                ),
                                1.0,
                                icon_col,
                            );
                            ui.painter().rect_filled(
                                Rect::from_center_size(
                                    Pos2::new(c.x + gap, c.y),
                                    Vec2::new(bar_w, bar_h),
                                ),
                                1.0,
                                icon_col,
                            );
                        } else {
                            let tri = vec![
                                Pos2::new(c.x - 3.2, c.y - 4.8),
                                Pos2::new(c.x + 4.8, c.y),
                                Pos2::new(c.x - 3.2, c.y + 4.8),
                            ];
                            ui.painter().add(egui::Shape::convex_polygon(
                                tri,
                                icon_col,
                                Stroke::NONE,
                            ));
                        }
                        if play_resp.clicked() {
                            playback.toggle_play();
                        }
                        if ui
                            .add(mk_btn("|>"))
                            .on_hover_text(lang.t("Next Frame (→)", "Следующий кадр (→)"))
                            .clicked()
                        {
                            playback.step_frames(1);
                        }
                        if ui
                            .add(mk_btn(">|"))
                            .on_hover_text(lang.t("Jump to End", "В конец"))
                            .clicked()
                        {
                            playback.pause();
                            playback.seek(total_dur);
                        }
                        let marker_resp = ui.add(mk_btn("")).on_hover_text(
                            lang.t("Add Marker at Playhead (M)", "Поставить маркер (M)"),
                        );
                        icons::draw_flag(
                            ui.painter(),
                            marker_resp.rect.center(),
                            11.5,
                            if marker_resp.hovered() {
                                Color32::WHITE
                            } else {
                                theme::TEXT_PRIMARY
                            },
                        );
                        if marker_resp.clicked() {
                            actions.push(AppAction::AddMarkerAt {
                                time: playback.playhead(),
                                clip_id: None,
                            });
                        }
                    });
                };

            if two_row_transport {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let pad = ((ui.available_width() - 170.0) * 0.5).max(0.0);
                    ui.add_space(pad);
                    draw_transport_buttons(ui, playback, actions);
                });
            } else {
                let inner = ui.min_rect();
                let transport_rect = Rect::from_center_size(inner.center(), Vec2::new(178.0, 24.0));
                ui.scope_builder(egui::UiBuilder::new().max_rect(transport_rect), |ui| {
                    ui.with_layout(
                        egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
                        |ui| {
                            draw_transport_buttons(ui, playback, actions);
                        },
                    );
                });
            }
        });

    target_dims
}

/// Parses `HH:MM:SS:FF`, `MM:SS`, or decimal seconds for direct timecode jump.
fn parse_timecode_jump(input: &str, fps: f64) -> Option<f64> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    let parts: Vec<&str> = s.split([':', ';']).collect();
    match parts.len() {
        1 => s.parse::<f64>().ok().filter(|v| v.is_finite()),
        2 => {
            let m = parts[0].parse::<f64>().ok()?;
            let sec = parts[1].parse::<f64>().ok()?;
            Some(m * 60.0 + sec)
        }
        3 => {
            let h = parts[0].parse::<f64>().ok()?;
            let m = parts[1].parse::<f64>().ok()?;
            let sec = parts[2].parse::<f64>().ok()?;
            Some(h * 3600.0 + m * 60.0 + sec)
        }
        4 => {
            let h = parts[0].parse::<f64>().ok()?;
            let m = parts[1].parse::<f64>().ok()?;
            let sec = parts[2].parse::<f64>().ok()?;
            let frames = parts[3].parse::<f64>().ok()?;
            Some(h * 3600.0 + m * 60.0 + sec + frames / fps.max(1.0))
        }
        _ => None,
    }
}

/// Compact dual-channel horizontal VU meter in the preview transport bar (Precision Film-Table).
fn draw_inline_vu_meter(ui: &mut egui::Ui, meter: &kadr_audio::AudioMeterState, muted: bool) {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(48.0, 14.0), Sense::click());
    let snap = meter.snapshot();
    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same(2),
        theme::BG_CANVAS,
        Stroke::new(1.0, theme::BORDER_HAIRLINE),
        egui::StrokeKind::Inside,
    );

    let inner = rect.shrink(2.0);
    let lane_h = ((inner.height() - 2.0) * 0.5).max(2.0);
    let to_norm = |lin: f32| -> f32 {
        if muted || lin <= 1e-5 {
            0.0
        } else {
            let db = 20.0 * lin.log10();
            ((db + 60.0) / 60.0).clamp(0.0, 1.0)
        }
    };
    let levels = [to_norm(snap.peak_l), to_norm(snap.peak_r)];
    for (idx, frac) in levels.into_iter().enumerate() {
        let y0 = inner.top() + idx as f32 * (lane_h + 2.0);
        let bg = Rect::from_min_size(
            Pos2::new(inner.left(), y0),
            Vec2::new(inner.width(), lane_h),
        );
        painter.rect_filled(bg, CornerRadius::ZERO, theme::BG_ELEVATED);
        if frac > 0.005 {
            let col = if frac > 0.92 {
                theme::ACCENT_VERMILION
            } else if frac > 0.78 {
                theme::ACCENT_AMBER
            } else {
                theme::ACCENT_AUDIO
            };
            let fill = Rect::from_min_size(
                Pos2::new(inner.left(), y0),
                Vec2::new(inner.width() * frac, lane_h),
            );
            painter.rect_filled(fill, CornerRadius::ZERO, col);
        }
    }
    if resp.clicked() {
        meter.reset_clip();
    }
}

fn draw_title_overlay(
    painter: &egui::Painter,
    video_rect: Rect,
    seq_h: f32,
    title: &TitleOverlay,
    playhead: Time,
    pos_override: Option<(f32, f32)>,
    hide_text: bool,
) -> Option<Rect> {
    if !video_rect.is_positive() {
        return None;
    }
    let raw = title.text.trim();
    if raw.is_empty() && !hide_text {
        return None;
    }

    let elapsed = (playhead - title.start).as_secs_f64().max(0.0) as f32;
    let dur = title.duration.as_secs_f64().max(0.001) as f32;
    let remaining = (dur - elapsed).max(0.0);

    let mut alpha_mul = 1.0_f32;
    let mut y_offset_px = 0.0_f32;
    let display_text: String = if raw.is_empty() {
        " ".to_string()
    } else {
        match title.animation {
            TitleAnimation::None => raw.to_string(),
            TitleAnimation::FadeInOut => {
                let ramp = (dur * 0.25).clamp(0.05, 0.45);
                let fade_in = (elapsed / ramp).clamp(0.0, 1.0);
                let fade_out = (remaining / ramp).clamp(0.0, 1.0);
                alpha_mul = fade_in.min(fade_out);
                raw.to_string()
            }
            TitleAnimation::SlideUp => {
                let ramp = (dur * 0.30).clamp(0.05, 0.45);
                let p = (elapsed / ramp).clamp(0.0, 1.0);
                let ease_out = 1.0 - (1.0 - p) * (1.0 - p);
                alpha_mul = ease_out;
                y_offset_px = (1.0 - ease_out) * (video_rect.height() * 0.08);
                raw.to_string()
            }
            TitleAnimation::Typewriter => {
                let reveal_dur = (dur * 0.75).clamp(0.2, 2.5);
                let frac = (elapsed / reveal_dur).clamp(0.0, 1.0);
                let total_chars = raw.chars().count();
                let visible = ((total_chars as f32 * frac).ceil() as usize).clamp(1, total_chars);
                raw.chars().take(visible).collect()
            }
        }
    };

    if alpha_mul <= 0.01 && !hide_text && pos_override.is_none() {
        return None;
    }

    let scale = video_rect.height() / seq_h.max(1.0);
    let font_px = (title.font_size * scale).clamp(10.0, 120.0);
    let font = if title.bold {
        FontId::new(font_px, egui::FontFamily::Proportional)
    } else {
        FontId::proportional(font_px)
    };

    let text_col = Color32::from_rgba_unmultiplied(
        title.color_rgba[0],
        title.color_rgba[1],
        title.color_rgba[2],
        ((title.color_rgba[3] as f32) * alpha_mul).round() as u8,
    );
    let bg_alpha = ((title.bg_rgba[3] as f32) * alpha_mul).round() as u8;
    let wrap_w = (video_rect.width() * 0.88).max(40.0);
    let galley = painter.layout(display_text.clone(), font.clone(), text_col, wrap_w);
    let text_size = galley.size();
    let anchor_w = if matches!(title.animation, TitleAnimation::Typewriter) {
        painter
            .layout(title.text.clone(), font.clone(), text_col, wrap_w)
            .size()
            .x
    } else {
        text_size.x
    };

    let (norm_x, norm_y) = pos_override.unwrap_or((title.pos_x, title.pos_y));
    let anchor_x = video_rect.left() + norm_x.clamp(0.0, 1.0) * video_rect.width();
    let anchor_y = video_rect.top() + norm_y.clamp(0.0, 1.0) * video_rect.height() + y_offset_px;

    let left_x = match title.align {
        TitleAlign::Left => anchor_x,
        TitleAlign::Center => anchor_x - anchor_w * 0.5,
        TitleAlign::Right => anchor_x - anchor_w,
    };
    let top_y = anchor_y - text_size.y * 0.5;
    let text_pos = Pos2::new(left_x, top_y);

    let pad = Vec2::new(
        (font_px * 0.45).clamp(6.0, 18.0),
        (font_px * 0.25).clamp(4.0, 12.0),
    );
    let bg_rect = Rect::from_min_size(text_pos - pad, text_size + pad * 2.0);
    let hit_size = Vec2::new(bg_rect.width().max(48.0), bg_rect.height().max(24.0));
    let title_rect = Rect::from_center_size(bg_rect.center(), hit_size);

    if !hide_text && alpha_mul > 0.01 {
        if bg_alpha > 0 {
            painter.rect_filled(
                bg_rect,
                CornerRadius::same(6),
                Color32::from_rgba_unmultiplied(
                    title.bg_rgba[0],
                    title.bg_rgba[1],
                    title.bg_rgba[2],
                    bg_alpha,
                ),
            );
        }

        let outline_px = (title.outline_px * scale).clamp(0.0, 6.0);
        if outline_px >= 0.4 {
            let outline_col = Color32::from_rgba_unmultiplied(0, 0, 0, (220.0 * alpha_mul) as u8);
            let outline_galley = painter.layout(display_text, font, outline_col, wrap_w);
            for (ox, oy) in [
                (-outline_px, 0.0),
                (outline_px, 0.0),
                (0.0, -outline_px),
                (0.0, outline_px),
            ] {
                painter.galley(
                    text_pos + Vec2::new(ox, oy),
                    outline_galley.clone(),
                    outline_col,
                );
            }
        }

        // Faux-bold reinforcement when bold is enabled
        if title.bold {
            painter.galley(text_pos + Vec2::new(0.6, 0.0), galley.clone(), text_col);
        }
        painter.galley(text_pos, galley, text_col);
    }

    Some(title_rect)
}

fn draw_rule_of_thirds(painter: &egui::Painter, rect: Rect) {
    let stroke = Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 95));
    for i in 1..=2 {
        let frac = i as f32 / 3.0;
        let x = rect.left() + rect.width() * frac;
        let y = rect.top() + rect.height() * frac;
        painter.line_segment(
            [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
            stroke,
        );
        painter.line_segment(
            [Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)],
            stroke,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_outlined_caption_word(
    painter: &egui::Painter,
    pos: Pos2,
    text: &str,
    font: FontId,
    text_color: Color32,
    outline_px: f32,
    bold: bool,
    precomputed_galley: Option<std::sync::Arc<egui::Galley>>,
) {
    let outline_col = Color32::from_rgba_unmultiplied(0, 0, 0, 240);
    let bold_dx = (font.size * 0.045).clamp(0.6, 2.2);
    if outline_px >= 0.4 {
        let diag = outline_px * std::f32::consts::FRAC_1_SQRT_2;
        let outline_galley = painter.layout_no_wrap(text.to_string(), font.clone(), outline_col);
        for (ox, oy) in [
            (-outline_px, 0.0),
            (outline_px, 0.0),
            (0.0, -outline_px),
            (0.0, outline_px),
            (-diag, -diag),
            (diag, -diag),
            (-diag, diag),
            (diag, diag),
        ] {
            painter.galley(pos + Vec2::new(ox, oy), outline_galley.clone(), outline_col);
        }
    }
    let galley = precomputed_galley
        .unwrap_or_else(|| painter.layout_no_wrap(text.to_string(), font, text_color));
    if bold {
        painter.galley(pos + Vec2::new(bold_dx, 0.0), galley.clone(), text_color);
    }
    painter.galley(pos, galley, text_color);
}

struct MeasuredCaptionWord {
    text: String,
    base_size: Vec2,
    galley: std::sync::Arc<egui::Galley>,
    is_active: bool,
}

fn split_trailing_punct(word: &str) -> (&str, &str) {
    let core = word.trim_end_matches([
        '.', ',', '!', '?', ';', ':', '…', '»', '”', '’', '"', '\'', ')', ']', '}',
    ]);
    if core.is_empty() {
        (word, "")
    } else {
        (core, &word[core.len()..])
    }
}

fn wrap_caption_paragraphs(
    paragraphs: Vec<Vec<MeasuredCaptionWord>>,
    space_w: f32,
    max_line_w: f32,
) -> Vec<(Vec<MeasuredCaptionWord>, f32, f32)> {
    let mut lines: Vec<(Vec<MeasuredCaptionWord>, f32, f32)> = Vec::new();
    for words in paragraphs {
        let mut cur_line: Vec<MeasuredCaptionWord> = Vec::new();
        let mut cur_w = 0.0_f32;
        let mut cur_h = 0.0_f32;

        for word in words {
            let add_w = if cur_line.is_empty() {
                word.base_size.x
            } else {
                space_w + word.base_size.x
            };
            if !cur_line.is_empty() && cur_w + add_w > max_line_w {
                lines.push((std::mem::take(&mut cur_line), cur_w, cur_h));
                cur_w = word.base_size.x;
                cur_h = word.base_size.y;
                cur_line.push(word);
            } else {
                cur_w += add_w;
                cur_h = cur_h.max(word.base_size.y);
                cur_line.push(word);
            }
        }
        if !cur_line.is_empty() {
            lines.push((cur_line, cur_w, cur_h));
        }
    }
    lines
}

#[allow(clippy::too_many_arguments)]
fn draw_caption_overlay(
    painter: &egui::Painter,
    video_rect: Rect,
    seq_w: f32,
    seq_h: f32,
    active_cue: &CaptionCue,
    appearance: &CaptionAppearance,
    playhead: Time,
) {
    let trimmed = active_cue.text.trim();
    if trimmed.is_empty() || !video_rect.is_positive() {
        return;
    }

    let app = appearance.sanitized();
    let style = app.style;
    let font_mul = app.font_scale;
    let y_norm = app.y_pos_norm;
    let bg_alpha = (app.bg_opacity * 255.0).round() as u8;
    let accent = Color32::from_rgba_unmultiplied(
        app.accent_color[0],
        app.accent_color[1],
        app.accent_color[2],
        app.accent_color[3],
    );

    // Sequence-aware vertical reference: prevents oversized text on 9:16 portrait or ultra-narrow viewports.
    let aspect = (seq_w / seq_h.max(1.0)).clamp(0.4, 3.0);
    let eff_h = if aspect < 1.0 {
        video_rect.height().min(video_rect.width() * 1.45)
    } else {
        video_rect.height()
    };

    // Scale font limits proportionally to effective viewport height so 4K and tiny panels stay balanced.
    let min_font_px = (eff_h * 0.015).clamp(6.0, 12.0);
    let max_font_px = (eff_h * 0.22).max(56.0);
    let max_box_h = (video_rect.height() - 16.0).max(20.0);

    match style {
        CaptionStyle::Classic => {
            let pad = Vec2::new(12.0, 6.0);
            let normalized = trimmed.replace("\r\n", "\n").replace('\r', "\n");
            let mut font_size = (eff_h * 0.048 * font_mul).clamp(min_font_px, max_font_px);
            let max_inner_w = (video_rect.width() - pad.x * 2.0 - 8.0).max(1.0);
            let wrap_width = (video_rect.width() * 0.85).clamp(1.0, max_inner_w);
            let mut galley = painter.layout(
                normalized.clone(),
                FontId::proportional(font_size),
                Color32::WHITE,
                wrap_width,
            );
            let classic_max_h = (video_rect.height() - 12.0).max(20.0);
            if galley.size().y + pad.y * 2.0 > classic_max_h {
                let scale =
                    ((classic_max_h - pad.y * 2.0) / galley.size().y.max(1.0)).clamp(0.5, 1.0);
                font_size = (font_size * scale).max(min_font_px);
                galley = painter.layout(
                    normalized,
                    FontId::proportional(font_size),
                    Color32::WHITE,
                    wrap_width,
                );
            }
            let box_size = galley.size() + pad * 2.0;
            let anchor_y = video_rect.top() + video_rect.height() * y_norm;
            let center_x = video_rect.center().x;
            let half_w = (box_size.x * 0.5).min(video_rect.width() * 0.5);
            let max_top = (video_rect.bottom() - box_size.y - 4.0).max(video_rect.top() + 4.0);
            let bg_top = (anchor_y - box_size.y * 0.5).clamp(video_rect.top() + 4.0, max_top);
            let bg_bottom = (bg_top + box_size.y).min(video_rect.bottom() - 2.0);
            let bg_rect = Rect::from_min_max(
                Pos2::new(center_x - half_w, bg_top),
                Pos2::new(center_x + half_w, bg_bottom),
            );
            if bg_alpha > 0 {
                painter.rect_filled(
                    bg_rect,
                    CornerRadius::same(4),
                    Color32::from_rgba_unmultiplied(10, 12, 16, bg_alpha),
                );
            }
            painter.galley(bg_rect.min + pad, galley, Color32::WHITE);
        }
        CaptionStyle::ShortsPop => {
            let normalized = trimmed.replace("\r\n", "\n").replace('\r', "\n");
            let upper = normalized.to_uppercase();
            let pop_scale = caption_pop_scale(active_cue, playhead);
            let mut base_font_size = (eff_h * 0.062 * font_mul).clamp(min_font_px, max_font_px);
            let outline_px = (3.0 * (eff_h / 540.0).clamp(0.65, 1.8)).clamp(1.6, 5.4);
            let max_line_w = (video_rect.width() * 0.86)
                .min((video_rect.width() - outline_px * 2.0 - 8.0).max(1.0))
                .max(1.0);

            // Measure and wrap at base_font_size so pop animation never causes line-wrap jitter.
            let measure_shorts = |bfs: f32| {
                let bfont = FontId::proportional(bfs);
                let bspace_w = (bfs * 0.30).max(4.0);
                let paras: Vec<Vec<MeasuredCaptionWord>> = upper
                    .split('\n')
                    .map(|para| {
                        para.split_whitespace()
                            .map(|w| {
                                let g = painter.layout_no_wrap(
                                    w.to_string(),
                                    bfont.clone(),
                                    Color32::WHITE,
                                );
                                let base_size = g.size();
                                MeasuredCaptionWord {
                                    text: w.to_string(),
                                    base_size,
                                    galley: g,
                                    is_active: false,
                                }
                            })
                            .collect()
                    })
                    .filter(|p: &Vec<MeasuredCaptionWord>| !p.is_empty())
                    .collect();
                let lines = wrap_caption_paragraphs(paras, bspace_w, max_line_w);
                let lgap = (bfs * 0.14).clamp(2.0, 8.0);
                let th: f32 = lines.iter().map(|(_, _, h)| *h).sum::<f32>()
                    + lgap * (lines.len().saturating_sub(1) as f32);
                (lines, bspace_w, lgap, th)
            };

            let (mut lines, mut space_w, mut line_gap, mut total_h) =
                measure_shorts(base_font_size);
            if total_h > max_box_h && base_font_size > min_font_px {
                let scale = (max_box_h / total_h.max(1.0)).clamp(0.4, 1.0);
                base_font_size = (base_font_size * scale).max(min_font_px);
                (lines, space_w, line_gap, total_h) = measure_shorts(base_font_size);
            }
            if lines.is_empty() {
                return;
            }
            let draw_font = FontId::proportional(base_font_size * pop_scale);
            let anchor_y = video_rect.top() + video_rect.height() * y_norm;
            let max_top = (video_rect.bottom() - total_h - 8.0).max(video_rect.top() + 8.0);
            let mut y = (anchor_y - total_h * 0.5).clamp(video_rect.top() + 8.0, max_top);
            let center_x = video_rect.center().x;

            for (line_words, line_w, line_h) in lines {
                let mut x = center_x - line_w * 0.5;
                for word in line_words {
                    let wy = y + (line_h - word.base_size.y) * 0.5;
                    if (pop_scale - 1.0).abs() > 1e-3 {
                        let pop_g = painter.layout_no_wrap(
                            word.text.clone(),
                            draw_font.clone(),
                            Color32::WHITE,
                        );
                        let psize = pop_g.size();
                        let px = x + (word.base_size.x - psize.x) * 0.5;
                        let py = wy + (word.base_size.y - psize.y) * 0.5;
                        draw_outlined_caption_word(
                            painter,
                            Pos2::new(px, py),
                            &word.text,
                            draw_font.clone(),
                            Color32::WHITE,
                            outline_px,
                            true,
                            Some(pop_g),
                        );
                    } else {
                        draw_outlined_caption_word(
                            painter,
                            Pos2::new(x, wy),
                            &word.text,
                            draw_font.clone(),
                            Color32::WHITE,
                            outline_px,
                            true,
                            Some(word.galley),
                        );
                    }
                    x += word.base_size.x + space_w;
                }
                y += line_h + line_gap;
            }
        }
        CaptionStyle::KaraokeHighlight | CaptionStyle::BoldBox => {
            let active_idx = caption_active_word_index(active_cue, playhead);
            let pop_scale = caption_pop_scale(active_cue, playhead);
            let mut base_font_size = (eff_h * 0.056 * font_mul).clamp(min_font_px, max_font_px);
            let is_karaoke = matches!(style, CaptionStyle::KaraokeHighlight);
            let active_scale = if is_karaoke {
                1.0 + (pop_scale - 1.0) * 0.75
            } else {
                1.0
            };
            let outline_px = (2.2 * (eff_h / 540.0).clamp(0.65, 1.6)).clamp(1.2, 4.0);
            let pill_pad_x = (base_font_size * 0.24).clamp(3.0, 9.0);
            let pill_pad_y = (base_font_size * 0.14).clamp(2.0, 6.0);
            let max_line_w = (video_rect.width() * 0.86)
                .min((video_rect.width() - outline_px * 2.0 - pill_pad_x * 2.0 - 8.0).max(1.0))
                .max(1.0);

            // Measure and wrap EVERY word strictly at `base_font_size` so activating a word
            // never changes line widths, never re-wraps lines, and never shifts neighboring words.
            let normalized = trimmed.replace("\r\n", "\n").replace('\r', "\n");
            let measure_words = |bfs: f32| {
                let bfont = FontId::proportional(bfs);
                let bspace_w = (bfs * 0.34).max(5.0);
                let mut global_word_idx = 0usize;
                let paras: Vec<Vec<MeasuredCaptionWord>> = normalized
                    .split('\n')
                    .map(|para| {
                        para.split_whitespace()
                            .map(|w| {
                                let is_active = active_idx == Some(global_word_idx);
                                global_word_idx += 1;
                                let g = painter.layout_no_wrap(
                                    w.to_string(),
                                    bfont.clone(),
                                    Color32::WHITE,
                                );
                                let base_size = g.size();
                                MeasuredCaptionWord {
                                    text: w.to_string(),
                                    base_size,
                                    galley: g,
                                    is_active,
                                }
                            })
                            .collect()
                    })
                    .filter(|p: &Vec<MeasuredCaptionWord>| !p.is_empty())
                    .collect();
                let lines = wrap_caption_paragraphs(paras, bspace_w, max_line_w);
                let lgap = (bfs * 0.24).clamp(4.0, 12.0);
                let th: f32 = lines.iter().map(|(_, _, h)| *h).sum::<f32>()
                    + lgap * (lines.len().saturating_sub(1) as f32);
                (lines, bfont, bspace_w, lgap, th)
            };

            let (mut lines, mut base_font, mut space_w, mut line_gap, mut total_h) =
                measure_words(base_font_size);
            if total_h > max_box_h && base_font_size > min_font_px {
                let scale = (max_box_h / total_h.max(1.0)).clamp(0.4, 1.0);
                base_font_size = (base_font_size * scale).max(min_font_px);
                (lines, base_font, space_w, line_gap, total_h) = measure_words(base_font_size);
            }
            if lines.is_empty() {
                return;
            }
            let anchor_y = video_rect.top() + video_rect.height() * y_norm;
            let max_top = (video_rect.bottom() - total_h - 10.0).max(video_rect.top() + 8.0);
            let mut y = (anchor_y - total_h * 0.5).clamp(video_rect.top() + 8.0, max_top);
            let center_x = video_rect.center().x;

            let pill_col = Color32::from_rgba_unmultiplied(
                accent.r(),
                accent.g(),
                accent.b(),
                bg_alpha.max(180),
            );

            for (line_words, line_w, line_h) in lines {
                let mut x = center_x - line_w * 0.5;
                for word in line_words {
                    let wy = y + (line_h - word.base_size.y) * 0.5;
                    if is_karaoke {
                        if word.is_active {
                            let active_font = FontId::proportional(base_font_size * active_scale);
                            let active_g = painter.layout_no_wrap(
                                word.text.clone(),
                                active_font.clone(),
                                accent,
                            );
                            let asize = active_g.size();
                            // Center scaled active word on its fixed base slot so neighbors never jump.
                            let ax = x + (word.base_size.x - asize.x) * 0.5;
                            let ay = wy + (word.base_size.y - asize.y) * 0.5;
                            draw_outlined_caption_word(
                                painter,
                                Pos2::new(ax, ay),
                                &word.text,
                                active_font,
                                accent,
                                outline_px,
                                true,
                                Some(active_g),
                            );
                        } else {
                            draw_outlined_caption_word(
                                painter,
                                Pos2::new(x, wy),
                                &word.text,
                                base_font.clone(),
                                Color32::WHITE,
                                outline_px,
                                true,
                                Some(word.galley),
                            );
                        }
                    } else if word.is_active {
                        let (core, punct) = split_trailing_punct(&word.text);
                        let core_w = if punct.is_empty() {
                            word.base_size.x
                        } else {
                            painter
                                .layout_no_wrap(core.to_string(), base_font.clone(), Color32::WHITE)
                                .size()
                                .x
                        };
                        let pill_rect = Rect::from_min_size(
                            Pos2::new(x - pill_pad_x, wy - pill_pad_y),
                            Vec2::new(
                                core_w + pill_pad_x * 2.0,
                                word.base_size.y + pill_pad_y * 2.0,
                            ),
                        );
                        painter.rect_filled(pill_rect, CornerRadius::same(4), pill_col);
                        draw_outlined_caption_word(
                            painter,
                            Pos2::new(x, wy),
                            &word.text,
                            base_font.clone(),
                            Color32::WHITE,
                            0.0,
                            true,
                            Some(word.galley),
                        );
                    } else {
                        draw_outlined_caption_word(
                            painter,
                            Pos2::new(x, wy),
                            &word.text,
                            base_font.clone(),
                            Color32::WHITE,
                            outline_px,
                            false,
                            Some(word.galley),
                        );
                    }
                    x += word.base_size.x + space_w;
                }
                y += line_h + line_gap;
            }
        }
    }
}

fn draw_safe_margins(painter: &egui::Painter, rect: Rect) {
    let center = rect.center();
    // Action Safe (90%)
    let action_rect = Rect::from_center_size(center, rect.size() * 0.90);
    painter.rect_stroke(
        action_rect,
        CornerRadius::ZERO,
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(250, 204, 21, 120)),
        egui::StrokeKind::Inside,
    );
    // Title Safe (80%)
    let title_rect = Rect::from_center_size(center, rect.size() * 0.80);
    painter.rect_stroke(
        title_rect,
        CornerRadius::ZERO,
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(56, 189, 248, 120)),
        egui::StrokeKind::Inside,
    );
    // Center crosshair
    let cross = 10.0;
    let cross_stroke = Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 90));
    painter.line_segment(
        [
            Pos2::new(center.x - cross, center.y),
            Pos2::new(center.x + cross, center.y),
        ],
        cross_stroke,
    );
    painter.line_segment(
        [
            Pos2::new(center.x, center.y - cross),
            Pos2::new(center.x, center.y + cross),
        ],
        cross_stroke,
    );
}

#[allow(clippy::too_many_arguments)]
fn handle_and_draw_gizmo(
    ui: &mut egui::Ui,
    painter: &egui::Painter,
    video_rect: Rect,
    project: &Project,
    playhead: Time,
    selected_clip: Option<ClipId>,
    state: &mut PreviewGizmoState,
    allow_interact: bool,
    actions: &mut Vec<AppAction>,
) {
    // Only show gizmo when the selected clip is currently visible on a video track at playhead
    let Some(clip_id) = selected_clip else {
        state.drag = None;
        return;
    };
    let active_clip: Option<&Clip> = project
        .timeline
        .active_video_layers_at(playhead)
        .into_iter()
        .find_map(|layer| match layer.source {
            ActiveVideoSource::Single { clip, .. } if clip.id == clip_id => Some(clip),
            ActiveVideoSource::Transition {
                left_clip,
                right_clip,
                ..
            } => {
                if left_clip.id == clip_id {
                    Some(left_clip)
                } else if right_clip.id == clip_id {
                    Some(right_clip)
                } else {
                    None
                }
            }
            _ => None,
        });

    let Some(clip) = active_clip else {
        state.drag = None;
        return;
    };
    let Some((trk, _)) = project.timeline.find_clip(clip_id) else {
        state.drag = None;
        return;
    };
    if trk.locked {
        state.drag = None;
        return;
    }
    let Some(asset) = project.media.get(clip.source) else {
        return;
    };
    let Some(vinfo) = &asset.video else {
        return;
    };

    let (corners, center) = compute_clip_screen_quad(
        video_rect,
        project.settings.width as f32,
        project.settings.height as f32,
        vinfo.width as f32,
        vinfo.height as f32,
        vinfo.rotation_deg,
        clip.transform,
    );

    // Top-center edge midpoint & rotation handle stem
    let top_mid = Pos2::new(
        (corners[0].x + corners[1].x) * 0.5,
        (corners[0].y + corners[1].y) * 0.5,
    );
    let mut up_dir = top_mid - center;
    let up_len = up_dir.length();
    if up_len > 1e-3 {
        up_dir /= up_len;
    } else {
        up_dir = Vec2::new(0.0, -1.0);
    }
    let rot_handle = top_mid + up_dir * 22.0;

    let enabled = ui.is_enabled() && allow_interact;
    // Interactive region covering the preview area + handle margin (skipped when a title owns pointer)
    let resp = if enabled {
        Some(ui.interact(
            video_rect.expand(26.0).intersect(painter.clip_rect()),
            ui.make_persistent_id("preview_transform_gizmo"),
            Sense::click_and_drag(),
        ))
    } else {
        None
    };
    let (primary_down, shift_down, ptr_pos) = if enabled {
        ui.input(|i| {
            (
                i.pointer.primary_down(),
                i.modifiers.shift,
                i.pointer.interact_pos().or_else(|| i.pointer.hover_pos()),
            )
        })
    } else {
        (false, false, None)
    };

    if !enabled || !primary_down {
        state.drag = None;
    }

    const HANDLE_HIT_R: f32 = 10.0;
    if enabled
        && let Some(resp_ref) = &resp
        && resp_ref.drag_started_by(PointerButton::Primary)
        && let Some(ptr) = resp_ref.interact_pointer_pos()
    {
        if (ptr - rot_handle).length() <= HANDLE_HIT_R + 2.0 {
            let start_angle = (ptr.y - center.y).atan2(ptr.x - center.x);
            let merge_key = state.alloc_merge_key();
            state.drag = Some(GizmoDrag::Rotate {
                clip_id,
                center,
                start_angle,
                orig_rot_deg: clip.transform.rotation_deg,
                merge_key,
            });
        } else if corners.iter().any(|c| (ptr - *c).length() <= HANDLE_HIT_R) {
            let d = ptr - center;
            let merge_key = state.alloc_merge_key();
            state.drag = Some(GizmoDrag::Scale {
                clip_id,
                center,
                start_dist: d.length().max(8.0),
                start_dx: d.x.abs().max(6.0),
                start_dy: d.y.abs().max(6.0),
                orig_sx: clip.transform.scale_x,
                orig_sy: clip.transform.scale_y,
                merge_key,
            });
        } else if point_in_convex_quad(ptr, &corners) {
            let merge_key = state.alloc_merge_key();
            state.drag = Some(GizmoDrag::Move {
                clip_id,
                start_ptr: ptr,
                orig_x: clip.transform.x,
                orig_y: clip.transform.y,
                merge_key,
                snap_x: None,
                snap_y: None,
            });
        }
    }

    let mut snap_guide_x: Option<f32> = None;
    let mut snap_guide_y: Option<f32> = None;

    if let Some(resp_ref) = &resp
        && resp_ref.dragged_by(PointerButton::Primary)
        && let Some(ptr) = ptr_pos
        && let Some(drag) = &mut state.drag
    {
        let mut new_tr = clip.transform;
        let mut merge_key = 0u64;
        let mut updated = false;

        match drag {
            GizmoDrag::Move {
                clip_id: cid,
                start_ptr,
                orig_x,
                orig_y,
                merge_key: mk,
                snap_x,
                snap_y,
            } if *cid == clip_id => {
                ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                let dx_ndc = (ptr.x - start_ptr.x) / (video_rect.width().max(1.0) * 0.5);
                let dy_ndc = -(ptr.y - start_ptr.y) / (video_rect.height().max(1.0) * 0.5);
                let mut nx = (*orig_x + dx_ndc).clamp(-2.0, 2.0);
                let mut ny = (*orig_y + dy_ndc).clamp(-2.0, 2.0);

                // Magnetic alignment guides to center (0.0) and half-offsets (-0.5, +0.5)
                const SNAP_NDC: f32 = 0.03;
                *snap_x = None;
                *snap_y = None;
                if !ui.input(|i| i.modifiers.alt) {
                    for target in [0.0_f32, -0.5, 0.5] {
                        if (nx - target).abs() <= SNAP_NDC {
                            nx = target;
                            *snap_x = Some(target);
                            break;
                        }
                    }
                    for target in [0.0_f32, -0.5, 0.5] {
                        if (ny - target).abs() <= SNAP_NDC {
                            ny = target;
                            *snap_y = Some(target);
                            break;
                        }
                    }
                }
                snap_guide_x = *snap_x;
                snap_guide_y = *snap_y;
                new_tr.x = nx;
                new_tr.y = ny;
                merge_key = *mk;
                updated = true;
            }
            GizmoDrag::Scale {
                clip_id: cid,
                center: c,
                start_dist,
                start_dx,
                start_dy,
                orig_sx,
                orig_sy,
                merge_key: mk,
            } if *cid == clip_id => {
                ui.ctx().set_cursor_icon(CursorIcon::ResizeNwSe);
                let d = ptr - *c;
                if shift_down {
                    // Non-uniform X/Y scale when holding Shift
                    let rx = (d.x.abs() / *start_dx).clamp(0.05, 5.0);
                    let ry = (d.y.abs() / *start_dy).clamp(0.05, 5.0);
                    new_tr.scale_x = (*orig_sx * rx).clamp(0.05, 5.0);
                    new_tr.scale_y = (*orig_sy * ry).clamp(0.05, 5.0);
                } else {
                    let ratio = (d.length() / *start_dist).clamp(0.05, 5.0);
                    new_tr.scale_x = (*orig_sx * ratio).clamp(0.05, 5.0);
                    new_tr.scale_y = (*orig_sy * ratio).clamp(0.05, 5.0);
                }
                merge_key = *mk;
                updated = true;
            }
            GizmoDrag::Rotate {
                clip_id: cid,
                center: c,
                start_angle,
                orig_rot_deg,
                merge_key: mk,
            } if *cid == clip_id => {
                ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                let cur_angle = (ptr.y - c.y).atan2(ptr.x - c.x);
                // Screen Y is down while wgpu NDC Y is up -> negate delta angle
                let delta_deg = -(cur_angle - *start_angle).to_degrees();
                let mut rot = *orig_rot_deg + delta_deg;
                if rot.is_finite() {
                    rot = (rot + 180.0).rem_euclid(360.0) - 180.0;
                } else {
                    rot = 0.0;
                }
                if shift_down {
                    rot = (rot / 15.0).round() * 15.0;
                }
                new_tr.rotation_deg = rot.clamp(-180.0, 180.0);
                merge_key = *mk;
                updated = true;
            }
            _ => {}
        }

        if updated {
            actions.push(AppAction::ExecuteCommand(Box::new(SetClipProps::new(
                clip_id,
                ClipPropsSnapshot {
                    transform: new_tr,
                    opacity: clip.opacity,
                    audio: clip.audio,
                    color_adjust: clip.color_adjust(),
                },
                Some(merge_key),
            ))));
        }
    } else if let Some(ptr) = ptr_pos
        && resp.as_ref().is_some_and(egui::Response::hovered)
    {
        if (ptr - rot_handle).length() <= HANDLE_HIT_R + 2.0 {
            ui.ctx().set_cursor_icon(CursorIcon::Grab);
        } else if corners.iter().any(|c| (ptr - *c).length() <= HANDLE_HIT_R) {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeNwSe);
        } else if point_in_convex_quad(ptr, &corners) {
            ui.ctx().set_cursor_icon(CursorIcon::Move);
        }
    }

    // Draw magnetic alignment guide lines while dragging
    let guide_stroke = Stroke::new(1.2, Color32::from_rgb(250, 204, 21));
    if let Some(sx) = snap_guide_x {
        let x = video_rect.center().x + sx * (video_rect.width() * 0.5);
        painter.line_segment(
            [
                Pos2::new(x, video_rect.top()),
                Pos2::new(x, video_rect.bottom()),
            ],
            guide_stroke,
        );
    }
    if let Some(sy) = snap_guide_y {
        let y = video_rect.center().y - sy * (video_rect.height() * 0.5);
        painter.line_segment(
            [
                Pos2::new(video_rect.left(), y),
                Pos2::new(video_rect.right(), y),
            ],
            guide_stroke,
        );
    }

    // Draw bounding quad, corner handles, pivot, and rotation stem
    let gizmo_col = Color32::from_rgb(56, 189, 248);
    for i in 0..4 {
        painter.line_segment(
            [corners[i], corners[(i + 1) % 4]],
            Stroke::new(1.5, gizmo_col),
        );
    }
    painter.line_segment([top_mid, rot_handle], Stroke::new(1.5, gizmo_col));
    painter.circle_filled(rot_handle, 5.5, Color32::from_rgb(250, 204, 21));
    painter.circle_stroke(
        rot_handle,
        5.5,
        Stroke::new(1.5, Color32::from_rgb(15, 23, 42)),
    );

    for c in corners {
        let hr = Rect::from_center_size(c, Vec2::splat(9.0));
        painter.rect_filled(hr, CornerRadius::same(2), Color32::WHITE);
        painter.rect_stroke(
            hr,
            CornerRadius::same(2),
            Stroke::new(1.5, gizmo_col),
            egui::StrokeKind::Inside,
        );
    }
    painter.circle_filled(center, 3.5, gizmo_col);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_dims_respects_quality_and_even_bounds() {
        let full = compute_preview_target_dims(1920, 1080, 1920, 1080, 1.0);
        assert_eq!(full, (1920, 1080));
        let half = compute_preview_target_dims(1920, 1080, 1920, 1080, 0.5);
        assert_eq!(half.0 % 2, 0);
        assert_eq!(half.1 % 2, 0);
        assert!(half.0 <= 1024 && half.0 >= 900);
    }
}

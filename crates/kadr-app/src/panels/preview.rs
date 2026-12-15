use super::AppAction;
use crate::i18n::Language;
use egui::{
    Color32, CornerRadius, CursorIcon, FontId, PointerButton, Pos2, Rect, Sense, Stroke, Vec2,
};
use kadr_core::{
    ActiveVideoSource, Clip, ClipId, ClipPropsSnapshot, Project, SetClipProps, Transform,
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

    pub const fn label(self) -> &'static str {
        match self {
            Self::Full => "Full",
            Self::Half => "1/2",
            Self::Quarter => "1/4",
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
}

impl PreviewGizmoState {
    pub fn clear(&mut self) {
        self.drag = None;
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
    selected_clip: Option<ClipId>,
    show_gizmos: &mut bool,
    show_safe_margins: &mut bool,
    gizmo_state: &mut PreviewGizmoState,
    active_caption: Option<&str>,
    lang: Language,
    actions: &mut Vec<AppAction>,
) -> (u32, u32) {
    let fps = project.settings.fps;
    let total_dur = project.timeline.duration();
    let seq_w = project.settings.width.max(1) as f32;
    let seq_h = project.settings.height.max(1) as f32;

    let controls_h = 44.0;
    let avail = ui.available_size();
    let video_avail = Vec2::new(avail.x.max(64.0), (avail.y - controls_h - 8.0).max(64.0));

    // Letterboxed preview area
    let aspect = seq_w / seq_h;
    let mut draw_size = Vec2::new(video_avail.x, video_avail.x / aspect);
    if draw_size.y > video_avail.y {
        draw_size = Vec2::new(video_avail.y * aspect, video_avail.y);
    }

    let ppp = ui.ctx().pixels_per_point().max(1.0);
    let target_dims = compute_preview_target_dims(
        project.settings.width,
        project.settings.height,
        (draw_size.x * ppp).ceil() as u32,
        (draw_size.y * ppp).ceil() as u32,
        quality.scale(),
    );

    let mut video_rect = Rect::NOTHING;
    egui::Frame::NONE
        .fill(Color32::from_rgb(10, 11, 14))
        .show(ui, |ui| {
            ui.set_min_size(video_avail);
            ui.allocate_ui_with_layout(
                video_avail,
                egui::Layout::centered_and_justified(egui::Direction::TopDown),
                |ui| {
                    let img_resp =
                        ui.image(egui::load::SizedTexture::new(preview_tex_id, draw_size));
                    video_rect = img_resp.rect;
                },
            );
        });

    if video_rect.is_positive() {
        let overlay_painter = ui.painter().with_clip_rect(video_rect.expand(36.0));
        if let Some(caption_text) = active_caption {
            let caption_painter = ui.painter().with_clip_rect(video_rect);
            draw_caption_overlay(&caption_painter, video_rect, caption_text);
        }
        if *show_safe_margins {
            draw_safe_margins(&overlay_painter, video_rect);
        }
        if *show_gizmos {
            handle_and_draw_gizmo(
                ui,
                &overlay_painter,
                video_rect,
                project,
                playback.playhead(),
                selected_clip,
                gizmo_state,
                actions,
            );
        } else {
            gizmo_state.drag = None;
        }
    }

    ui.add_space(4.0);
    // Transport bar
    ui.horizontal(|ui| {
        let tc = playback.playhead().format_timecode(fps);
        let dur_tc = total_dur.format_timecode(fps);
        ui.monospace(format!("{tc} / {dur_tc}"));
        ui.separator();

        if ui
            .button("|<")
            .on_hover_text(lang.t("Jump to Start", "В начало"))
            .clicked()
        {
            playback.pause();
            playback.seek(kadr_core::Time::ZERO);
        }
        if ui
            .button("<|")
            .on_hover_text(lang.t("Previous Frame (←)", "Предыдущий кадр (←)"))
            .clicked()
        {
            playback.step_frames(-1);
        }
        let is_playing = matches!(playback.state(), PlaybackState::Playing { .. });
        let play_label = if is_playing {
            lang.t("|| Pause", "|| Пауза")
        } else {
            lang.t("> Play", "> Пуск")
        };
        if ui
            .button(play_label)
            .on_hover_text(lang.t("Play / Pause (Space)", "Воспроизведение / Пауза (Space)"))
            .clicked()
        {
            playback.toggle_play();
        }
        if ui
            .button("|>")
            .on_hover_text(lang.t("Next Frame (→)", "Следующий кадр (→)"))
            .clicked()
        {
            playback.step_frames(1);
        }
        if ui
            .button(">|")
            .on_hover_text(lang.t("Jump to End", "В конец"))
            .clicked()
        {
            playback.pause();
            playback.seek(total_dur);
        }

        if let PlaybackState::Playing { rate } = playback.state()
            && (rate - 1.0).abs() > 0.01
        {
            ui.colored_label(Color32::from_rgb(56, 189, 248), format!("{rate:.1}x"));
        }

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.small(format!(
                "{}x{} @ {:.2} fps",
                project.settings.width,
                project.settings.height,
                fps.as_f64()
            ));
            egui::ComboBox::from_id_salt("preview_quality")
                .width(56.0)
                .selected_text(format!("Q: {}", quality.label()))
                .show_ui(ui, |ui| {
                    for q in [
                        PreviewQuality::Full,
                        PreviewQuality::Half,
                        PreviewQuality::Quarter,
                    ] {
                        ui.selectable_value(quality, q, q.label());
                    }
                })
                .response
                .on_hover_text(lang.t(
                    "Preview render resolution (Full / 1/2 / 1/4)",
                    "Разрешение предпросмотра (Full / 1/2 / 1/4)",
                ));

            ui.selectable_label(*show_safe_margins, lang.t("Safe", "Поля"))
                .on_hover_text(lang.t(
                    "Toggle Title (80%) & Action (90%) Safe Margins",
                    "Показать безопасные поля титров (80%) и действия (90%)",
                ))
                .clicked()
                .then(|| *show_safe_margins = !*show_safe_margins);

            ui.selectable_label(*show_gizmos, lang.t("Gizmo", "Гизмо"))
                .on_hover_text(lang.t(
                    "Toggle Interactive On-Screen Transform Gizmos",
                    "Показать интерактивные гизмо трансформации",
                ))
                .clicked()
                .then(|| *show_gizmos = !*show_gizmos);
        });
    });

    target_dims
}

fn draw_caption_overlay(painter: &egui::Painter, video_rect: Rect, text: &str) {
    let trimmed = text.trim();
    if trimmed.is_empty() || !video_rect.is_positive() {
        return;
    }
    let pad = Vec2::new(12.0, 6.0);
    let font_size = (video_rect.height() * 0.048).clamp(13.0, 26.0);
    let max_inner_w = (video_rect.width() - pad.x * 2.0).max(1.0);
    let wrap_width = (video_rect.width() * 0.85).clamp(1.0, max_inner_w);
    let galley = painter.layout(
        trimmed.to_string(),
        FontId::proportional(font_size),
        Color32::WHITE,
        wrap_width,
    );
    let box_size = galley.size() + pad * 2.0;
    let bottom_margin = (video_rect.height() * 0.06).clamp(10.0, 32.0);
    let center_x = video_rect.center().x;
    let box_bottom = (video_rect.bottom() - bottom_margin).min(video_rect.bottom());
    let half_w = (box_size.x * 0.5).min(video_rect.width() * 0.5);
    let bg_top = (box_bottom - box_size.y).max(video_rect.top() + 4.0);
    let bg_bottom = box_bottom.max(bg_top);
    let bg_rect = Rect::from_min_max(
        Pos2::new(center_x - half_w, bg_top),
        Pos2::new(center_x + half_w, bg_bottom),
    );
    painter.rect_filled(
        bg_rect,
        CornerRadius::same(6),
        Color32::from_rgba_unmultiplied(10, 12, 16, 195),
    );
    painter.galley(bg_rect.min + pad, galley, Color32::WHITE);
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
    playhead: kadr_core::Time,
    selected_clip: Option<ClipId>,
    state: &mut PreviewGizmoState,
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

    // Interactive region covering the preview area + handle margin
    let resp = ui.interact(
        video_rect.expand(26.0),
        ui.make_persistent_id("preview_transform_gizmo"),
        Sense::click_and_drag(),
    );

    let enabled = ui.is_enabled();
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
        && resp.drag_started_by(PointerButton::Primary)
        && let Some(ptr) = resp.interact_pointer_pos()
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

    if resp.dragged_by(PointerButton::Primary)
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
                // Wrap into [-180, 180]
                while rot > 180.0 {
                    rot -= 360.0;
                }
                while rot < -180.0 {
                    rot += 360.0;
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
        && resp.hovered()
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

    // Center pivot reticle
    painter.circle_stroke(center, 4.0, Stroke::new(1.2, gizmo_col));

    // Live numeric readout badge while dragging
    if let Some(drag) = &state.drag {
        let txt = match drag {
            GizmoDrag::Move { .. } => {
                format!("X: {:+.2}  Y: {:+.2}", clip.transform.x, clip.transform.y)
            }
            GizmoDrag::Scale { .. } => format!(
                "Scale: {:.0}% x {:.0}%",
                clip.transform.scale_x * 100.0,
                clip.transform.scale_y * 100.0
            ),
            GizmoDrag::Rotate { .. } => format!("Rot: {:+.1}°", clip.transform.rotation_deg),
        };
        let badge_pos = Pos2::new(video_rect.left() + 8.0, video_rect.top() + 8.0);
        let badge_r = Rect::from_min_size(badge_pos, Vec2::new(146.0, 20.0));
        painter.rect_filled(
            badge_r,
            CornerRadius::same(4),
            Color32::from_rgba_unmultiplied(12, 16, 24, 215),
        );
        painter.text(
            badge_r.center(),
            egui::Align2::CENTER_CENTER,
            txt,
            FontId::monospace(10.5),
            Color32::from_rgb(186, 230, 253),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_quad_identity_matches_video_rect() {
        let vr = Rect::from_min_size(Pos2::new(100.0, 50.0), Vec2::new(640.0, 360.0));
        let (corners, center) =
            compute_clip_screen_quad(vr, 1920.0, 1080.0, 1920.0, 1080.0, 0, Transform::default());
        assert!((center.x - vr.center().x).abs() < 1e-3);
        assert!((center.y - vr.center().y).abs() < 1e-3);
        assert!((corners[0].x - vr.left()).abs() < 1e-3);
        assert!((corners[0].y - vr.top()).abs() < 1e-3);
        assert!((corners[2].x - vr.right()).abs() < 1e-3);
        assert!((corners[2].y - vr.bottom()).abs() < 1e-3);
        assert!(point_in_convex_quad(vr.center(), &corners));
    }
}

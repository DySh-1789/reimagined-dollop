use egui::{
    Align2, Color32, CornerRadius, FontFamily, FontId, Margin, Pos2, Rect, RichText, Sense, Shadow,
    Stroke, TextStyle, Vec2,
};
use std::hash::Hash;
use std::ops::RangeInclusive;
use std::time::Duration;

// Precision Film-Table ("Оптическая лаборатория") flat matte palette.
pub const BG_CANVAS: Color32 = Color32::from_rgb(19, 20, 23); // #131417
pub const BG_PANEL: Color32 = Color32::from_rgb(27, 29, 33); // #1B1D21
pub const BG_ELEVATED: Color32 = Color32::from_rgb(34, 37, 43); // #22252B
pub const BORDER_HAIRLINE: Color32 = Color32::from_rgb(38, 41, 48); // #262930
pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(230, 232, 236); // #E6E8EC
pub const TEXT_MUTED: Color32 = Color32::from_rgb(138, 144, 158); // #8A909E

// Semantic accents.
pub const ACCENT_VERMILION: Color32 = Color32::from_rgb(232, 93, 63); // #E85D3F
pub const ACCENT_AMBER: Color32 = Color32::from_rgb(217, 155, 38); // #D99B26
pub const ACCENT_VIDEO: Color32 = Color32::from_rgb(78, 128, 184); // #4E80B8
pub const ACCENT_AUDIO: Color32 = Color32::from_rgb(62, 140, 114); // #3E8C72
pub const ACCENT_BLUE: Color32 = ACCENT_VIDEO;
pub const ACCENT_EMERALD: Color32 = ACCENT_AUDIO;
pub const ACCENT_PURPLE: Color32 = Color32::from_rgb(148, 120, 212);
pub const ACCENT_RED: Color32 = Color32::from_rgb(224, 82, 82);

/// Applies the Precision Film-Table ("Оптическая лаборатория") dark theme (`egui 0.38` compatible).
pub fn apply_kadr_theme(ctx: &egui::Context) {
    ctx.global_style_mut(|style| {
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = BG_PANEL;
        visuals.window_fill = BG_PANEL;
        visuals.extreme_bg_color = BG_CANVAS;
        visuals.faint_bg_color = BG_ELEVATED;
        visuals.window_corner_radius = CornerRadius::same(4);
        visuals.window_stroke = Stroke::new(1.0, BORDER_HAIRLINE);
        visuals.window_shadow = Shadow::NONE;
        visuals.popup_shadow = Shadow::NONE;
        visuals.override_text_color = Some(TEXT_PRIMARY);

        visuals.widgets.noninteractive.bg_fill = BG_PANEL;
        visuals.widgets.noninteractive.weak_bg_fill = BG_ELEVATED;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER_HAIRLINE);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
        visuals.widgets.noninteractive.corner_radius = CornerRadius::same(3);

        visuals.widgets.inactive.bg_fill = BG_ELEVATED;
        visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(30, 33, 39);
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER_HAIRLINE);
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
        visuals.widgets.inactive.corner_radius = CornerRadius::same(3);

        visuals.widgets.hovered.bg_fill = Color32::from_rgb(44, 48, 56);
        visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(39, 43, 50);
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(68, 74, 86));
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, Color32::WHITE);
        visuals.widgets.hovered.corner_radius = CornerRadius::same(3);

        visuals.widgets.active.bg_fill = Color32::from_rgb(52, 57, 68);
        visuals.widgets.active.weak_bg_fill = Color32::from_rgb(48, 53, 64);
        visuals.widgets.active.bg_stroke = Stroke::new(1.0, ACCENT_VIDEO);
        visuals.widgets.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);
        visuals.widgets.active.corner_radius = CornerRadius::same(3);

        visuals.widgets.open.bg_fill = Color32::from_rgb(42, 46, 54);
        visuals.widgets.open.weak_bg_fill = Color32::from_rgb(42, 46, 54);
        visuals.widgets.open.bg_stroke = Stroke::new(1.0, ACCENT_VIDEO);
        visuals.widgets.open.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
        visuals.widgets.open.corner_radius = CornerRadius::same(3);

        visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(
            ACCENT_VIDEO.r(),
            ACCENT_VIDEO.g(),
            ACCENT_VIDEO.b(),
            96,
        );
        visuals.selection.stroke = Stroke::new(1.0, ACCENT_VIDEO);

        // Strict 3-tier typographic scale: 13px headings, 12px body/controls, 11px small/timecodes.
        style.text_styles = [
            (
                TextStyle::Heading,
                FontId::new(13.0, FontFamily::Proportional),
            ),
            (TextStyle::Body, FontId::new(12.0, FontFamily::Proportional)),
            (
                TextStyle::Button,
                FontId::new(12.0, FontFamily::Proportional),
            ),
            (
                TextStyle::Small,
                FontId::new(11.0, FontFamily::Proportional),
            ),
            (
                TextStyle::Monospace,
                FontId::new(11.0, FontFamily::Monospace),
            ),
        ]
        .into();

        style.visuals = visuals;
        style.spacing.item_spacing = Vec2::new(6.0, 5.0);
        style.spacing.button_padding = Vec2::new(7.0, 3.0);
        style.spacing.window_margin = Margin::same(8);
        style.interaction.resize_grab_radius_side = 5.0;
    });
}

/// Renders a flat, hairline-separated inspector section (no nested card-inside-card boxes)
/// with an optional amber modification dot and an `R` reset button.
/// Returns `true` when the reset button (`R`) was clicked.
pub fn section_card(
    ui: &mut egui::Ui,
    title: &str,
    modified: bool,
    reset_tooltip: Option<&str>,
    add_contents: impl FnOnce(&mut egui::Ui),
) -> bool {
    let mut reset_clicked = false;
    let avail_w = ui.available_width();
    let (sep_rect, _) = ui.allocate_exact_size(Vec2::new(avail_w, 1.0), Sense::hover());
    ui.painter().hline(
        sep_rect.x_range(),
        sep_rect.center().y,
        Stroke::new(1.0, BORDER_HAIRLINE),
    );
    ui.add_space(5.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).strong().size(13.0).color(TEXT_PRIMARY));
        if modified {
            ui.label(RichText::new("●").size(8.0).color(ACCENT_AMBER));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let btn_col = if modified { TEXT_PRIMARY } else { TEXT_MUTED };
            let mut btn = ui.add_enabled(
                modified,
                egui::Button::new(RichText::new("R").size(10.5).strong().color(btn_col))
                    .frame(false)
                    .min_size(Vec2::new(18.0, 18.0)),
            );
            if let Some(tip) = reset_tooltip {
                btn = btn.on_hover_text(tip);
            }
            if btn.clicked() {
                reset_clicked = true;
            }
        });
    });
    ui.add_space(4.0);
    add_contents(ui);
    ui.add_space(6.0);
    reset_clicked
}

/// Renders a seamless, zero-gap joined segmented control bar on `BG_ELEVATED` with 1px hairlines.
/// Returns `true` when the selected value changed.
pub fn segmented_control<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    value: &mut T,
    options: &[(T, &str)],
) -> bool {
    if options.is_empty() {
        return false;
    }
    let mut changed = false;
    let total_w = ui.available_width().max(options.len() as f32 * 36.0);
    let height = 24.0;
    let (outer_rect, _) = ui.allocate_exact_size(Vec2::new(total_w, height), Sense::hover());

    let painter = ui.painter();
    painter.rect_filled(outer_rect, CornerRadius::same(3), BG_ELEVATED);

    let seg_w = outer_rect.width() / options.len() as f32;
    for (idx, &(opt_val, label)) in options.iter().enumerate() {
        let x0 = outer_rect.left() + idx as f32 * seg_w;
        let x1 = if idx + 1 == options.len() {
            outer_rect.right()
        } else {
            x0 + seg_w
        };
        let seg_rect = Rect::from_min_max(
            Pos2::new(x0, outer_rect.top()),
            Pos2::new(x1, outer_rect.bottom()),
        );
        let resp = ui.interact(
            seg_rect,
            ui.make_persistent_id(("kadr_seg", idx, label)),
            Sense::click(),
        );
        let is_active = *value == opt_val;
        if is_active {
            ui.painter().rect_filled(
                seg_rect.shrink(1.0),
                CornerRadius::same(2),
                Color32::from_rgb(46, 50, 59),
            );
            ui.painter().hline(
                (seg_rect.left() + 2.0)..=(seg_rect.right() - 2.0),
                seg_rect.bottom() - 1.5,
                Stroke::new(2.0, ACCENT_VERMILION),
            );
        } else if resp.hovered() {
            ui.painter().rect_filled(
                seg_rect.shrink(1.0),
                CornerRadius::same(2),
                Color32::from_rgb(40, 44, 52),
            );
        }
        if idx > 0 {
            ui.painter().vline(
                x0,
                (outer_rect.top() + 3.0)..=(outer_rect.bottom() - 3.0),
                Stroke::new(1.0, BORDER_HAIRLINE),
            );
        }
        let text_col = if is_active {
            TEXT_PRIMARY
        } else if resp.hovered() {
            Color32::from_rgb(206, 210, 220)
        } else {
            TEXT_MUTED
        };
        ui.painter().text(
            seg_rect.center(),
            Align2::CENTER_CENTER,
            label,
            FontId::new(11.5, FontFamily::Proportional),
            text_col,
        );
        if resp.clicked() && !is_active {
            *value = opt_val;
            changed = true;
        }
    }

    ui.painter().rect_stroke(
        outer_rect,
        CornerRadius::same(3),
        Stroke::new(1.0, BORDER_HAIRLINE),
        egui::StrokeKind::Inside,
    );
    changed
}

/// Result returned by [`tactile_scrubber`].
#[derive(Copy, Clone, Debug, Default)]
pub struct TactileScrubberResponse {
    pub changed: bool,
    pub alt_clicked: bool,
}

/// Hardware-inspired flat tactile scrubber strip replacing round egui sliders:
/// - Vertical scale ticks and subtle fill bar on `BG_ELEVATED`
/// - Horizontal drag adjusts value (`Shift` = 0.1x precision)
/// - Click on right numeric readout opens inline keyboard input
/// - Double-click resets to `default_val`
/// - `Alt+click` signals keyframe toggle via `alt_clicked`
#[allow(clippy::too_many_arguments)]
pub fn tactile_scrubber(
    ui: &mut egui::Ui,
    id_salt: impl Hash + std::fmt::Debug,
    label: &str,
    value: &mut f32,
    range: RangeInclusive<f32>,
    default_val: f32,
    decimals: usize,
    suffix: &str,
) -> TactileScrubberResponse {
    let min_v = *range.start();
    let max_v = *range.end();
    let span = (max_v - min_v).max(1e-6);
    let mut out = TactileScrubberResponse::default();

    let id = ui.make_persistent_id(("tactile_scrubber", id_salt));
    let edit_flag_id = id.with("editing");
    let edit_buf_id = id.with("buf");
    let edit_focus_id = id.with("focus");

    let mut is_editing: bool = ui.ctx().data(|d| d.get_temp(edit_flag_id)).unwrap_or(false);

    let avail_w = ui.available_width().max(120.0);
    let row_h = 22.0;
    let label_w = (avail_w * 0.34).clamp(64.0, 118.0);
    let val_w = 56.0_f32.min((avail_w - label_w - 40.0).max(40.0));
    let track_w = (avail_w - label_w - val_w - 8.0).max(36.0);

    let (row_rect, _) = ui.allocate_exact_size(Vec2::new(avail_w, row_h), Sense::hover());
    let label_rect = Rect::from_min_size(row_rect.min, Vec2::new(label_w, row_h));
    let track_rect = Rect::from_min_size(
        Pos2::new(label_rect.right() + 4.0, row_rect.top() + 1.0),
        Vec2::new(track_w, row_h - 2.0),
    );
    let val_rect = Rect::from_min_size(
        Pos2::new(track_rect.right() + 4.0, row_rect.top()),
        Vec2::new(val_w, row_h),
    );

    // Label interaction: double-click resets to default; Alt+click toggles keyframe.
    let label_resp = ui.interact(label_rect, id.with("lbl"), Sense::click());
    let modified = (*value - default_val).abs() > 1e-4;
    let label_col = if label_resp.hovered() {
        TEXT_PRIMARY
    } else if modified {
        Color32::from_rgb(206, 210, 218)
    } else {
        TEXT_MUTED
    };
    let label_painter = ui.painter().with_clip_rect(label_rect);
    label_painter.text(
        Pos2::new(label_rect.left(), label_rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::new(11.5, FontFamily::Proportional),
        label_col,
    );
    if label_resp.double_clicked() && (*value - default_val).abs() > 1e-6 {
        *value = default_val.clamp(min_v, max_v);
        out.changed = true;
    } else if label_resp.clicked() && ui.input(|i| i.modifiers.alt) {
        out.alt_clicked = true;
    }

    // Track interaction & painting
    let track_resp = ui.interact(track_rect, id.with("trk"), Sense::click_and_drag());
    if track_resp.hovered() || track_resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    if track_resp.double_clicked() && (*value - default_val).abs() > 1e-6 {
        *value = default_val.clamp(min_v, max_v);
        out.changed = true;
    } else if track_resp.clicked() && ui.input(|i| i.modifiers.alt) {
        out.alt_clicked = true;
    } else if track_resp.dragged() {
        let dx = ui.input(|i| i.pointer.delta().x);
        if dx.abs() > 0.0 {
            let fine = if ui.input(|i| i.modifiers.shift) {
                0.1
            } else {
                1.0
            };
            let delta = (dx / track_rect.width().max(1.0)) * span * fine;
            let next = (*value + delta).clamp(min_v, max_v);
            if (next - *value).abs() > 1e-6 {
                *value = next;
                out.changed = true;
            }
        }
    } else if track_resp.clicked()
        && !ui.input(|i| i.modifiers.alt)
        && let Some(pos) = track_resp.interact_pointer_pos()
    {
        let frac = ((pos.x - track_rect.left()) / track_rect.width().max(1.0)).clamp(0.0, 1.0);
        let next = (min_v + frac * span).clamp(min_v, max_v);
        if (next - *value).abs() > 1e-6 {
            *value = next;
            out.changed = true;
        }
    }

    let p = ui.painter();
    p.rect_filled(track_rect, CornerRadius::same(2), BG_ELEVATED);

    // Subtle vertical scale ticks (9 steps across track)
    let tick_col = Color32::from_rgb(56, 61, 72);
    for i in 1..8 {
        let tx = track_rect.left() + (i as f32 / 8.0) * track_rect.width();
        let half_h = if i == 4 { 4.5 } else { 2.5 };
        p.line_segment(
            [
                Pos2::new(tx, track_rect.center().y - half_h),
                Pos2::new(tx, track_rect.center().y + half_h),
            ],
            Stroke::new(1.0, tick_col),
        );
    }

    let cur_frac = ((*value - min_v) / span).clamp(0.0, 1.0);
    let def_frac = ((default_val - min_v) / span).clamp(0.0, 1.0);
    let x_cur = track_rect.left() + cur_frac * track_rect.width();
    let x_anchor = if min_v < 0.0 && max_v > 0.0 {
        track_rect.left() + def_frac * track_rect.width()
    } else {
        track_rect.left()
    };
    let fill_l = x_cur.min(x_anchor);
    let fill_r = x_cur.max(x_anchor);
    if fill_r - fill_l >= 1.0 {
        let fill_col = if track_resp.dragged() {
            Color32::from_rgba_unmultiplied(
                ACCENT_VERMILION.r(),
                ACCENT_VERMILION.g(),
                ACCENT_VERMILION.b(),
                75,
            )
        } else {
            Color32::from_rgba_unmultiplied(
                ACCENT_VIDEO.r(),
                ACCENT_VIDEO.g(),
                ACCENT_VIDEO.b(),
                70,
            )
        };
        p.rect_filled(
            Rect::from_min_max(
                Pos2::new(fill_l, track_rect.top() + 2.0),
                Pos2::new(fill_r, track_rect.bottom() - 2.0),
            ),
            CornerRadius::same(1),
            fill_col,
        );
    }

    // Precision thumb needle
    let needle_col = if track_resp.dragged() {
        ACCENT_VERMILION
    } else if track_resp.hovered() {
        Color32::WHITE
    } else {
        Color32::from_rgb(198, 204, 216)
    };
    p.rect_filled(
        Rect::from_center_size(
            Pos2::new(
                x_cur.clamp(track_rect.left() + 2.0, track_rect.right() - 2.0),
                track_rect.center().y,
            ),
            Vec2::new(3.0, track_rect.height() - 4.0),
        ),
        CornerRadius::same(1),
        needle_col,
    );
    p.rect_stroke(
        track_rect,
        CornerRadius::same(2),
        Stroke::new(
            1.0,
            if track_resp.dragged() {
                ACCENT_VERMILION
            } else if track_resp.hovered() {
                Color32::from_rgb(70, 76, 90)
            } else {
                BORDER_HAIRLINE
            },
        ),
        egui::StrokeKind::Inside,
    );

    // Right numeric value: click to type directly, Enter commits, Esc cancels.
    if is_editing {
        let mut buf: String = ui
            .ctx()
            .data(|d| d.get_temp(edit_buf_id))
            .unwrap_or_else(|| format!("{:.*}", decimals, *value));
        let needs_focus: bool = ui
            .ctx()
            .data(|d| d.get_temp(edit_focus_id))
            .unwrap_or(false);
        let mut done_edit = false;
        let mut commit_edit = false;
        ui.scope_builder(egui::UiBuilder::new().max_rect(val_rect), |ui| {
            let te = ui.add_sized(
                val_rect.size(),
                egui::TextEdit::singleline(&mut buf)
                    .font(FontId::new(11.0, FontFamily::Monospace))
                    .align(egui::Align2::RIGHT_CENTER),
            );
            if needs_focus {
                te.request_focus();
                ui.ctx().data_mut(|d| d.insert_temp(edit_focus_id, false));
            }
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                done_edit = true;
            } else if ui.input(|i| i.key_pressed(egui::Key::Enter)) || te.lost_focus() {
                commit_edit = true;
                done_edit = true;
            }
        });
        if commit_edit
            && let Ok(parsed) = buf
                .trim()
                .trim_end_matches(suffix.trim())
                .trim()
                .replace(',', ".")
                .parse::<f32>()
            && parsed.is_finite()
        {
            let clamped = parsed.clamp(min_v, max_v);
            if (clamped - *value).abs() > 1e-6 {
                *value = clamped;
                out.changed = true;
            }
        }
        if done_edit {
            is_editing = false;
            ui.ctx().data_mut(|d| {
                d.insert_temp(edit_flag_id, false);
                d.remove::<String>(edit_buf_id);
            });
        } else {
            ui.ctx().data_mut(|d| d.insert_temp(edit_buf_id, buf));
        }
    } else {
        let val_resp = ui.interact(val_rect, id.with("val"), Sense::click());
        let formatted = format!("{:.*}{}", decimals, *value, suffix);
        let vcol = if val_resp.hovered() {
            Color32::WHITE
        } else if modified {
            TEXT_PRIMARY
        } else {
            TEXT_MUTED
        };
        ui.painter().text(
            Pos2::new(val_rect.right(), val_rect.center().y),
            Align2::RIGHT_CENTER,
            formatted,
            FontId::new(11.0, FontFamily::Monospace),
            vcol,
        );
        if val_resp.clicked() {
            is_editing = true;
            let init = format!("{:.*}", decimals, *value);
            ui.ctx().data_mut(|d| {
                d.insert_temp(edit_flag_id, true);
                d.insert_temp(edit_buf_id, init);
                d.insert_temp(edit_focus_id, true);
            });
        }
    }
    let _ = is_editing;
    out
}

/// Renders a compact pill toggle button with a semantic active color.
pub fn pill_toggle(
    ui: &mut egui::Ui,
    label: &str,
    active: bool,
    active_color: Color32,
) -> egui::Response {
    let (fill, stroke, text_col) = if active {
        let tint = Color32::from_rgba_unmultiplied(
            active_color.r(),
            active_color.g(),
            active_color.b(),
            44,
        );
        (tint, Stroke::new(1.0, active_color), Color32::WHITE)
    } else {
        (BG_ELEVATED, Stroke::new(1.0, BORDER_HAIRLINE), TEXT_MUTED)
    };
    let btn = egui::Button::new(RichText::new(label).size(11.0).color(text_col))
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(3))
        .min_size(Vec2::new(0.0, 22.0));
    ui.add(btn)
}

/// Renders a non-blocking status toast in the bottom-right corner for 2.5 seconds with smooth fade-out.
pub fn draw_toast_overlay(ctx: &egui::Context, message: &str, age_secs: f32) {
    const TOTAL_SECS: f32 = 2.5;
    const FADE_START: f32 = 1.8;
    if age_secs >= TOTAL_SECS || message.is_empty() {
        return;
    }
    let alpha_frac = if age_secs <= FADE_START {
        1.0
    } else {
        ((TOTAL_SECS - age_secs) / (TOTAL_SECS - FADE_START)).clamp(0.0, 1.0)
    };
    let bg_alpha = (240.0 * alpha_frac).round() as u8;
    let border_alpha = (255.0 * alpha_frac).round() as u8;
    let text_alpha = (255.0 * alpha_frac).round() as u8;

    let bg = Color32::from_rgba_unmultiplied(
        BG_ELEVATED.r(),
        BG_ELEVATED.g(),
        BG_ELEVATED.b(),
        bg_alpha,
    );
    let border = Color32::from_rgba_unmultiplied(
        BORDER_HAIRLINE.r(),
        BORDER_HAIRLINE.g(),
        BORDER_HAIRLINE.b(),
        border_alpha,
    );
    let dot_col = Color32::from_rgba_unmultiplied(
        ACCENT_AMBER.r(),
        ACCENT_AMBER.g(),
        ACCENT_AMBER.b(),
        text_alpha,
    );
    let text_col = Color32::from_rgba_unmultiplied(
        TEXT_PRIMARY.r(),
        TEXT_PRIMARY.g(),
        TEXT_PRIMARY.b(),
        text_alpha,
    );

    egui::Area::new(egui::Id::unique("kadr_toast_overlay"))
        .order(egui::Order::Foreground)
        .interactable(false)
        .anchor(Align2::RIGHT_BOTTOM, Vec2::new(-16.0, -16.0))
        .show(ctx, |ui| {
            egui::Frame::NONE
                .fill(bg)
                .stroke(Stroke::new(1.0, border))
                .corner_radius(CornerRadius::same(3))
                .inner_margin(Margin::symmetric(12, 7))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("●").size(8.0).color(dot_col));
                        ui.label(RichText::new(message).size(12.0).color(text_col));
                    });
                });
        });

    if age_secs >= FADE_START {
        ctx.request_repaint_after(Duration::from_millis(33));
    } else {
        ctx.request_repaint_after(Duration::from_secs_f32((FADE_START - age_secs).max(0.016)));
    }
}

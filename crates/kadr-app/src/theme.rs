use egui::{Align2, Color32, CornerRadius, Margin, RichText, Stroke, Vec2};
use std::time::Duration;

// Neutral dark-gray studio palette (DaVinci Resolve x Linear) for color-accurate grading.
pub const BG_CANVAS: Color32 = Color32::from_rgb(16, 17, 20); // #101114
pub const BG_PANEL: Color32 = Color32::from_rgb(24, 26, 31); // #181A1F
pub const BG_CARD: Color32 = Color32::from_rgb(32, 35, 42); // #20232A
pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(44, 48, 58); // #2C303A
pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(230, 232, 238); // #E6E8EE
pub const TEXT_MUTED: Color32 = Color32::from_rgb(141, 148, 165); // #8D94A5

// Semantic accents.
pub const ACCENT_BLUE: Color32 = Color32::from_rgb(59, 130, 246); // #3B82F6
pub const ACCENT_AMBER: Color32 = Color32::from_rgb(245, 158, 11); // #F59E0B
pub const ACCENT_EMERALD: Color32 = Color32::from_rgb(16, 185, 129); // #10B981
pub const ACCENT_PURPLE: Color32 = Color32::from_rgb(168, 85, 247); // #A855F7
pub const ACCENT_RED: Color32 = Color32::from_rgb(239, 68, 68); // #EF4444

/// Applies the unified Kadr v0.8.3 dark theme (`egui 0.38.0` compatible).
pub fn apply_kadr_theme(ctx: &egui::Context) {
    ctx.global_style_mut(|style| {
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = BG_PANEL;
        visuals.window_fill = BG_PANEL;
        visuals.extreme_bg_color = BG_CANVAS;
        visuals.faint_bg_color = BG_CARD;
        visuals.window_corner_radius = CornerRadius::same(6);
        visuals.window_stroke = Stroke::new(1.0, BORDER_SUBTLE);
        visuals.override_text_color = Some(TEXT_PRIMARY);

        visuals.widgets.noninteractive.bg_fill = BG_CARD;
        visuals.widgets.noninteractive.weak_bg_fill = BG_CARD;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
        visuals.widgets.noninteractive.corner_radius = CornerRadius::same(4);

        visuals.widgets.inactive.bg_fill = BG_CARD;
        visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(28, 31, 38);
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
        visuals.widgets.inactive.corner_radius = CornerRadius::same(4);

        visuals.widgets.hovered.bg_fill = Color32::from_rgb(42, 46, 56);
        visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(38, 42, 52);
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(72, 79, 96));
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, Color32::WHITE);
        visuals.widgets.hovered.corner_radius = CornerRadius::same(4);

        visuals.widgets.active.bg_fill = ACCENT_BLUE;
        visuals.widgets.active.weak_bg_fill = ACCENT_BLUE;
        visuals.widgets.active.bg_stroke = Stroke::new(1.0, ACCENT_BLUE);
        visuals.widgets.active.fg_stroke = Stroke::new(1.0, Color32::WHITE);
        visuals.widgets.active.corner_radius = CornerRadius::same(4);

        visuals.widgets.open.bg_fill = Color32::from_rgb(38, 42, 52);
        visuals.widgets.open.weak_bg_fill = Color32::from_rgb(38, 42, 52);
        visuals.widgets.open.bg_stroke = Stroke::new(1.0, ACCENT_BLUE);
        visuals.widgets.open.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
        visuals.widgets.open.corner_radius = CornerRadius::same(4);

        visuals.selection.bg_fill = Color32::from_rgb(37, 99, 235);
        visuals.selection.stroke = Stroke::new(1.0, ACCENT_BLUE);

        style.visuals = visuals;
        style.spacing.item_spacing = Vec2::new(8.0, 6.0);
        style.spacing.button_padding = Vec2::new(8.0, 4.0);
        style.spacing.window_margin = Margin::same(10);
        style.interaction.resize_grab_radius_side = 6.0;
    });
}

/// Renders a clean inspector section card with an optional amber modification dot and an `R` reset button.
/// Returns `true` when the card's reset button (`R`) was clicked.
pub fn section_card(
    ui: &mut egui::Ui,
    title: &str,
    modified: bool,
    reset_tooltip: Option<&str>,
    add_contents: impl FnOnce(&mut egui::Ui),
) -> bool {
    let mut reset_clicked = false;
    egui::Frame::NONE
        .fill(BG_CARD)
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).strong().size(12.0).color(TEXT_PRIMARY));
                if modified {
                    ui.label(RichText::new("●").size(8.5).color(ACCENT_AMBER));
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
        });
    ui.add_space(6.0);
    reset_clicked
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
            48,
        );
        (tint, Stroke::new(1.0, active_color), Color32::WHITE)
    } else {
        (BG_CARD, Stroke::new(1.0, BORDER_SUBTLE), TEXT_MUTED)
    };
    let btn = egui::Button::new(RichText::new(label).size(11.0).color(text_col))
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(10))
        .min_size(Vec2::new(0.0, 22.0));
    ui.add(btn)
}

/// Renders a compact segmented tab button for the top workspace bar and inspector tabs.
pub fn tab_button(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let (fill, stroke, text) = if active {
        (
            Color32::from_rgb(38, 45, 60),
            Stroke::new(1.0, ACCENT_BLUE),
            RichText::new(label).size(11.5).strong().color(TEXT_PRIMARY),
        )
    } else {
        (
            Color32::TRANSPARENT,
            Stroke::NONE,
            RichText::new(label).size(11.5).color(TEXT_MUTED),
        )
    };
    let btn = egui::Button::new(text)
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(4))
        .min_size(Vec2::new(0.0, 24.0));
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
    let bg_alpha = (235.0 * alpha_frac).round() as u8;
    let border_alpha = (255.0 * alpha_frac).round() as u8;
    let text_alpha = (255.0 * alpha_frac).round() as u8;

    let bg = Color32::from_rgba_unmultiplied(BG_CARD.r(), BG_CARD.g(), BG_CARD.b(), bg_alpha);
    let border = Color32::from_rgba_unmultiplied(
        BORDER_SUBTLE.r(),
        BORDER_SUBTLE.g(),
        BORDER_SUBTLE.b(),
        border_alpha,
    );
    let dot_col = Color32::from_rgba_unmultiplied(
        ACCENT_BLUE.r(),
        ACCENT_BLUE.g(),
        ACCENT_BLUE.b(),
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
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(12, 7))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("●").size(8.5).color(dot_col));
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

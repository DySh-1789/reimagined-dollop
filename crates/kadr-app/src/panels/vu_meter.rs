use crate::i18n::Language;
use egui::{Color32, CornerRadius, FontId, Pos2, Rect, Sense, Stroke, Vec2};
use kadr_audio::{AudioMeterState, METER_MIN_DB, MeterSnapshot, linear_to_dbfs};

/// Maps dBFS in `[METER_MIN_DB, 0.0]` to normalized `[0.0, 1.0]` meter height using a
/// studio-style piecewise-perceptual curve (more resolution near `0..-18 dBFS`).
pub fn db_to_meter_norm(db: f32) -> f32 {
    if !db.is_finite() {
        return 0.0;
    }
    let clamped = db.clamp(METER_MIN_DB, 0.0);
    // Slightly expanded upper range so -12..0 dBFS is clearly readable.
    let lin = (clamped - METER_MIN_DB) / (0.0 - METER_MIN_DB);
    lin.powf(1.35).clamp(0.0, 1.0)
}

/// Renders a vertical stereo VU / Peak audio meter with dB scale and clickable clip LED reset.
pub fn show(ui: &mut egui::Ui, meter: &AudioMeterState, wide: bool, lang: Language) {
    let snap: MeterSnapshot = meter.snapshot();
    let total_w = ui
        .available_width()
        .min(if wide { 82.0 } else { 46.0 })
        .max(32.0);
    let avail_h = ui.available_height().max(90.0);

    ui.vertical(|ui| {
        ui.set_width(total_w);

        // Top CLIP indicator (click to reset clip latch and peak-hold)
        let any_clip = snap.clipped_l || snap.clipped_r;
        let clip_bg = if any_clip {
            Color32::from_rgb(220, 38, 38)
        } else {
            Color32::from_rgb(36, 40, 48)
        };
        let clip_fg = if any_clip {
            Color32::WHITE
        } else {
            Color32::from_rgb(120, 128, 144)
        };
        let (clip_rect, clip_resp) =
            ui.allocate_exact_size(Vec2::new(total_w - 4.0, 16.0), Sense::click());
        ui.painter()
            .rect_filled(clip_rect, CornerRadius::same(3), clip_bg);
        ui.painter().text(
            clip_rect.center(),
            egui::Align2::CENTER_CENTER,
            "CLIP",
            FontId::monospace(9.5),
            clip_fg,
        );
        if clip_resp
            .on_hover_text(lang.t(
                "0 dBFS clip indicator — click to reset peaks",
                "Индикатор клиппинга 0 dBFS — нажмите для сброса",
            ))
            .clicked()
        {
            meter.reset_clip();
        }

        ui.add_space(3.0);

        let bar_h = (avail_h - 46.0).max(52.0);
        let (meter_rect, _) =
            ui.allocate_exact_size(Vec2::new(total_w - 4.0, bar_h), Sense::hover());
        let painter = ui.painter();
        painter.rect_filled(
            meter_rect,
            CornerRadius::same(3),
            Color32::from_rgb(12, 14, 18),
        );
        painter.rect_stroke(
            meter_rect,
            CornerRadius::same(3),
            Stroke::new(1.0, Color32::from_rgb(44, 50, 62)),
            egui::StrokeKind::Inside,
        );

        let scale_w = if wide { 24.0 } else { 0.0 };
        let bars_left = meter_rect.left() + 4.0;
        let bars_right = meter_rect.right() - 4.0 - scale_w;
        let gap = 3.0;
        let ch_w = ((bars_right - bars_left - gap) * 0.5).max(5.0);
        let top_pad = 3.0;
        let bot_pad = 3.0;
        let inner_top = meter_rect.top() + top_pad;
        let inner_bot = meter_rect.bottom() - bot_pad;
        let inner_h = (inner_bot - inner_top).max(1.0);

        let left_bar = Rect::from_min_max(
            Pos2::new(bars_left, inner_top),
            Pos2::new(bars_left + ch_w, inner_bot),
        );
        let right_bar = Rect::from_min_max(
            Pos2::new(bars_left + ch_w + gap, inner_top),
            Pos2::new(bars_left + ch_w * 2.0 + gap, inner_bot),
        );

        draw_channel_bar(painter, left_bar, snap.peak_l, snap.rms_l, snap.hold_l);
        draw_channel_bar(painter, right_bar, snap.peak_r, snap.rms_r, snap.hold_r);

        // dB tick marks (and labels in wide mode)
        for (db, label) in [
            (0.0_f32, "0"),
            (-6.0, "-6"),
            (-12.0, "-12"),
            (-24.0, "-24"),
            (-48.0, "-48"),
        ] {
            let norm = db_to_meter_norm(db);
            let y = inner_bot - norm * inner_h;
            let tick_col = if db >= -0.1 {
                Color32::from_rgb(248, 113, 113)
            } else if db >= -6.1 {
                Color32::from_rgb(250, 204, 21)
            } else {
                Color32::from_rgb(100, 110, 128)
            };
            painter.line_segment(
                [Pos2::new(bars_left, y), Pos2::new(bars_right, y)],
                Stroke::new(0.6, Color32::from_rgba_unmultiplied(150, 160, 180, 45)),
            );
            if wide {
                painter.text(
                    Pos2::new(meter_rect.right() - 3.0, y),
                    egui::Align2::RIGHT_CENTER,
                    label,
                    FontId::monospace(8.5),
                    tick_col,
                );
            }
        }

        ui.add_space(2.0);
        let max_db = linear_to_dbfs(snap.peak_l.max(snap.peak_r));
        let readout = if max_db <= METER_MIN_DB + 0.5 {
            "-∞".to_string()
        } else {
            format!("{max_db:+.1}")
        };
        ui.centered_and_justified(|ui| {
            ui.label(
                egui::RichText::new(readout)
                    .monospace()
                    .size(9.5)
                    .color(if any_clip {
                        Color32::from_rgb(248, 113, 113)
                    } else {
                        Color32::from_rgb(176, 184, 200)
                    }),
            );
        });
    });
}

fn draw_channel_bar(
    painter: &egui::Painter,
    rect: Rect,
    peak_lin: f32,
    rms_lin: f32,
    hold_lin: f32,
) {
    // Dark recessed trough
    painter.rect_filled(rect, CornerRadius::same(1), Color32::from_rgb(20, 23, 30));

    let peak_norm = db_to_meter_norm(linear_to_dbfs(peak_lin));
    let rms_norm = db_to_meter_norm(linear_to_dbfs(rms_lin));
    let hold_norm = db_to_meter_norm(linear_to_dbfs(hold_lin));

    let h = rect.height();
    let y_yellow = db_to_meter_norm(-12.0);
    let y_red = db_to_meter_norm(-3.0);

    // Draw segmented green -> yellow -> red peak fill
    let draw_band = |lo: f32, hi: f32, color: Color32| {
        let clamped_hi = hi.min(peak_norm);
        if clamped_hi > lo {
            let y1 = rect.bottom() - lo * h;
            let y0 = rect.bottom() - clamped_hi * h;
            painter.rect_filled(
                Rect::from_min_max(Pos2::new(rect.left(), y0), Pos2::new(rect.right(), y1)),
                CornerRadius::ZERO,
                color,
            );
        }
    };

    draw_band(0.0, y_yellow, Color32::from_rgb(34, 197, 94));
    draw_band(y_yellow, y_red, Color32::from_rgb(250, 204, 21));
    draw_band(y_red, 1.0, Color32::from_rgb(239, 68, 68));

    // Brighter RMS core bar
    if rms_norm > 0.01 {
        let rms_y = rect.bottom() - rms_norm * h;
        let inset = (rect.width() * 0.25).min(2.0);
        painter.rect_filled(
            Rect::from_min_max(
                Pos2::new(rect.left() + inset, rms_y),
                Pos2::new(rect.right() - inset, rect.bottom()),
            ),
            CornerRadius::ZERO,
            Color32::from_rgba_unmultiplied(255, 255, 255, 65),
        );
    }

    // Peak-hold horizontal tick
    if hold_norm > 0.01 {
        let hy = (rect.bottom() - hold_norm * h).clamp(rect.top() + 1.0, rect.bottom() - 1.0);
        let hold_col = if hold_norm >= y_red {
            Color32::from_rgb(254, 202, 202)
        } else if hold_norm >= y_yellow {
            Color32::from_rgb(254, 240, 138)
        } else {
            Color32::from_rgb(187, 247, 208)
        };
        painter.line_segment(
            [Pos2::new(rect.left(), hy), Pos2::new(rect.right(), hy)],
            Stroke::new(2.0, hold_col),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meter_curve_is_monotonic_and_bounded() {
        assert_eq!(db_to_meter_norm(-80.0), 0.0);
        assert_eq!(db_to_meter_norm(0.0), 1.0);
        assert_eq!(db_to_meter_norm(3.0), 1.0);
        assert!(db_to_meter_norm(-6.0) > db_to_meter_norm(-12.0));
        assert!(db_to_meter_norm(-12.0) > db_to_meter_norm(-24.0));
    }
}

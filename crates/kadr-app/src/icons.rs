use egui::{
    Color32, CornerRadius, InnerResponse, Painter, Pos2, Rect, RichText, Shape, Stroke, Ui, Vec2,
    containers::menu::MenuButton,
};
use std::f32::consts::TAU;

/// Filled small triangle pointing right (`▸`).
pub fn draw_chevron_right(painter: &Painter, center: Pos2, size: f32, color: Color32) {
    let r = size * 0.5;
    let pts = vec![
        Pos2::new(center.x - r * 0.65, center.y - r * 0.85),
        Pos2::new(center.x + r * 0.75, center.y),
        Pos2::new(center.x - r * 0.65, center.y + r * 0.85),
    ];
    painter.add(Shape::convex_polygon(pts, color, Stroke::NONE));
}

/// Filled small triangle pointing down (`▾`).
pub fn draw_chevron_down(painter: &Painter, center: Pos2, size: f32, color: Color32) {
    let r = size * 0.5;
    let pts = vec![
        Pos2::new(center.x - r * 0.85, center.y - r * 0.45),
        Pos2::new(center.x + r * 0.85, center.y - r * 0.45),
        Pos2::new(center.x, center.y + r * 0.6),
    ];
    painter.add(Shape::convex_polygon(pts, color, Stroke::NONE));
}

/// Two opposing horizontal arrows (`⇄`) for Find & Replace toggle.
pub fn draw_swap_horizontal(painter: &Painter, center: Pos2, size: f32, color: Color32) {
    let r = size * 0.5;
    let s = Stroke::new((size * 0.11).clamp(1.0, 1.5), color);
    let y_top = center.y - r * 0.42;
    let y_bot = center.y + r * 0.42;
    let x_l = center.x - r * 0.88;
    let x_r = center.x + r * 0.88;
    let head = r * 0.42;

    // Top arrow pointing right
    painter.line_segment([Pos2::new(x_l, y_top), Pos2::new(x_r, y_top)], s);
    painter.line_segment(
        [
            Pos2::new(x_r - head, y_top - head * 0.75),
            Pos2::new(x_r, y_top),
        ],
        s,
    );
    painter.line_segment(
        [
            Pos2::new(x_r - head, y_top + head * 0.75),
            Pos2::new(x_r, y_top),
        ],
        s,
    );

    // Bottom arrow pointing left
    painter.line_segment([Pos2::new(x_l, y_bot), Pos2::new(x_r, y_bot)], s);
    painter.line_segment(
        [
            Pos2::new(x_l + head, y_bot - head * 0.75),
            Pos2::new(x_l, y_bot),
        ],
        s,
    );
    painter.line_segment(
        [
            Pos2::new(x_l + head, y_bot + head * 0.75),
            Pos2::new(x_l, y_bot),
        ],
        s,
    );
}

/// Circle with centered plus (`⊕`) for merging subtitle cues.
pub fn draw_merge_plus(painter: &Painter, center: Pos2, size: f32, color: Color32) {
    let r = size * 0.44;
    let s = Stroke::new((size * 0.11).clamp(1.0, 1.4), color);
    painter.circle_stroke(center, r, s);
    let arm = r * 0.52;
    painter.line_segment(
        [
            Pos2::new(center.x - arm, center.y),
            Pos2::new(center.x + arm, center.y),
        ],
        s,
    );
    painter.line_segment(
        [
            Pos2::new(center.x, center.y - arm),
            Pos2::new(center.x, center.y + arm),
        ],
        s,
    );
}

/// Vector scissors (`✂`) for splitting subtitle cues at playhead.
pub fn draw_scissors(painter: &Painter, center: Pos2, size: f32, color: Color32) {
    let r = size * 0.5;
    let s = Stroke::new((size * 0.11).clamp(1.0, 1.4), color);
    let handle_r = r * 0.3;
    let top_h = Pos2::new(center.x - r * 0.52, center.y - r * 0.46);
    let bot_h = Pos2::new(center.x - r * 0.52, center.y + r * 0.46);
    painter.circle_stroke(top_h, handle_r, s);
    painter.circle_stroke(bot_h, handle_r, s);

    // Crossing blades extending to the right
    painter.line_segment(
        [
            Pos2::new(top_h.x + handle_r * 0.75, top_h.y + handle_r * 0.35),
            Pos2::new(center.x + r * 0.9, center.y + r * 0.52),
        ],
        s,
    );
    painter.line_segment(
        [
            Pos2::new(bot_h.x + handle_r * 0.75, bot_h.y - handle_r * 0.35),
            Pos2::new(center.x + r * 0.9, center.y - r * 0.52),
        ],
        s,
    );
}

/// Vector speaker icon with sound waves (unmuted) or crisp X slash (muted).
pub fn draw_speaker(painter: &Painter, center: Pos2, size: f32, muted: bool, color: Color32) {
    let r = size * 0.5;
    let x_shift = -r * 0.12;
    let cx = center.x + x_shift;
    let cy = center.y;

    // Speaker box + flared cone as a single convex/simple shape
    let body = Rect::from_min_max(
        Pos2::new(cx - r * 0.78, cy - r * 0.28),
        Pos2::new(cx - r * 0.38, cy + r * 0.28),
    );
    painter.rect_filled(body, CornerRadius::same(1), color);
    let cone = vec![
        Pos2::new(cx - r * 0.42, cy - r * 0.28),
        Pos2::new(cx + r * 0.08, cy - r * 0.72),
        Pos2::new(cx + r * 0.08, cy + r * 0.72),
        Pos2::new(cx - r * 0.42, cy + r * 0.28),
    ];
    painter.add(Shape::convex_polygon(cone, color, Stroke::NONE));

    let s = Stroke::new((size * 0.11).clamp(1.0, 1.4), color);
    if muted {
        let xr = r * 0.34;
        let xc = cx + r * 0.58;
        painter.line_segment(
            [Pos2::new(xc - xr, cy - xr), Pos2::new(xc + xr, cy + xr)],
            s,
        );
        painter.line_segment(
            [Pos2::new(xc - xr, cy + xr), Pos2::new(xc + xr, cy - xr)],
            s,
        );
    } else {
        // Two concentric sound wave arcs
        for wave_r in [r * 0.42, r * 0.74] {
            let steps = 7;
            let a0 = -0.85_f32;
            let a1 = 0.85_f32;
            let pts: Vec<Pos2> = (0..=steps)
                .map(|i| {
                    let t = i as f32 / steps as f32;
                    let ang = a0 + (a1 - a0) * t;
                    Pos2::new(cx + r * 0.12 + wave_r * ang.cos(), cy + wave_r * ang.sin())
                })
                .collect();
            painter.add(Shape::line(pts, s));
        }
    }
}

/// Vertical pole with filled flag (`⚑`) for Add Marker button.
pub fn draw_flag(painter: &Painter, center: Pos2, size: f32, color: Color32) {
    let r = size * 0.5;
    let pole_x = center.x - r * 0.42;
    let top_y = center.y - r * 0.78;
    let bot_y = center.y + r * 0.78;
    painter.line_segment(
        [Pos2::new(pole_x, top_y), Pos2::new(pole_x, bot_y)],
        Stroke::new((size * 0.12).clamp(1.1, 1.5), color),
    );
    let flag_pts = vec![
        Pos2::new(pole_x, top_y),
        Pos2::new(center.x + r * 0.72, top_y + r * 0.34),
        Pos2::new(pole_x, top_y + r * 0.82),
    ];
    painter.add(Shape::convex_polygon(flag_pts, color, Stroke::NONE));
}

/// Magnifying glass search icon for the Command Palette (`Ctrl+K`) button.
pub fn draw_search(painter: &Painter, center: Pos2, size: f32, color: Color32) {
    let r = size * 0.5;
    let s = Stroke::new((size * 0.125).clamp(1.1, 1.5), color);
    let lens_c = Pos2::new(center.x - r * 0.18, center.y - r * 0.18);
    let lens_r = r * 0.52;
    painter.circle_stroke(lens_c, lens_r, s);
    let dir = 0.707_106_77_f32;
    let h_start = Pos2::new(lens_c.x + lens_r * dir, lens_c.y + lens_r * dir);
    let h_end = Pos2::new(center.x + r * 0.82, center.y + r * 0.82);
    painter.line_segment([h_start, h_end], s);
}

/// Precision 8-tooth gear icon (`⚙`) for the bottom of the left workspace rail.
pub fn draw_gear(painter: &Painter, center: Pos2, size: f32, color: Color32) {
    let r = size * 0.5;
    let ring_r = r * 0.58;
    let ring_w = (size * 0.16).clamp(1.6, 2.4);
    painter.circle_stroke(center, ring_r, Stroke::new(ring_w, color));

    let teeth = 8;
    let tooth_w = (size * 0.18).clamp(1.8, 2.6);
    let inner_r = r * 0.54;
    let outer_r = r * 0.92;
    for i in 0..teeth {
        let ang = (i as f32 / teeth as f32) * TAU;
        let p0 = Pos2::new(
            center.x + inner_r * ang.cos(),
            center.y + inner_r * ang.sin(),
        );
        let p1 = Pos2::new(
            center.x + outer_r * ang.cos(),
            center.y + outer_r * ang.sin(),
        );
        painter.line_segment([p0, p1], Stroke::new(tooth_w, color));
    }
}

/// Filled 4-point diamond (`◆`) for keyframe badges and toggles.
pub fn draw_diamond(painter: &Painter, center: Pos2, size: f32, color: Color32) {
    let r = size * 0.5;
    let pts = vec![
        Pos2::new(center.x, center.y - r),
        Pos2::new(center.x + r, center.y),
        Pos2::new(center.x, center.y + r),
        Pos2::new(center.x - r, center.y),
    ];
    painter.add(Shape::convex_polygon(pts, color, Stroke::NONE));
}

/// Filled circular dot (`●` / `•`).
pub fn draw_dot(painter: &Painter, center: Pos2, radius: f32, color: Color32) {
    painter.circle_filled(center, radius, color);
}

/// Downward arrow (`↓`) for Follow Playhead and Download buttons.
pub fn draw_arrow_down(painter: &Painter, center: Pos2, size: f32, color: Color32) {
    let r = size * 0.5;
    let s = Stroke::new((size * 0.13).clamp(1.1, 1.5), color);
    let top_y = center.y - r * 0.72;
    let tip_y = center.y + r * 0.72;
    painter.line_segment([Pos2::new(center.x, top_y), Pos2::new(center.x, tip_y)], s);
    painter.line_segment(
        [
            Pos2::new(center.x - r * 0.52, tip_y - r * 0.52),
            Pos2::new(center.x, tip_y),
        ],
        s,
    );
    painter.line_segment(
        [
            Pos2::new(center.x + r * 0.52, tip_y - r * 0.52),
            Pos2::new(center.x, tip_y),
        ],
        s,
    );
}

/// Clockwise open-circle refresh arrow (`↻`) for re-downloading models.
pub fn draw_refresh(painter: &Painter, center: Pos2, size: f32, color: Color32) {
    let r = size * 0.38;
    let s = Stroke::new((size * 0.12).clamp(1.0, 1.4), color);
    let steps = 14;
    let end_ang = -0.45_f32;
    let span = TAU * 0.78;
    let pts: Vec<Pos2> = (0..=steps)
        .map(|i| {
            let t = i as f32 / steps as f32;
            let ang = end_ang - span * (1.0 - t);
            Pos2::new(center.x + r * ang.cos(), center.y + r * ang.sin())
        })
        .collect();
    painter.add(Shape::line(pts, s));

    // Arrowhead at `end_ang` oriented clockwise along the tangent `(-sin, cos)`.
    let (sa, ca) = end_ang.sin_cos();
    let tip = Pos2::new(center.x + r * ca, center.y + r * sa);
    let tan = egui::vec2(-sa, ca);
    let rad = egui::vec2(ca, sa);
    let head = r * 0.72;
    let arrow = vec![
        tip + tan * (head * 0.55),
        tip - tan * (head * 0.45) + rad * (head * 0.62),
        tip - tan * (head * 0.45) - rad * (head * 0.62),
    ];
    painter.add(Shape::convex_polygon(arrow, color, Stroke::NONE));
}

/// Three horizontal dots (`•••` / `…`) for overflow menus and path buttons.
pub fn draw_more_horiz(painter: &Painter, center: Pos2, size: f32, color: Color32) {
    let dot_r = (size * 0.11).clamp(1.1, 1.6);
    let dx = size * 0.33;
    for offset in [-dx, 0.0, dx] {
        painter.circle_filled(Pos2::new(center.x + offset, center.y), dot_r, color);
    }
}

/// Centered horizontal minus bar (`−`).
pub fn draw_minus(painter: &Painter, center: Pos2, size: f32, color: Color32) {
    let half = size * 0.38;
    painter.line_segment(
        [
            Pos2::new(center.x - half, center.y),
            Pos2::new(center.x + half, center.y),
        ],
        Stroke::new((size * 0.14).clamp(1.2, 1.6), color),
    );
}

/// Renders an empty square/rect `egui::Button` and paints a centered vector icon over it.
#[allow(clippy::too_many_arguments)]
pub fn icon_button(
    ui: &mut Ui,
    size: Vec2,
    fill: Color32,
    stroke: Stroke,
    corner_radius: CornerRadius,
    icon_color: Color32,
    draw_icon: impl FnOnce(&Painter, Pos2, Color32),
) -> egui::Response {
    let btn = egui::Button::new("")
        .fill(fill)
        .stroke(stroke)
        .corner_radius(corner_radius)
        .min_size(size);
    let resp = ui.add_sized(size, btn);
    let col = if ui.is_enabled() {
        icon_color
    } else {
        icon_color.gamma_multiply(0.4)
    };
    draw_icon(ui.painter(), resp.rect.center(), col);
    resp
}

/// Renders an `egui::containers::menu::MenuButton` wrapping `button` and paints a centered icon.
pub fn icon_menu_button<R>(
    ui: &mut Ui,
    button: egui::Button<'_>,
    icon_color: Color32,
    draw_icon: impl FnOnce(&Painter, Pos2, Color32),
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> InnerResponse<Option<R>> {
    let inner = MenuButton::from_button(button).ui(ui, add_contents);
    let col = if inner.0.hovered() {
        Color32::WHITE
    } else {
        icon_color
    };
    draw_icon(ui.painter(), inner.0.rect.center(), col);
    InnerResponse::new(inner.1.map(|i| i.inner), inner.0)
}

/// Renders a menu button with a crisp trailing vector downward chevron (`▾`).
pub fn menu_button_with_chevron<R>(
    ui: &mut Ui,
    label: &str,
    text_size: f32,
    color: Color32,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> InnerResponse<Option<R>> {
    let padded = format!("{label}   ");
    let inner = ui.menu_button(
        RichText::new(padded).size(text_size).color(color),
        add_contents,
    );
    let rect = inner.response.rect;
    let chev_center = Pos2::new(rect.right() - 9.5, rect.center().y + 0.5);
    draw_chevron_down(ui.painter(), chev_center, 6.5, color);
    inner
}

/// Allocates a compact inline square and paints a centered circular dot (`●` / `•`).
pub fn inline_dot(ui: &mut Ui, diameter: f32, color: Color32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(diameter), egui::Sense::hover());
    draw_dot(ui.painter(), rect.center(), diameter * 0.5, color);
    resp
}

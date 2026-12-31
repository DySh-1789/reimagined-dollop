use crate::i18n::Language;
use egui::{Color32, FontId, Pos2, Rect, Sense, Stroke, Vec2};
use kadr_core::{PixelFormat, VideoFrame};

const SCOPE_COLS: usize = 96;
const SCOPE_BINS: usize = 64;
const SAMPLE_ROWS: usize = 64;

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum ScopeMode {
    #[default]
    RgbParade,
    LumaWaveform,
    Histogram,
}

impl ScopeMode {
    pub const ALL: [Self; 3] = [Self::RgbParade, Self::LumaWaveform, Self::Histogram];

    pub const fn label(self, lang: Language) -> &'static str {
        match self {
            Self::RgbParade => lang.t("RGB Parade", "RGB Parade"),
            Self::LumaWaveform => lang.t("Luma Waveform", "Яркость (Waveform)"),
            Self::Histogram => lang.t("Histogram", "Гистограмма"),
        }
    }
}

/// Real-time video scopes (RGB Parade, Luma Waveform, Histogram) backed by pre-allocated buffers
/// so per-frame updates perform zero heap allocations.
pub struct ScopesState {
    pub open: bool,
    pub mode: ScopeMode,
    last_frame_key: u64,
    has_data: bool,
    hist_r: [u32; 256],
    hist_g: [u32; 256],
    hist_b: [u32; 256],
    hist_y: [u32; 256],
    /// Column-major `[col * SCOPE_BINS + bin]` intensity accumulators (pre-allocated once).
    parade_r: Vec<u16>,
    parade_g: Vec<u16>,
    parade_b: Vec<u16>,
    luma_wave: Vec<u16>,
    hist_pts_scratch: Vec<Pos2>,
}

impl Default for ScopesState {
    fn default() -> Self {
        Self {
            open: false,
            mode: ScopeMode::RgbParade,
            last_frame_key: u64::MAX,
            has_data: false,
            hist_r: [0; 256],
            hist_g: [0; 256],
            hist_b: [0; 256],
            hist_y: [0; 256],
            parade_r: vec![0; SCOPE_COLS * SCOPE_BINS],
            parade_g: vec![0; SCOPE_COLS * SCOPE_BINS],
            parade_b: vec![0; SCOPE_COLS * SCOPE_BINS],
            luma_wave: vec![0; SCOPE_COLS * SCOPE_BINS],
            hist_pts_scratch: Vec::with_capacity(256),
        }
    }
}

impl ScopesState {
    /// Updates cached histogram and parade/waveform grids only when `frame_key` changes.
    /// Performs zero heap allocations.
    pub fn update_from_frame(&mut self, frame_key: u64, frame: Option<&VideoFrame>) {
        if frame_key == self.last_frame_key {
            return;
        }
        self.last_frame_key = frame_key;
        self.hist_r.fill(0);
        self.hist_g.fill(0);
        self.hist_b.fill(0);
        self.hist_y.fill(0);
        self.parade_r.fill(0);
        self.parade_g.fill(0);
        self.parade_b.fill(0);
        self.luma_wave.fill(0);

        let Some(f) = frame else {
            self.has_data = false;
            return;
        };
        if f.width == 0 || f.height == 0 || f.planes.is_empty() {
            self.has_data = false;
            return;
        }

        let w = f.width as usize;
        let h = f.height as usize;
        let row_step = (h / SAMPLE_ROWS).max(1);

        match f.format {
            PixelFormat::Rgba8 => {
                let plane = &f.planes[0];
                let stride = plane.stride as usize;
                for row in (0..h).step_by(row_step) {
                    let row_off = row * stride;
                    if row_off + w * 4 > plane.data.len() {
                        break;
                    }
                    for col in 0..SCOPE_COLS {
                        let px = (col * w) / SCOPE_COLS;
                        let off = row_off + px * 4;
                        let r = plane.data[off];
                        let g = plane.data[off + 1];
                        let b = plane.data[off + 2];
                        self.record_rgb(col, r, g, b);
                    }
                }
            }
            PixelFormat::Yuv420p if f.planes.len() >= 3 => {
                let py = &f.planes[0];
                let pu = &f.planes[1];
                let pv = &f.planes[2];
                let sy = py.stride as usize;
                let su = pu.stride as usize;
                let sv = pv.stride as usize;
                let chroma_w = w.div_ceil(2);
                for row in (0..h).step_by(row_step) {
                    let y_off = row * sy;
                    let u_off = (row / 2) * su;
                    let v_off = (row / 2) * sv;
                    if y_off + w > py.data.len()
                        || u_off + chroma_w > pu.data.len()
                        || v_off + chroma_w > pv.data.len()
                    {
                        break;
                    }
                    for col in 0..SCOPE_COLS {
                        let px = ((col * w) / SCOPE_COLS).min(w - 1);
                        let cpx = (px / 2).min(chroma_w.saturating_sub(1));
                        let yv = py.data[y_off + px];
                        let uv = pu.data[u_off + cpx];
                        let vv = pv.data[v_off + cpx];
                        let (r, g, b) = yuv709_to_rgb(yv, uv, vv);
                        self.record_rgb(col, r, g, b);
                    }
                }
            }
            PixelFormat::Nv12 if f.planes.len() >= 2 => {
                let py = &f.planes[0];
                let puv = &f.planes[1];
                let sy = py.stride as usize;
                let suv = puv.stride as usize;
                for row in (0..h).step_by(row_step) {
                    let y_off = row * sy;
                    let uv_off = (row / 2) * suv;
                    if y_off + w > py.data.len() || uv_off + w > puv.data.len() {
                        break;
                    }
                    for col in 0..SCOPE_COLS {
                        let px = (col * w) / SCOPE_COLS;
                        let yv = py.data[y_off + px];
                        let uv_pair = uv_off + (px & !1);
                        let uv = puv.data[uv_pair];
                        let vv = puv.data.get(uv_pair + 1).copied().unwrap_or(128);
                        let (r, g, b) = yuv709_to_rgb(yv, uv, vv);
                        self.record_rgb(col, r, g, b);
                    }
                }
            }
            _ => {
                self.has_data = false;
                return;
            }
        }
        self.has_data = true;
    }

    #[inline]
    fn record_rgb(&mut self, col: usize, r: u8, g: u8, b: u8) {
        // Rec.709 luma approximation in integer arithmetic: 0.2126 R + 0.7152 G + 0.0722 B
        let y = (((r as u32 * 54) + (g as u32 * 183) + (b as u32 * 19)) >> 8).min(255) as u8;
        self.hist_r[r as usize] += 1;
        self.hist_g[g as usize] += 1;
        self.hist_b[b as usize] += 1;
        self.hist_y[y as usize] += 1;

        let br = ((r as usize) * (SCOPE_BINS - 1)) / 255;
        let bg = ((g as usize) * (SCOPE_BINS - 1)) / 255;
        let bb = ((b as usize) * (SCOPE_BINS - 1)) / 255;
        let by = ((y as usize) * (SCOPE_BINS - 1)) / 255;
        let base = col * SCOPE_BINS;
        self.parade_r[base + br] = self.parade_r[base + br].saturating_add(1);
        self.parade_g[base + bg] = self.parade_g[base + bg].saturating_add(1);
        self.parade_b[base + bb] = self.parade_b[base + bb].saturating_add(1);
        self.luma_wave[base + by] = self.luma_wave[base + by].saturating_add(1);
    }

    pub fn show(&mut self, ctx: &egui::Context, lang: Language) {
        if !self.open {
            return;
        }
        let mut window_open = self.open;
        egui::Window::new(lang.t("Video Scopes", "Видеоскоупы"))
            .open(&mut window_open)
            .collapsible(true)
            .resizable(true)
            .default_size(Vec2::new(420.0, 260.0))
            .min_size(Vec2::new(280.0, 180.0))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    for mode in ScopeMode::ALL {
                        ui.selectable_value(&mut self.mode, mode, mode.label(lang));
                    }
                });
                ui.separator();

                let avail = ui.available_size();
                let plot_size = Vec2::new(avail.x.max(120.0), avail.y.max(110.0));
                let (rect, _) = ui.allocate_exact_size(plot_size, Sense::hover());
                let painter = ui.painter().with_clip_rect(rect);

                painter.rect_filled(rect, 4.0, Color32::from_rgb(10, 12, 16));
                let plot_rect = Rect::from_min_max(
                    Pos2::new(rect.left() + 30.0, rect.top() + 8.0),
                    Pos2::new(rect.right() - 8.0, rect.bottom() - 8.0),
                );
                if !plot_rect.is_positive() {
                    return;
                }

                draw_ire_grid(&painter, rect, plot_rect);

                if !self.has_data {
                    painter.text(
                        plot_rect.center(),
                        egui::Align2::CENTER_CENTER,
                        lang.t("No active video frame", "Нет активного видеокадра"),
                        FontId::proportional(12.0),
                        Color32::from_rgb(120, 130, 150),
                    );
                    return;
                }

                match self.mode {
                    ScopeMode::RgbParade => {
                        let gap = 4.0;
                        let third_w = ((plot_rect.width() - gap * 2.0) / 3.0).max(4.0);
                        let r_rect = Rect::from_min_size(
                            plot_rect.min,
                            Vec2::new(third_w, plot_rect.height()),
                        );
                        let g_rect = Rect::from_min_size(
                            Pos2::new(r_rect.right() + gap, plot_rect.top()),
                            Vec2::new(third_w, plot_rect.height()),
                        );
                        let b_rect = Rect::from_min_size(
                            Pos2::new(g_rect.right() + gap, plot_rect.top()),
                            Vec2::new(third_w, plot_rect.height()),
                        );
                        draw_density_scope(
                            &painter,
                            r_rect,
                            &self.parade_r,
                            Color32::from_rgb(248, 90, 90),
                        );
                        draw_density_scope(
                            &painter,
                            g_rect,
                            &self.parade_g,
                            Color32::from_rgb(74, 222, 128),
                        );
                        draw_density_scope(
                            &painter,
                            b_rect,
                            &self.parade_b,
                            Color32::from_rgb(96, 165, 250),
                        );
                    }
                    ScopeMode::LumaWaveform => {
                        draw_density_scope(
                            &painter,
                            plot_rect,
                            &self.luma_wave,
                            Color32::from_rgb(220, 240, 255),
                        );
                    }
                    ScopeMode::Histogram => {
                        draw_histogram(
                            &painter,
                            plot_rect,
                            &self.hist_r,
                            &self.hist_g,
                            &self.hist_b,
                            &self.hist_y,
                            &mut self.hist_pts_scratch,
                        );
                    }
                }
            });
        self.open = window_open;
    }
}

#[inline]
fn yuv709_to_rgb(y: u8, u: u8, v: u8) -> (u8, u8, u8) {
    let yf = (y as f32 - 16.0).max(0.0) * (255.0 / 219.0);
    let uf = u as f32 - 128.0;
    let vf = v as f32 - 128.0;
    let r = (yf + 1.5748 * vf).clamp(0.0, 255.0) as u8;
    let g = (yf - 0.1873 * uf - 0.4681 * vf).clamp(0.0, 255.0) as u8;
    let b = (yf + 1.8556 * uf).clamp(0.0, 255.0) as u8;
    (r, g, b)
}

fn draw_ire_grid(painter: &egui::Painter, outer: Rect, plot: Rect) {
    let grid_stroke = Stroke::new(1.0, Color32::from_rgba_unmultiplied(80, 90, 110, 80));
    for ire in [0, 20, 40, 60, 80, 100] {
        let frac = ire as f32 / 100.0;
        let y = plot.bottom() - frac * plot.height();
        painter.line_segment(
            [Pos2::new(plot.left(), y), Pos2::new(plot.right(), y)],
            grid_stroke,
        );
        let label = match ire {
            0 => "0",
            20 => "20",
            40 => "40",
            60 => "60",
            80 => "80",
            100 => "100",
            _ => "",
        };
        painter.text(
            Pos2::new(outer.left() + 26.0, y),
            egui::Align2::RIGHT_CENTER,
            label,
            FontId::monospace(9.0),
            Color32::from_rgb(130, 142, 162),
        );
    }
    painter.rect_stroke(
        plot,
        0.0,
        Stroke::new(1.0, Color32::from_rgb(48, 56, 70)),
        egui::StrokeKind::Inside,
    );
}

fn draw_density_scope(painter: &egui::Painter, rect: Rect, grid: &[u16], base_col: Color32) {
    let max_val = grid.iter().copied().max().unwrap_or(0).max(1) as f32;
    let col_w = rect.width() / SCOPE_COLS as f32;
    let bin_h = rect.height() / SCOPE_BINS as f32;
    let cell_w = col_w.max(1.2);
    let cell_h = bin_h.max(1.2);
    let non_zero = grid.iter().filter(|&&c| c > 0).count();
    if non_zero == 0 {
        return;
    }

    let mut mesh = egui::Mesh::default();
    mesh.vertices.reserve(non_zero * 4);
    mesh.indices.reserve(non_zero * 6);
    let uv = Pos2::ZERO;
    let br = base_col.r();
    let bg = base_col.g();
    let bb = base_col.b();

    for col in 0..SCOPE_COLS {
        let x0 = rect.left() + col as f32 * col_w;
        let x1 = x0 + cell_w;
        let base_idx = col * SCOPE_BINS;
        for bin in 0..SCOPE_BINS {
            let count = grid[base_idx + bin];
            if count == 0 {
                continue;
            }
            let intensity = ((count as f32 / max_val).sqrt()).clamp(0.18, 1.0);
            let alpha = (intensity * 235.0) as u8;
            let col_rgba = Color32::from_rgba_unmultiplied(br, bg, bb, alpha);
            let y0 = rect.bottom() - (bin + 1) as f32 * bin_h;
            let y1 = y0 + cell_h;
            let vbase = mesh.vertices.len() as u32;
            mesh.vertices.push(egui::epaint::Vertex {
                pos: Pos2::new(x0, y0),
                uv,
                color: col_rgba,
            });
            mesh.vertices.push(egui::epaint::Vertex {
                pos: Pos2::new(x1, y0),
                uv,
                color: col_rgba,
            });
            mesh.vertices.push(egui::epaint::Vertex {
                pos: Pos2::new(x1, y1),
                uv,
                color: col_rgba,
            });
            mesh.vertices.push(egui::epaint::Vertex {
                pos: Pos2::new(x0, y1),
                uv,
                color: col_rgba,
            });
            mesh.indices.extend_from_slice(&[
                vbase,
                vbase + 1,
                vbase + 2,
                vbase,
                vbase + 2,
                vbase + 3,
            ]);
        }
    }
    if !mesh.indices.is_empty() {
        painter.add(egui::Shape::mesh(mesh));
    }
}

fn draw_histogram(
    painter: &egui::Painter,
    rect: Rect,
    r: &[u32; 256],
    g: &[u32; 256],
    b: &[u32; 256],
    y: &[u32; 256],
    pts_scratch: &mut Vec<Pos2>,
) {
    let max_c = r
        .iter()
        .chain(g.iter())
        .chain(b.iter())
        .chain(y.iter())
        .copied()
        .max()
        .unwrap_or(0)
        .max(1) as f32;

    let mut draw_channel = |bins: &[u32; 256], color: Color32| {
        pts_scratch.clear();
        for (i, &c) in bins.iter().enumerate() {
            let x = rect.left() + (i as f32 / 255.0) * rect.width();
            let norm = (c as f32 / max_c).clamp(0.0, 1.0);
            let py = rect.bottom() - norm * rect.height();
            pts_scratch.push(Pos2::new(x, py));
        }
        let stroke = Stroke::new(1.4, color);
        for w in pts_scratch.windows(2) {
            painter.line_segment([w[0], w[1]], stroke);
        }
    };

    draw_channel(y, Color32::from_rgba_unmultiplied(226, 232, 240, 170));
    draw_channel(r, Color32::from_rgba_unmultiplied(248, 113, 113, 210));
    draw_channel(g, Color32::from_rgba_unmultiplied(74, 222, 128, 210));
    draw_channel(b, Color32::from_rgba_unmultiplied(96, 165, 250, 210));
}

#[cfg(test)]
mod tests {
    use super::*;
    use kadr_core::{ColorInfo, Plane, Time};

    #[test]
    fn scopes_updates_from_rgba8_and_skips_same_frame() {
        let mut scopes = ScopesState::default();
        let frame = VideoFrame {
            frame_id: 42,
            width: 4,
            height: 4,
            pts: Time::ZERO,
            format: PixelFormat::Rgba8,
            color: ColorInfo::default(),
            planes: vec![Plane {
                data: [200, 100, 50, 255].repeat(16),
                stride: 16,
            }],
        };
        scopes.update_from_frame(1, Some(&frame));
        assert!(scopes.has_data);
        assert!(scopes.hist_r[200] > 0);
        assert!(scopes.hist_g[100] > 0);
        assert!(scopes.hist_b[50] > 0);

        // Same key skips recompute
        let prev = scopes.hist_r[200];
        scopes.update_from_frame(1, None);
        assert_eq!(scopes.hist_r[200], prev);

        // New key with None clears data
        scopes.update_from_frame(2, None);
        assert!(!scopes.has_data);
        assert_eq!(scopes.hist_r[200], 0);
    }
}

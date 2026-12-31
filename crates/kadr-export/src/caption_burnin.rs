use egui::epaint::text::FontDefinitions;
use egui::epaint::{Color32, ColorImage, FontId, Fonts, Galley, Pos2, Rect, TextOptions, Vec2};
use kadr_core::{
    CaptionAppearance, CaptionCue, CaptionStyle, Time, caption_active_word_index, caption_pop_scale,
};
use std::sync::Arc;

/// CPU caption rasterizer that mirrors the preview overlay styles (`Classic`, `ShortsPop`,
/// `KaraokeHighlight`, `BoldBox`) onto RGBA8 export frames using egui's built-in Unicode fonts.
pub struct CaptionRasterizer {
    fonts: Fonts,
}

impl CaptionRasterizer {
    pub fn new() -> Self {
        Self {
            fonts: Fonts::new(TextOptions::default(), FontDefinitions::default()),
        }
    }

    pub fn draw_caption_on_rgba(
        &mut self,
        rgba: &mut [u8],
        width: u32,
        height: u32,
        cue: &CaptionCue,
        appearance: &CaptionAppearance,
        time: Time,
    ) {
        let trimmed = cue.text.trim();
        if trimmed.is_empty() || width == 0 || height == 0 {
            return;
        }
        let Some(expected_len) = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
        else {
            return;
        };
        if rgba.len() < expected_len {
            return;
        }

        let app = appearance.sanitized();
        let w_f = width as f32;
        let h_f = height as f32;
        let aspect = (w_f / h_f.max(1.0)).clamp(0.4, 3.0);
        let eff_h = if aspect < 1.0 {
            h_f.min(w_f * 1.45)
        } else {
            h_f
        };

        match app.style {
            CaptionStyle::Classic => {
                self.draw_classic(rgba, width, height, eff_h, trimmed, &app);
            }
            CaptionStyle::ShortsPop => {
                self.draw_shorts_pop(rgba, width, height, eff_h, cue, trimmed, &app, time);
            }
            CaptionStyle::KaraokeHighlight => {
                self.draw_word_styled(rgba, width, height, eff_h, cue, trimmed, &app, time, true);
            }
            CaptionStyle::BoldBox => {
                self.draw_word_styled(rgba, width, height, eff_h, cue, trimmed, &app, time, false);
            }
        }
    }

    fn draw_classic(
        &mut self,
        rgba: &mut [u8],
        width: u32,
        height: u32,
        eff_h: f32,
        trimmed: &str,
        app: &CaptionAppearance,
    ) {
        let w_f = width as f32;
        let h_f = height as f32;
        let pad_x = (eff_h * 0.022).clamp(10.0, 48.0);
        let pad_y = (eff_h * 0.011).clamp(6.0, 24.0);
        let mut font_size = (eff_h * 0.048 * app.font_scale).clamp(12.0, 180.0);
        let max_inner_w = (w_f - pad_x * 2.0 - 16.0).max(1.0);
        let wrap_width = (w_f * 0.85).clamp(1.0, max_inner_w);

        let mut galley = {
            let mut fv = self.fonts.with_pixels_per_point(1.0);
            fv.layout(
                trimmed.to_string(),
                FontId::proportional(font_size),
                Color32::WHITE,
                wrap_width,
            )
        };
        let max_box_h = (h_f - 24.0).max(24.0);
        if galley.size().y + pad_y * 2.0 > max_box_h {
            let scale = ((max_box_h - pad_y * 2.0) / galley.size().y.max(1.0)).clamp(0.5, 1.0);
            font_size = (font_size * scale).max(12.0);
            let mut fv = self.fonts.with_pixels_per_point(1.0);
            galley = fv.layout(
                trimmed.to_string(),
                FontId::proportional(font_size),
                Color32::WHITE,
                wrap_width,
            );
        }

        let box_w = (galley.size().x + pad_x * 2.0).min(w_f);
        let box_h = galley.size().y + pad_y * 2.0;
        let anchor_y = h_f * app.y_pos_norm;
        let max_top = (h_f - box_h - 8.0).max(8.0);
        let bg_top = (anchor_y - box_h * 0.5).clamp(8.0, max_top);
        let box_bottom = (bg_top + box_h).min(h_f - 4.0);
        let bg_rect = Rect::from_min_max(
            Pos2::new((w_f - box_w) * 0.5, bg_top),
            Pos2::new((w_f + box_w) * 0.5, box_bottom.max(bg_top)),
        );
        let bg_alpha = (app.bg_opacity * 255.0).round() as u8;
        if bg_alpha > 0 {
            let radius = (eff_h * 0.012).clamp(4.0, 20.0);
            fill_rounded_rect(
                rgba,
                width,
                height,
                bg_rect,
                radius,
                Color32::from_rgba_unmultiplied(10, 12, 16, bg_alpha),
            );
        }
        let atlas = self.fonts.texture_atlas().image();
        blit_galley(
            rgba,
            width,
            height,
            atlas,
            Pos2::new(bg_rect.min.x + pad_x, bg_rect.min.y + pad_y),
            &galley,
            Color32::WHITE,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_shorts_pop(
        &mut self,
        rgba: &mut [u8],
        width: u32,
        height: u32,
        eff_h: f32,
        cue: &CaptionCue,
        trimmed: &str,
        app: &CaptionAppearance,
        time: Time,
    ) {
        let w_f = width as f32;
        let h_f = height as f32;
        let normalized = trimmed.replace("\r\n", "\n").replace('\r', "\n");
        let upper = normalized.to_uppercase();
        let pop_scale = caption_pop_scale(cue, time);
        let base_font_size = (eff_h * 0.062 * app.font_scale).clamp(16.0, 220.0);
        let mut font_size = base_font_size * pop_scale;
        let outline_px = (eff_h * (3.0 / 540.0)).clamp(1.6, 14.0);
        let mut space_w = (font_size * 0.30).max(4.0);
        let max_line_w = (w_f * 0.86)
            .min((w_f - outline_px * 2.0 - 16.0).max(1.0))
            .max(1.0);
        let max_total_h = (h_f - outline_px * 2.0 - 24.0).max(24.0);

        let mut lines = Vec::new();
        let mut line_gap = (font_size * 0.14).clamp(3.0, 28.0);
        let mut total_h = 0.0_f32;
        for pass in 0..2 {
            let font = FontId::proportional(font_size);
            space_w = (font_size * 0.30).max(4.0);
            line_gap = (font_size * 0.14).clamp(3.0, 28.0);
            let mut max_word_w = 0.0_f32;
            let paragraphs: Vec<Vec<MeasuredWord>> = {
                let mut fv = self.fonts.with_pixels_per_point(1.0);
                upper
                    .split('\n')
                    .map(|para| {
                        para.split_whitespace()
                            .map(|w| {
                                let g =
                                    fv.layout_no_wrap(w.to_string(), font.clone(), Color32::WHITE);
                                let base_size = g.size();
                                max_word_w = max_word_w.max(base_size.x);
                                MeasuredWord {
                                    base_size,
                                    galley: g,
                                    is_active: false,
                                }
                            })
                            .collect()
                    })
                    .filter(|p: &Vec<MeasuredWord>| !p.is_empty())
                    .collect()
            };

            lines = wrap_paragraphs(paragraphs, space_w, max_line_w);
            if lines.is_empty() {
                return;
            }
            total_h = lines.iter().map(|(_, _, h)| *h).sum::<f32>()
                + line_gap * (lines.len().saturating_sub(1) as f32);
            if pass == 0 {
                let h_scale = if max_word_w > max_line_w {
                    max_line_w / max_word_w.max(1.0)
                } else {
                    1.0
                };
                let v_scale = if total_h > max_total_h {
                    max_total_h / total_h.max(1.0)
                } else {
                    1.0
                };
                let fit_scale = h_scale.min(v_scale).clamp(0.35, 1.0);
                if fit_scale < 0.99 {
                    font_size = (font_size * fit_scale).max(10.0);
                    continue;
                }
            }
            break;
        }
        let anchor_y = h_f * app.y_pos_norm;
        let max_top = (h_f - total_h - 12.0).max(12.0);
        let mut y = (anchor_y - total_h * 0.5).clamp(12.0, max_top);
        let center_x = w_f * 0.5;
        let atlas = self.fonts.texture_atlas().image();

        for (line_words, line_w, line_h) in lines {
            let mut x = center_x - line_w * 0.5;
            for word in line_words {
                let wy = y + (line_h - word.base_size.y) * 0.5;
                blit_outlined_galley(
                    rgba,
                    width,
                    height,
                    atlas,
                    Pos2::new(x, wy),
                    &word.galley,
                    font_size,
                    Color32::WHITE,
                    outline_px,
                    true,
                );
                x += word.base_size.x + space_w;
            }
            y += line_h + line_gap;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_word_styled(
        &mut self,
        rgba: &mut [u8],
        width: u32,
        height: u32,
        eff_h: f32,
        cue: &CaptionCue,
        trimmed: &str,
        app: &CaptionAppearance,
        time: Time,
        is_karaoke: bool,
    ) {
        let w_f = width as f32;
        let h_f = height as f32;
        let active_idx = caption_active_word_index(cue, time);
        let pop_scale = caption_pop_scale(cue, time);
        let mut base_font_size = (eff_h * 0.056 * app.font_scale).clamp(14.0, 200.0);
        let active_scale = if is_karaoke {
            1.0 + (pop_scale - 1.0) * 0.75
        } else {
            1.0
        };
        let outline_px = (eff_h * (2.2 / 540.0)).clamp(1.2, 10.0);

        let normalized = trimmed.replace("\r\n", "\n").replace('\r', "\n");
        let mut active_font_size = base_font_size * active_scale;
        let mut pill_pad_x = (base_font_size * 0.24).clamp(4.0, 28.0);
        let mut pill_pad_y = (base_font_size * 0.14).clamp(3.0, 18.0);
        let mut space_w = (base_font_size * 0.34).max(5.0);
        let mut line_gap = (base_font_size * 0.24).clamp(4.0, 32.0);
        let mut active_galley: Option<Arc<Galley>> = None;
        let mut active_core_w: Option<f32> = None;
        let mut lines = Vec::new();
        let mut total_h = 0.0_f32;
        let max_total_h = (h_f - outline_px * 2.0 - 24.0).max(24.0);

        for pass in 0..2 {
            active_font_size = base_font_size * active_scale;
            let base_font = FontId::proportional(base_font_size);
            let active_font = FontId::proportional(active_font_size);
            pill_pad_x = (base_font_size * 0.24).clamp(4.0, 28.0);
            pill_pad_y = (base_font_size * 0.14).clamp(3.0, 18.0);
            space_w = (base_font_size * 0.34).max(5.0);
            line_gap = (base_font_size * 0.24).clamp(4.0, 32.0);
            let max_line_w = (w_f * 0.86)
                .min((w_f - outline_px * 2.0 - pill_pad_x * 2.0 - 16.0).max(1.0))
                .max(1.0);

            let mut global_word_idx = 0usize;
            let mut max_word_w = 0.0_f32;
            active_galley = None;
            active_core_w = None;

            let paragraphs: Vec<Vec<MeasuredWord>> = {
                let mut fv = self.fonts.with_pixels_per_point(1.0);
                normalized
                    .split('\n')
                    .map(|para| {
                        para.split_whitespace()
                            .map(|w| {
                                let is_active = active_idx == Some(global_word_idx);
                                global_word_idx += 1;
                                let g = fv.layout_no_wrap(
                                    w.to_string(),
                                    base_font.clone(),
                                    Color32::WHITE,
                                );
                                let base_size = g.size();
                                max_word_w = max_word_w.max(base_size.x);
                                if is_active {
                                    if is_karaoke {
                                        active_galley = Some(fv.layout_no_wrap(
                                            w.to_string(),
                                            active_font.clone(),
                                            Color32::WHITE,
                                        ));
                                    } else {
                                        let (core, punct) = split_trailing_punct(w);
                                        let cw = if punct.is_empty() {
                                            base_size.x
                                        } else {
                                            fv.layout_no_wrap(
                                                core.to_string(),
                                                base_font.clone(),
                                                Color32::WHITE,
                                            )
                                            .size()
                                            .x
                                        };
                                        active_core_w = Some(cw);
                                    }
                                }
                                MeasuredWord {
                                    base_size,
                                    galley: g,
                                    is_active,
                                }
                            })
                            .collect()
                    })
                    .filter(|p: &Vec<MeasuredWord>| !p.is_empty())
                    .collect()
            };

            lines = wrap_paragraphs(paragraphs, space_w, max_line_w);
            if lines.is_empty() {
                return;
            }
            total_h = lines.iter().map(|(_, _, h)| *h).sum::<f32>()
                + line_gap * (lines.len().saturating_sub(1) as f32);
            if pass == 0 {
                let h_scale = if max_word_w > max_line_w {
                    max_line_w / max_word_w.max(1.0)
                } else {
                    1.0
                };
                let v_scale = if total_h > max_total_h {
                    max_total_h / total_h.max(1.0)
                } else {
                    1.0
                };
                let fit_scale = h_scale.min(v_scale).clamp(0.35, 1.0);
                if fit_scale < 0.99 {
                    base_font_size = (base_font_size * fit_scale).max(10.0);
                    continue;
                }
            }
            break;
        }
        let anchor_y = h_f * app.y_pos_norm;
        let max_top = (h_f - total_h - 14.0).max(12.0);
        let mut y = (anchor_y - total_h * 0.5).clamp(12.0, max_top);
        let center_x = w_f * 0.5;

        let accent = Color32::from_rgba_unmultiplied(
            app.accent_color[0],
            app.accent_color[1],
            app.accent_color[2],
            app.accent_color[3],
        );
        let bg_alpha = (app.bg_opacity * 255.0).round() as u8;
        let pill_col =
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), bg_alpha.max(180));
        let pill_radius = (base_font_size * 0.18).clamp(4.0, 18.0);
        let atlas = self.fonts.texture_atlas().image();

        for (line_words, line_w, line_h) in lines {
            let mut x = center_x - line_w * 0.5;
            for word in line_words {
                let wy = y + (line_h - word.base_size.y) * 0.5;
                if is_karaoke {
                    if word.is_active
                        && let Some(ag) = active_galley.as_ref()
                    {
                        let asize = ag.size();
                        let ax = x + (word.base_size.x - asize.x) * 0.5;
                        let ay = wy + (word.base_size.y - asize.y) * 0.5;
                        blit_outlined_galley(
                            rgba,
                            width,
                            height,
                            atlas,
                            Pos2::new(ax, ay),
                            ag,
                            active_font_size,
                            accent,
                            outline_px,
                            true,
                        );
                    } else {
                        blit_outlined_galley(
                            rgba,
                            width,
                            height,
                            atlas,
                            Pos2::new(x, wy),
                            &word.galley,
                            base_font_size,
                            Color32::WHITE,
                            outline_px,
                            true,
                        );
                    }
                } else {
                    if word.is_active {
                        let core_w = active_core_w.unwrap_or(word.base_size.x);
                        let pill_rect = Rect::from_min_size(
                            Pos2::new(x - pill_pad_x, wy - pill_pad_y),
                            Vec2::new(
                                core_w + pill_pad_x * 2.0,
                                word.base_size.y + pill_pad_y * 2.0,
                            ),
                        );
                        fill_rounded_rect(rgba, width, height, pill_rect, pill_radius, pill_col);
                    }
                    let col = Color32::WHITE;
                    let word_outline = if word.is_active { 0.0 } else { outline_px };
                    blit_outlined_galley(
                        rgba,
                        width,
                        height,
                        atlas,
                        Pos2::new(x, wy),
                        &word.galley,
                        base_font_size,
                        col,
                        word_outline,
                        word.is_active,
                    );
                }
                x += word.base_size.x + space_w;
            }
            y += line_h + line_gap;
        }
    }
}

struct MeasuredWord {
    base_size: Vec2,
    galley: Arc<Galley>,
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

fn wrap_paragraphs(
    paragraphs: Vec<Vec<MeasuredWord>>,
    space_w: f32,
    max_line_w: f32,
) -> Vec<(Vec<MeasuredWord>, f32, f32)> {
    let mut lines: Vec<(Vec<MeasuredWord>, f32, f32)> = Vec::new();
    for words in paragraphs {
        let mut cur_line: Vec<MeasuredWord> = Vec::new();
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
fn blit_outlined_galley(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    atlas: &ColorImage,
    pos: Pos2,
    galley: &Galley,
    font_size: f32,
    text_color: Color32,
    outline_px: f32,
    bold: bool,
) {
    let outline_col = Color32::from_rgba_unmultiplied(0, 0, 0, 240);
    let bold_dx = (font_size * 0.045).clamp(0.8, 4.5);
    if outline_px >= 0.4 {
        let diag = outline_px * std::f32::consts::FRAC_1_SQRT_2;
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
            blit_galley(
                rgba,
                width,
                height,
                atlas,
                Pos2::new(pos.x + ox, pos.y + oy),
                galley,
                outline_col,
            );
        }
    }
    if bold {
        blit_galley(
            rgba,
            width,
            height,
            atlas,
            Pos2::new(pos.x + bold_dx, pos.y),
            galley,
            text_color,
        );
    }
    blit_galley(rgba, width, height, atlas, pos, galley, text_color);
}

#[inline]
fn blend_pixel_straight(rgba: &mut [u8], idx: usize, sr: u32, sg: u32, sb: u32, sa: u32) {
    if sa == 0 || idx + 3 >= rgba.len() {
        return;
    }
    if sa >= 255 {
        rgba[idx] = sr as u8;
        rgba[idx + 1] = sg as u8;
        rgba[idx + 2] = sb as u8;
        rgba[idx + 3] = 255;
        return;
    }
    let inv = 255 - sa;
    rgba[idx] = ((sr * sa + rgba[idx] as u32 * inv + 127) / 255) as u8;
    rgba[idx + 1] = ((sg * sa + rgba[idx + 1] as u32 * inv + 127) / 255) as u8;
    rgba[idx + 2] = ((sb * sa + rgba[idx + 2] as u32 * inv + 127) / 255) as u8;
    rgba[idx + 3] = 255;
}

fn fill_rounded_rect(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    rect: Rect,
    radius: f32,
    color: Color32,
) {
    if !rect.is_positive() {
        return;
    }
    let [cr, cg, cb, ca] = color.to_srgba_unmultiplied();
    if ca == 0 {
        return;
    }
    let r = radius.clamp(0.0, (rect.width() * 0.5).min(rect.height() * 0.5));
    let x0 = (rect.min.x.floor() as i32).clamp(0, width as i32);
    let y0 = (rect.min.y.floor() as i32).clamp(0, height as i32);
    let x1 = (rect.max.x.ceil() as i32).clamp(0, width as i32);
    let y1 = (rect.max.y.ceil() as i32).clamp(0, height as i32);
    if x0 >= x1 || y0 >= y1 {
        return;
    }

    let inner_min_x = rect.min.x + r;
    let inner_max_x = rect.max.x - r;
    let inner_min_y = rect.min.y + r;
    let inner_max_y = rect.max.y - r;
    let w_usize = width as usize;

    for py in y0..y1 {
        let fy = py as f32 + 0.5;
        let dy = if fy < inner_min_y {
            inner_min_y - fy
        } else if fy > inner_max_y {
            fy - inner_max_y
        } else {
            0.0
        };
        let row_off = (py as usize) * w_usize;
        for px in x0..x1 {
            let fx = px as f32 + 0.5;
            let dx = if fx < inner_min_x {
                inner_min_x - fx
            } else if fx > inner_max_x {
                fx - inner_max_x
            } else {
                0.0
            };
            let cov = if dx == 0.0 && dy == 0.0 {
                1.0
            } else {
                let dist = dx.hypot(dy);
                (r + 0.5 - dist).clamp(0.0, 1.0)
            };
            if cov <= 0.0 {
                continue;
            }
            let a = ((ca as f32 * cov).round() as u32).min(255);
            let idx = (row_off + px as usize) * 4;
            blend_pixel_straight(rgba, idx, cr as u32, cg as u32, cb as u32, a);
        }
    }
}

fn blit_galley(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    atlas: &ColorImage,
    origin: Pos2,
    galley: &Galley,
    color: Color32,
) {
    let [cr, cg, cb, ca] = color.to_srgba_unmultiplied();
    if ca == 0 {
        return;
    }
    let atlas_w = atlas.resolution()[0];
    let atlas_h = atlas.resolution()[1];
    if atlas_w == 0 || atlas_h == 0 {
        return;
    }
    let atlas_pixels = atlas.pixels();
    let w_i32 = width as i32;
    let h_i32 = height as i32;
    let w_usize = width as usize;

    for placed_row in &galley.rows {
        let row_origin = origin + placed_row.pos.to_vec2();
        let mesh = &placed_row.row.visuals.mesh;
        let range = placed_row.row.visuals.glyph_vertex_range.clone();
        let Some(verts) = mesh.vertices.get(range) else {
            continue;
        };
        for quad in verts.as_chunks::<4>().0 {
            let mut min_x = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_y = f32::NEG_INFINITY;
            let mut min_u = f32::INFINITY;
            let mut max_u = f32::NEG_INFINITY;
            let mut min_v = f32::INFINITY;
            let mut max_v = f32::NEG_INFINITY;
            for v in quad {
                min_x = min_x.min(v.pos.x);
                max_x = max_x.max(v.pos.x);
                min_y = min_y.min(v.pos.y);
                max_y = max_y.max(v.pos.y);
                min_u = min_u.min(v.uv.x);
                max_u = max_u.max(v.uv.x);
                min_v = min_v.min(v.uv.y);
                max_v = max_v.max(v.uv.y);
            }
            let sx0 = row_origin.x + min_x;
            let sx1 = row_origin.x + max_x;
            let sy0 = row_origin.y + min_y;
            let sy1 = row_origin.y + max_y;
            let sw = sx1 - sx0;
            let sh = sy1 - sy0;
            if sw <= 0.0 || sh <= 0.0 {
                continue;
            }
            let ix0 = (sx0.floor() as i32).clamp(0, w_i32);
            let iy0 = (sy0.floor() as i32).clamp(0, h_i32);
            let ix1 = (sx1.ceil() as i32).clamp(0, w_i32);
            let iy1 = (sy1.ceil() as i32).clamp(0, h_i32);
            if ix0 >= ix1 || iy0 >= iy1 {
                continue;
            }
            let du = (max_u - min_u) / sw;
            let dv = (max_v - min_v) / sh;

            for py in iy0..iy1 {
                let tv = min_v + ((py as f32 + 0.5) - sy0) * dv;
                if tv < min_v || tv >= max_v {
                    continue;
                }
                let ty = (tv.floor() as isize).clamp(0, atlas_h as isize - 1) as usize;
                let atlas_row = ty * atlas_w;
                let dst_row = (py as usize) * w_usize;
                for px in ix0..ix1 {
                    let tu = min_u + ((px as f32 + 0.5) - sx0) * du;
                    if tu < min_u || tu >= max_u {
                        continue;
                    }
                    let tx = (tu.floor() as isize).clamp(0, atlas_w as isize - 1) as usize;
                    let tex = atlas_pixels[atlas_row + tx];
                    let ta = tex.a() as u32;
                    if ta == 0 {
                        continue;
                    }
                    let eff_a = (ta * ca as u32 + 127) / 255;
                    let idx = (dst_row + px as usize) * 4;
                    blend_pixel_straight(rgba, idx, cr as u32, cg as u32, cb as u32, eff_a);
                }
            }
        }
    }
}

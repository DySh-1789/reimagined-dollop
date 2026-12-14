use egui::{Color32, Vec2};
use kadr_core::Project;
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

pub fn show(
    ui: &mut egui::Ui,
    project: &Project,
    playback: &mut PlaybackEngine,
    preview_tex_id: egui::TextureId,
    quality: &mut PreviewQuality,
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

    egui::Frame::NONE
        .fill(Color32::from_rgb(10, 11, 14))
        .show(ui, |ui| {
            ui.set_min_size(video_avail);
            ui.allocate_ui_with_layout(
                video_avail,
                egui::Layout::centered_and_justified(egui::Direction::TopDown),
                |ui| {
                    ui.image(egui::load::SizedTexture::new(preview_tex_id, draw_size));
                },
            );
        });

    ui.add_space(4.0);
    // Transport bar
    ui.horizontal(|ui| {
        let tc = playback.playhead().format_timecode(fps);
        let dur_tc = total_dur.format_timecode(fps);
        ui.monospace(format!("{tc} / {dur_tc}"));
        ui.separator();

        if ui.button("|<").on_hover_text("Jump to Start").clicked() {
            playback.pause();
            playback.seek(kadr_core::Time::ZERO);
        }
        if ui
            .button("<|")
            .on_hover_text("Previous Frame (←)")
            .clicked()
        {
            playback.step_frames(-1);
        }
        let is_playing = matches!(playback.state(), PlaybackState::Playing { .. });
        let play_label = if is_playing { "|| Pause" } else { "> Play" };
        if ui
            .button(play_label)
            .on_hover_text("Play / Pause (Space)")
            .clicked()
        {
            playback.toggle_play();
        }
        if ui.button("|>").on_hover_text("Next Frame (→)").clicked() {
            playback.step_frames(1);
        }
        if ui.button(">|").on_hover_text("Jump to End").clicked() {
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
                .on_hover_text("Preview render resolution (Full / 1/2 / 1/4)");
        });
    });

    target_dims
}

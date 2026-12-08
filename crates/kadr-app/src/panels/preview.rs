use egui::{Color32, Vec2};
use kadr_core::Project;
use kadr_playback::{PlaybackEngine, PlaybackState};

/// Computes an aspect-preserving preview render target size bounded by both the physical
/// preview pane size and the project sequence resolution, quantized to 64px width buckets
/// so resizing panes does not thrash GPU target allocations.
pub fn compute_preview_target_dims(seq_w: u32, seq_h: u32, phys_w: u32, phys_h: u32) -> (u32, u32) {
    let sw = seq_w.max(2);
    let sh = seq_h.max(2);
    let req_w = phys_w.clamp(64, sw);
    let req_h = phys_h.clamp(64, sh);
    let scale = (req_w as f32 / sw as f32)
        .min(req_h as f32 / sh as f32)
        .min(1.0);
    if scale >= 0.92 {
        return (sw, sh);
    }
    let raw_w = ((sw as f32 * scale).ceil() as u32).max(64);
    let q_w = raw_w.div_ceil(64).saturating_mul(64).min(sw);
    let q_h = (((q_w as f64) * (sh as f64) / (sw as f64)).round() as u32).clamp(64, sh);
    ((q_w & !1).max(2), (q_h & !1).max(2))
}

pub fn show(
    ui: &mut egui::Ui,
    project: &Project,
    playback: &mut PlaybackEngine,
    preview_tex_id: egui::TextureId,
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
        });
    });

    target_dims
}

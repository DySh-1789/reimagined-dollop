use super::{AppAction, DragAssetPayload, DragTransitionPayload, PoolTab};
use egui::{Color32, Sense, TextureHandle, Vec2};
use kadr_core::{MediaId, Project, TransitionKind};
use std::collections::{HashMap, HashSet};

pub fn show(
    ui: &mut egui::Ui,
    project: &Project,
    thumbnails: &HashMap<MediaId, TextureHandle>,
    missing_media: &HashSet<MediaId>,
    active_tab: &mut PoolTab,
    actions: &mut Vec<AppAction>,
) {
    ui.horizontal(|ui| {
        ui.selectable_value(active_tab, PoolTab::Media, "Media");
        ui.selectable_value(active_tab, PoolTab::Transitions, "Transitions");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if *active_tab == PoolTab::Media && ui.button("+ Import").clicked() {
                actions.push(AppAction::OpenImportDialog);
            }
        });
    });
    ui.separator();

    match active_tab {
        PoolTab::Media => show_media_grid(ui, project, thumbnails, missing_media, actions),
        PoolTab::Transitions => show_transitions(ui),
    }
}

fn show_media_grid(
    ui: &mut egui::Ui,
    project: &Project,
    thumbnails: &HashMap<MediaId, TextureHandle>,
    missing_media: &HashSet<MediaId>,
    actions: &mut Vec<AppAction>,
) {
    if project.media.assets.is_empty() {
        ui.vertical_centered(|ui| {
            ui.add_space(28.0);
            ui.label("Drop video, audio, or image files here");
            ui.add_space(6.0);
            if ui.button("Import Media (Ctrl+I)").clicked() {
                actions.push(AppAction::OpenImportDialog);
            }
        });
        return;
    }

    let assets: Vec<&kadr_core::MediaAsset> = project.media.iter().collect();
    const ROW_H: f32 = 72.0;

    egui::ScrollArea::vertical().show_rows(ui, ROW_H, assets.len(), |ui, row_range| {
        let card_w = (ui.available_width() - 8.0).max(160.0);
        for asset in &assets[row_range] {
            let asset = *asset;
            let is_missing = missing_media.contains(&asset.id);
            let frame = egui::Frame::group(ui.style())
                .fill(if is_missing {
                    Color32::from_rgb(56, 26, 30)
                } else {
                    Color32::from_rgb(30, 33, 40)
                })
                .corner_radius(6.0);
            let resp = frame
                .show(ui, |ui| {
                    ui.set_width(card_w - 16.0);
                    ui.set_min_height(ROW_H - 14.0);
                    ui.horizontal(|ui| {
                        let thumb_size = Vec2::new(88.0, 50.0);
                        if let Some(tex) = thumbnails.get(&asset.id) {
                            ui.image(egui::load::SizedTexture::new(tex.id(), thumb_size));
                        } else {
                            let (rect, _) = ui.allocate_exact_size(thumb_size, Sense::hover());
                            ui.painter().rect_filled(
                                rect,
                                4.0,
                                if is_missing {
                                    Color32::from_rgb(82, 32, 36)
                                } else {
                                    Color32::from_rgb(42, 46, 56)
                                },
                            );
                        }
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.strong(&asset.name);
                                if is_missing {
                                    ui.colored_label(Color32::from_rgb(248, 113, 113), "[OFFLINE]");
                                }
                            });
                            let dur = asset.duration.format_timecode(project.settings.fps);
                            let badge = if asset.is_image {
                                "Image".to_string()
                            } else if let Some(v) = &asset.video {
                                format!("{}x{} · {:.0}fps", v.width, v.height, v.fps.as_f64())
                            } else if let Some(a) = &asset.audio {
                                format!("Audio · {} Hz", a.sample_rate)
                            } else {
                                "Media".to_string()
                            };
                            ui.small(format!("{dur} · {badge}"));
                            ui.horizontal(|ui| {
                                if ui.small_button("+ Add to Timeline").clicked() {
                                    actions.push(AppAction::AddAssetToTimeline {
                                        asset_id: asset.id,
                                        target_track: None,
                                        at_time: None,
                                    });
                                }
                                if is_missing
                                    && ui
                                        .small_button("Locate...")
                                        .on_hover_text(format!(
                                            "Missing file: {}",
                                            asset.path.display()
                                        ))
                                        .clicked()
                                {
                                    actions.push(AppAction::RelocateAsset(asset.id));
                                }
                            });
                        });
                    });
                })
                .response;

            if is_missing {
                resp.clone()
                    .on_hover_text(format!("File not found: {}", asset.path.display()));
            }

            let drag_resp = ui.interact(
                resp.rect,
                ui.make_persistent_id(("media_drag", asset.id)),
                Sense::drag(),
            );
            if drag_resp.drag_started() {
                drag_resp.dnd_set_drag_payload(DragAssetPayload(asset.id));
            }
            if drag_resp.dragged() {
                egui::Tooltip::always_open(
                    ui.ctx().clone(),
                    ui.layer_id(),
                    ui.make_persistent_id("media_drag_tip"),
                    egui::PopupAnchor::Pointer,
                )
                .show(|ui| {
                    ui.label(format!("Drop on timeline: {}", asset.name));
                });
            }
            ui.add_space(4.0);
        }
    });
}

fn show_transitions(ui: &mut egui::Ui) {
    ui.label("Drag a transition onto a clip junction on the timeline:");
    ui.add_space(8.0);
    let resp = egui::Frame::group(ui.style())
        .fill(Color32::from_rgb(36, 40, 52))
        .corner_radius(6.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width() - 12.0);
            ui.horizontal(|ui| {
                ui.colored_label(Color32::from_rgb(56, 189, 248), "><");
                ui.vertical(|ui| {
                    ui.strong("Cross Dissolve");
                    ui.small("Smooth linear-light A/B blend (requires clip handles)");
                });
            });
        })
        .response;

    let drag_resp = ui.interact(
        resp.rect,
        ui.make_persistent_id("transition_cross_dissolve"),
        Sense::drag(),
    );
    if drag_resp.drag_started() {
        drag_resp.dnd_set_drag_payload(DragTransitionPayload(TransitionKind::CrossDissolve));
    }
    if drag_resp.dragged() {
        egui::Tooltip::always_open(
            ui.ctx().clone(),
            ui.layer_id(),
            ui.make_persistent_id("tr_drag_tip"),
            egui::PopupAnchor::Pointer,
        )
        .show(|ui| {
            ui.label("Drop onto cut between two adjacent clips");
        });
    }
}

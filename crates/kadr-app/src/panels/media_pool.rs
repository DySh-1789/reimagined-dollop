use super::{AppAction, DragAssetPayload, DragTransitionPayload, PoolTab};
use crate::i18n::Language;
use egui::{Color32, CornerRadius, FontId, Pos2, Rect, Sense, Stroke, TextureHandle, Vec2};
use kadr_core::{MediaId, Project, Time, TransitionKind};
use kadr_media::{ProxyResolution, ProxyStatus};
use std::collections::{HashMap, HashSet};

#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut egui::Ui,
    project: &Project,
    thumbnails: &HashMap<MediaId, TextureHandle>,
    scrub_strips: &HashMap<MediaId, (TextureHandle, u32)>,
    proxy_statuses: &HashMap<MediaId, ProxyStatus>,
    missing_media: &HashSet<MediaId>,
    active_tab: &mut PoolTab,
    lang: Language,
    actions: &mut Vec<AppAction>,
) {
    // Lock used width so resizable Panel::left cannot creep on mouse movement.
    ui.take_available_width();
    ui.horizontal(|ui| {
        ui.selectable_value(active_tab, PoolTab::Media, lang.t("Media", "Медиа"));
        ui.selectable_value(
            active_tab,
            PoolTab::Transitions,
            lang.t("Transitions", "Переходы"),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if *active_tab == PoolTab::Media && ui.button(lang.t("+ Import", "+ Импорт")).clicked()
            {
                actions.push(AppAction::OpenImportDialog);
            }
        });
    });
    ui.separator();

    match active_tab {
        PoolTab::Media => show_media_grid(
            ui,
            project,
            thumbnails,
            scrub_strips,
            proxy_statuses,
            missing_media,
            lang,
            actions,
        ),
        PoolTab::Transitions => show_transitions(ui, lang),
    }
}

#[allow(clippy::too_many_arguments)]
fn show_media_grid(
    ui: &mut egui::Ui,
    project: &Project,
    thumbnails: &HashMap<MediaId, TextureHandle>,
    scrub_strips: &HashMap<MediaId, (TextureHandle, u32)>,
    proxy_statuses: &HashMap<MediaId, ProxyStatus>,
    missing_media: &HashSet<MediaId>,
    lang: Language,
    actions: &mut Vec<AppAction>,
) {
    if project.media.assets.is_empty() {
        ui.vertical_centered(|ui| {
            ui.add_space(28.0);
            ui.label(lang.t(
                "Drop video, audio, or image files here",
                "Перетащите видео, аудио или изображения сюда",
            ));
            ui.add_space(6.0);
            if ui
                .button(lang.t("Import Media (Ctrl+I)", "Импорт медиа (Ctrl+I)"))
                .clicked()
            {
                actions.push(AppAction::OpenImportDialog);
            }
        });
        return;
    }

    let assets: Vec<&kadr_core::MediaAsset> = project.media.iter().collect();
    const ROW_H: f32 = 76.0;

    egui::ScrollArea::vertical().show_rows(ui, ROW_H, assets.len(), |ui, row_range| {
        let card_w = (ui.available_width() - 8.0).max(120.0);
        for asset in &assets[row_range] {
            let asset = *asset;
            let is_missing = missing_media.contains(&asset.id);
            let proxy_status = proxy_statuses
                .get(&asset.id)
                .cloned()
                .unwrap_or(ProxyStatus::None);
            let is_video_clip = asset.video.is_some() && !asset.is_image;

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
                        // Thumbnail area with Hover Scrubbing for video assets
                        let thumb_size = Vec2::new(88.0, 50.0);
                        let (thumb_rect, thumb_resp) =
                            ui.allocate_exact_size(thumb_size, Sense::hover());
                        let painter = ui.painter().with_clip_rect(thumb_rect);
                        let mut scrubbed = false;
                        if is_video_clip
                            && !is_missing
                            && thumb_resp.hovered()
                            && let Some(ptr) = ui.ctx().pointer_hover_pos()
                            && thumb_rect.contains(ptr)
                            && let Some((strip_tex, count)) = scrub_strips.get(&asset.id)
                            && *count > 0
                        {
                            let frac = ((ptr.x - thumb_rect.left()) / thumb_rect.width().max(1.0))
                                .clamp(0.0, 0.9999);
                            let idx = (frac * (*count as f32)) as u32;
                            let u0 = idx as f32 / *count as f32;
                            let u1 = (idx + 1) as f32 / *count as f32;
                            painter.image(
                                strip_tex.id(),
                                thumb_rect,
                                Rect::from_min_max(Pos2::new(u0, 0.0), Pos2::new(u1, 1.0)),
                                Color32::WHITE,
                            );
                            let sx = thumb_rect.left() + frac * thumb_rect.width();
                            painter.line_segment(
                                [
                                    Pos2::new(sx, thumb_rect.top()),
                                    Pos2::new(sx, thumb_rect.bottom()),
                                ],
                                Stroke::new(1.5, Color32::from_rgb(56, 189, 248)),
                            );
                            let scrub_t =
                                Time::from_secs_f64(asset.duration.as_secs_f64() * (frac as f64));
                            let tc = scrub_t.format_timecode(project.settings.fps);
                            let badge_r = Rect::from_min_max(
                                Pos2::new(thumb_rect.left(), thumb_rect.bottom() - 13.0),
                                thumb_rect.max,
                            );
                            painter.rect_filled(
                                badge_r,
                                CornerRadius::ZERO,
                                Color32::from_rgba_unmultiplied(10, 12, 16, 195),
                            );
                            painter.text(
                                badge_r.center(),
                                egui::Align2::CENTER_CENTER,
                                tc,
                                FontId::monospace(8.5),
                                Color32::from_rgb(186, 230, 253),
                            );
                            scrubbed = true;
                        }
                        if !scrubbed {
                            if let Some(tex) = thumbnails.get(&asset.id) {
                                painter.image(
                                    tex.id(),
                                    thumb_rect,
                                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                    Color32::WHITE,
                                );
                            } else {
                                painter.rect_filled(
                                    thumb_rect,
                                    4.0,
                                    if is_missing {
                                        Color32::from_rgb(82, 32, 36)
                                    } else {
                                        Color32::from_rgb(42, 46, 56)
                                    },
                                );
                            }
                        }

                        // Proxy status pill in top-left of thumbnail
                        match &proxy_status {
                            ProxyStatus::Ready { resolution, .. } => {
                                let pill = Rect::from_min_size(
                                    thumb_rect.min + Vec2::new(2.0, 2.0),
                                    Vec2::new(42.0, 12.0),
                                );
                                painter.rect_filled(
                                    pill,
                                    CornerRadius::same(2),
                                    Color32::from_rgba_unmultiplied(16, 122, 74, 220),
                                );
                                painter.text(
                                    pill.center(),
                                    egui::Align2::CENTER_CENTER,
                                    format!("P {}", resolution.label()),
                                    FontId::monospace(8.0),
                                    Color32::WHITE,
                                );
                            }
                            ProxyStatus::Generating { progress, .. } => {
                                let pill = Rect::from_min_size(
                                    thumb_rect.min + Vec2::new(2.0, 2.0),
                                    Vec2::new(48.0, 12.0),
                                );
                                painter.rect_filled(
                                    pill,
                                    CornerRadius::same(2),
                                    Color32::from_rgba_unmultiplied(14, 116, 144, 225),
                                );
                                painter.text(
                                    pill.center(),
                                    egui::Align2::CENTER_CENTER,
                                    format!("P {:02.0}%", (*progress * 100.0).clamp(0.0, 99.0)),
                                    FontId::monospace(8.0),
                                    Color32::WHITE,
                                );
                            }
                            ProxyStatus::Failed(_) => {
                                let pill = Rect::from_min_size(
                                    thumb_rect.min + Vec2::new(2.0, 2.0),
                                    Vec2::new(38.0, 12.0),
                                );
                                painter.rect_filled(
                                    pill,
                                    CornerRadius::same(2),
                                    Color32::from_rgba_unmultiplied(185, 28, 28, 225),
                                );
                                painter.text(
                                    pill.center(),
                                    egui::Align2::CENTER_CENTER,
                                    "P ERR",
                                    FontId::monospace(8.0),
                                    Color32::WHITE,
                                );
                            }
                            ProxyStatus::None => {}
                        }

                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.strong(&asset.name);
                                if is_missing {
                                    ui.colored_label(
                                        Color32::from_rgb(248, 113, 113),
                                        lang.t("[OFFLINE]", "[НЕТ ФАЙЛА]"),
                                    );
                                }
                            });
                            let dur = asset.duration.format_timecode(project.settings.fps);
                            let badge = if asset.is_image {
                                lang.t("Image", "Изображение").to_string()
                            } else if let Some(v) = &asset.video {
                                format!("{}x{} · {:.0}fps", v.width, v.height, v.fps.as_f64())
                            } else if let Some(a) = &asset.audio {
                                format!("{} · {} Hz", lang.t("Audio", "Аудио"), a.sample_rate)
                            } else {
                                lang.t("Media", "Медиа").to_string()
                            };
                            ui.small(format!("{dur} · {badge}"));
                            ui.horizontal(|ui| {
                                if ui
                                    .small_button(lang.t("+ Timeline", "+ На таймлайн"))
                                    .clicked()
                                {
                                    actions.push(AppAction::AddAssetToTimeline {
                                        asset_id: asset.id,
                                        target_track: None,
                                        at_time: None,
                                    });
                                }
                                if is_missing
                                    && ui
                                        .small_button(lang.t("Locate...", "Найти..."))
                                        .on_hover_text(format!(
                                            "{}: {}",
                                            lang.t("Missing file", "Отсутствует файл"),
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
                resp.clone().on_hover_text(format!(
                    "{}: {}",
                    lang.t("File not found", "Файл не найден"),
                    asset.path.display()
                ));
            }

            let drag_resp = ui.interact(
                resp.rect,
                ui.make_persistent_id(("media_drag", asset.id)),
                Sense::click_and_drag(),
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
                    ui.label(format!(
                        "{}: {}",
                        lang.t("Drop on timeline", "Перетащите на таймлайн"),
                        asset.name
                    ));
                });
            }

            drag_resp.context_menu(|ui| {
                if ui
                    .button(lang.t("Add to Timeline", "Добавить на таймлайн"))
                    .clicked()
                {
                    actions.push(AppAction::AddAssetToTimeline {
                        asset_id: asset.id,
                        target_track: None,
                        at_time: None,
                    });
                    ui.close();
                }
                if is_video_clip && !is_missing {
                    ui.separator();
                    let generating = matches!(proxy_status, ProxyStatus::Generating { .. });
                    if ui
                        .add_enabled(
                            !generating,
                            egui::Button::new(
                                lang.t("Generate Proxy (720p)", "Создать прокси (720p)"),
                            ),
                        )
                        .clicked()
                    {
                        actions.push(AppAction::GenerateProxy(asset.id, ProxyResolution::P720));
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            !generating,
                            egui::Button::new(
                                lang.t("Generate Proxy (1080p)", "Создать прокси (1080p)"),
                            ),
                        )
                        .clicked()
                    {
                        actions.push(AppAction::GenerateProxy(asset.id, ProxyResolution::P1080));
                        ui.close();
                    }
                    if matches!(proxy_status, ProxyStatus::Ready { .. })
                        && ui
                            .button(lang.t("Delete Proxy", "Удалить прокси"))
                            .clicked()
                    {
                        actions.push(AppAction::DeleteProxy(asset.id));
                        ui.close();
                    }
                }
                ui.separator();
                if ui
                    .button(lang.t("Relocate Media...", "Указать новый путь..."))
                    .clicked()
                {
                    actions.push(AppAction::RelocateAsset(asset.id));
                    ui.close();
                }
            });

            ui.add_space(4.0);
        }
    });
}

fn show_transitions(ui: &mut egui::Ui, lang: Language) {
    ui.label(lang.t(
        "Drag a transition onto a clip junction on the timeline:",
        "Перетащите переход на стык двух клипов на таймлайне:",
    ));
    ui.add_space(8.0);
    egui::ScrollArea::vertical().show(ui, |ui| {
        for kind in TransitionKind::ALL {
            let resp = egui::Frame::group(ui.style())
                .fill(Color32::from_rgb(36, 40, 52))
                .corner_radius(6.0)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width() - 12.0);
                    ui.horizontal(|ui| {
                        ui.colored_label(Color32::from_rgb(56, 189, 248), "><");
                        ui.strong(kind.name());
                    });
                })
                .response;

            let drag_resp = ui.interact(
                resp.rect,
                ui.make_persistent_id(("transition_card", kind)),
                Sense::drag(),
            );
            if drag_resp.drag_started() {
                drag_resp.dnd_set_drag_payload(DragTransitionPayload(kind));
            }
            if drag_resp.dragged() {
                egui::Tooltip::always_open(
                    ui.ctx().clone(),
                    ui.layer_id(),
                    ui.make_persistent_id("tr_drag_tip"),
                    egui::PopupAnchor::Pointer,
                )
                .show(|ui| {
                    ui.label(format!(
                        "{}: {}",
                        lang.t("Drop onto cut", "Отпустите на стыке"),
                        kind.name()
                    ));
                });
            }
            ui.add_space(4.0);
        }
    });
}

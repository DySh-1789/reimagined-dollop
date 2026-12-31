use super::KadrApp;
use crate::dialogs::ai::AiDialogAction;
use crate::dialogs::export::{self, ExportDialogEvent};
use crate::icons;
use crate::panels::inspector::InspectorTab;
use crate::panels::{self, AppAction};
use crate::theme;
use crate::workspace::WorkspacePreset;
use egui::{Color32, CornerRadius, Margin, Pos2, Rect, RichText, Stroke, Vec2};
use kadr_core::{
    AddCaption, AddTrack, AspectPreset, CaptionCue, MarkerColor, MemoryBudgetPreset, Project,
    ReplaceCaptions, SetCaptionsTrackFlags, Time, TrackKind, UpdateMarker, load_project,
    remove_autosave,
};
use kadr_media::ProxyStatus;
use std::time::Duration;

impl KadrApp {
    pub(super) fn show_top_toolbar(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        ui_locked: bool,
        export_running: bool,
        actions: &mut Vec<AppAction>,
    ) {
        let lang = self.lang;
        egui::Panel::top("top_bar")
            .exact_size(36.0)
            .frame(
                egui::Frame::NONE
                    .fill(theme::BG_PANEL)
                    .stroke(Stroke::new(1.0, theme::BORDER_HAIRLINE))
                    .inner_margin(Margin::symmetric(10, 4)),
            )
            .show(ui, |ui| {
                ui.add_enabled_ui(!ui_locked, |ui| {
                    let full_rect = ui.available_rect_before_wrap();
                    let mut undo_steps = 0usize;
                    let mut redo_steps = 0usize;

                    ui.horizontal_centered(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;

                        // Brand emblem 'K' (Precision Film-Table vermilion square mark)
                        let (mark_rect, _) =
                            ui.allocate_exact_size(Vec2::new(20.0, 20.0), egui::Sense::hover());
                        ui.painter().rect_filled(
                            mark_rect,
                            CornerRadius::same(3),
                            theme::ACCENT_VERMILION,
                        );
                        ui.painter().text(
                            mark_rect.center(),
                            egui::Align2::CENTER_CENTER,
                            "K",
                            egui::FontId::proportional(12.5),
                            Color32::WHITE,
                        );

                        // 1. File menu
                        ui.menu_button(lang.t("File", "Файл"), |ui| {
                            ui.set_min_width(210.0);
                            if ui.button(lang.t("New Project", "Новый проект")).clicked()
                            {
                                self.session.join_autosave();
                                remove_autosave(self.session.project_path.as_deref());
                                self.reset_project_state(ctx, Project::new("Untitled"), None);
                                self.set_status(
                                    lang.t("New project created", "Создан новый проект"),
                                );
                                ui.close();
                            }
                            if ui
                                .button(lang.t("Open...  (Ctrl+O)", "Открыть...  (Ctrl+O)"))
                                .clicked()
                            {
                                self.open_project_dialog(ctx);
                                ui.close();
                            }
                            if ui
                                .button(lang.t("Save  (Ctrl+S)", "Сохранить  (Ctrl+S)"))
                                .clicked()
                            {
                                let _ = self.save_current_project(false);
                                ui.close();
                            }
                            if ui
                                .button(lang.t("Save As...", "Сохранить как..."))
                                .clicked()
                            {
                                let _ = self.save_current_project(true);
                                ui.close();
                            }
                            ui.separator();
                            if ui
                                .button(
                                    lang.t(
                                        "Import Media...  (Ctrl+I)",
                                        "Импорт медиа...  (Ctrl+I)",
                                    ),
                                )
                                .clicked()
                            {
                                actions.push(AppAction::OpenImportDialog);
                                ui.close();
                            }
                            if ui
                                .add_enabled(
                                    !export_running,
                                    egui::Button::new(
                                        lang.t("Export...  (Ctrl+E)", "Экспорт...  (Ctrl+E)"),
                                    ),
                                )
                                .clicked()
                            {
                                self.open_export_dialog();
                                ui.close();
                            }
                        });

                        // 2. Edit menu (includes Undo / Redo / History)
                        ui.menu_button(lang.t("Edit", "Правка"), |ui| {
                            ui.set_min_width(220.0);
                            if ui
                                .add_enabled(
                                    self.history.can_undo(),
                                    egui::Button::new(
                                        lang.t("Undo  (Ctrl+Z)", "Отменить  (Ctrl+Z)"),
                                    ),
                                )
                                .clicked()
                            {
                                if self.history.undo(&mut self.project) {
                                    self.sync_after_project_change();
                                }
                                ui.close();
                            }
                            if ui
                                .add_enabled(
                                    self.history.can_redo(),
                                    egui::Button::new(
                                        lang.t("Redo  (Ctrl+Shift+Z)", "Повторить  (Ctrl+Shift+Z)"),
                                    ),
                                )
                                .clicked()
                            {
                                if let Ok(true) = self.history.redo(&mut self.project) {
                                    self.sync_after_project_change();
                                }
                                ui.close();
                            }
                            ui.menu_button(lang.t("History", "История"), |ui| {
                                ui.set_min_width(210.0);
                                let undo_list: Vec<String> = self
                                    .history
                                    .undo_labels()
                                    .into_iter()
                                    .map(str::to_string)
                                    .collect();
                                let redo_list: Vec<String> = self
                                    .history
                                    .redo_labels()
                                    .into_iter()
                                    .map(str::to_string)
                                    .collect();
                                ui.strong(format!(
                                    "{} ({})",
                                    lang.t("Undo", "Отмена"),
                                    undo_list.len()
                                ));
                                if undo_list.is_empty() {
                                    ui.weak(lang.t("Empty", "Пусто"));
                                } else {
                                    egui::ScrollArea::vertical()
                                        .id_salt("menu_history_undo")
                                        .max_height(130.0)
                                        .show(ui, |ui| {
                                            for (idx, lbl) in undo_list.iter().rev().enumerate() {
                                                if ui.button(format!("← {lbl}")).clicked() {
                                                    undo_steps = idx + 1;
                                                    ui.close();
                                                }
                                            }
                                        });
                                }
                                ui.separator();
                                ui.strong(format!(
                                    "{} ({})",
                                    lang.t("Redo", "Повтор"),
                                    redo_list.len()
                                ));
                                if redo_list.is_empty() {
                                    ui.weak(lang.t("Empty", "Пусто"));
                                } else {
                                    egui::ScrollArea::vertical()
                                        .id_salt("menu_history_redo")
                                        .max_height(100.0)
                                        .show(ui, |ui| {
                                            for (idx, lbl) in redo_list.iter().rev().enumerate() {
                                                if ui.button(format!("→ {lbl}")).clicked() {
                                                    redo_steps = idx + 1;
                                                    ui.close();
                                                }
                                            }
                                        });
                                }
                            });
                            ui.separator();
                            if ui
                                .button(lang.t("Copy  (Ctrl+C)", "Копировать  (Ctrl+C)"))
                                .clicked()
                            {
                                actions.push(AppAction::CopySelected);
                                ui.close();
                            }
                            if ui
                                .button(lang.t("Paste  (Ctrl+V)", "Вставить  (Ctrl+V)"))
                                .clicked()
                            {
                                actions.push(AppAction::PasteAt(None));
                                ui.close();
                            }
                            if ui
                                .button(lang.t("Delete  (Del)", "Удалить  (Del)"))
                                .clicked()
                            {
                                actions.push(AppAction::DeleteSelected);
                                ui.close();
                            }
                            if ui
                                .button(lang.t("Ripple Delete  (Shift+Del)", "Удалить со сдвигом"))
                                .clicked()
                            {
                                actions.push(AppAction::RippleDeleteSelected);
                                ui.close();
                            }
                        });

                        // 3. Clip menu
                        ui.menu_button(lang.t("Clip", "Клип"), |ui| {
                            ui.set_min_width(210.0);
                            if ui
                                .button(
                                    lang.t("Split at Playhead  (S)", "Разрезать под курсором  (S)"),
                                )
                                .clicked()
                            {
                                self.split_selected_or_under_playhead();
                                ui.close();
                            }
                            if ui
                                .button(
                                    lang.t(
                                        "Copy Attributes  (Ctrl+Shift+C)",
                                        "Копировать атрибуты",
                                    ),
                                )
                                .clicked()
                            {
                                actions.push(AppAction::CopyClipAttributes);
                                ui.close();
                            }
                            if ui
                                .add_enabled(
                                    self.attr_clipboard.is_some(),
                                    egui::Button::new(lang.t(
                                        "Paste Attributes  (Ctrl+Shift+V)",
                                        "Вставить атрибуты",
                                    )),
                                )
                                .clicked()
                            {
                                actions.push(AppAction::PasteClipAttributes);
                                ui.close();
                            }
                            ui.separator();
                            if ui.button(lang.t("Detach Audio", "Отделить звук")).clicked()
                            {
                                self.detach_audio(None);
                                ui.close();
                            }
                            if ui
                                .button(lang.t("Remove Audio Only", "Удалить только звук"))
                                .clicked()
                            {
                                self.remove_audio_only(None);
                                ui.close();
                            }
                            if ui
                                .button(lang.t("Insert Freeze Frame", "Вставить стоп-кадр"))
                                .clicked()
                            {
                                self.insert_freeze_frame_at(
                                    None,
                                    None,
                                    None,
                                    Time::from_secs_f64(2.0),
                                );
                                ui.close();
                            }
                        });

                        // 4. Timeline menu
                        ui.menu_button(lang.t("Timeline", "Таймлайн"), |ui| {
                            ui.set_min_width(200.0);
                            if ui
                                .button(lang.t("Add Video Track (+V)", "Добавить видеодорожку"))
                                .clicked()
                            {
                                let n = self.project.timeline.video_tracks.len() + 1;
                                actions.push(AppAction::ExecuteCommand(Box::new(AddTrack::new(
                                    TrackKind::Video,
                                    format!("V{n}"),
                                ))));
                                ui.close();
                            }
                            if ui
                                .button(lang.t("Add Audio Track (+A)", "Добавить аудиодорожку"))
                                .clicked()
                            {
                                let n = self.project.timeline.audio_tracks.len() + 1;
                                actions.push(AppAction::ExecuteCommand(Box::new(AddTrack::new(
                                    TrackKind::Audio,
                                    format!("A{n}"),
                                ))));
                                ui.close();
                            }
                            if ui
                                .button(lang.t("Add Marker  (M)", "Добавить маркер  (M)"))
                                .clicked()
                            {
                                actions.push(AppAction::AddMarkerAt {
                                    time: self.playback.playhead(),
                                    clip_id: None,
                                });
                                ui.close();
                            }
                            ui.separator();
                            let mut snap = self.timeline_state.snap_enabled;
                            if ui
                                .checkbox(
                                    &mut snap,
                                    lang.t("Magnetic Snapping", "Магнитная привязка"),
                                )
                                .changed()
                            {
                                self.timeline_state.snap_enabled = snap;
                            }
                            let mut follow = self.timeline_state.follow_playhead;
                            if ui
                                .checkbox(
                                    &mut follow,
                                    lang.t("Follow Playhead", "Следовать за playhead"),
                                )
                                .changed()
                            {
                                self.timeline_state.follow_playhead = follow;
                            }
                        });

                        // 5. Subtitles menu
                        ui.menu_button(lang.t("Subtitles", "Субтитры"), |ui| {
                            ui.set_min_width(215.0);
                            if ui
                                .button(lang.t(
                                    "Open Subtitles & AI Panel",
                                    "Открыть панель субтитров и AI",
                                ))
                                .clicked()
                            {
                                actions.push(AppAction::OpenAiDialog);
                                ui.close();
                            }
                            if ui
                                .add_enabled(
                                    !self.project.timeline.captions_locked,
                                    egui::Button::new(lang.t(
                                        "Add Subtitle at Playhead",
                                        "Добавить субтитр под курсором",
                                    )),
                                )
                                .clicked()
                            {
                                let ph = self.playback.playhead();
                                let cue = CaptionCue::new(
                                    ph,
                                    ph + Time::from_secs_f64(2.5),
                                    lang.t("New subtitle", "Новый субтитр"),
                                );
                                let cid = cue.id;
                                actions.push(AppAction::ExecuteCommand(Box::new(AddCaption::new(
                                    cue,
                                ))));
                                actions.push(AppAction::FocusCaptionEditor(cid));
                                ui.close();
                            }
                            let mut visible = !self.project.timeline.captions_hidden;
                            if ui
                                .checkbox(
                                    &mut visible,
                                    lang.t("Show Subtitles in Preview", "Показывать субтитры"),
                                )
                                .changed()
                            {
                                actions.push(AppAction::ExecuteCommand(Box::new(
                                    SetCaptionsTrackFlags::new(Some(!visible), None),
                                )));
                            }
                            let mut locked = self.project.timeline.captions_locked;
                            if ui
                                .checkbox(
                                    &mut locked,
                                    lang.t("Lock Subtitles Track", "Заблокировать дорожку CC"),
                                )
                                .changed()
                            {
                                actions.push(AppAction::ExecuteCommand(Box::new(
                                    SetCaptionsTrackFlags::new(None, Some(locked)),
                                )));
                            }
                        });

                        // 6. View menu
                        ui.menu_button(lang.t("View", "Вид"), |ui| {
                            ui.set_min_width(190.0);
                            ui.checkbox(
                                &mut self.viewport.show_gizmos,
                                lang.t("Transform Gizmos", "Гизмо трансформации"),
                            );
                            ui.checkbox(
                                &mut self.viewport.show_safe_margins,
                                lang.t("Safe Margins", "Безопасные поля"),
                            );
                            ui.checkbox(
                                &mut self.viewport.show_rule_of_thirds,
                                lang.t("Rule of Thirds", "Правило третей"),
                            );
                            let mut bypass = self.playback.effects_bypass();
                            if ui
                                .checkbox(&mut bypass, lang.t("Bypass FX", "Обход эффектов (FX)"))
                                .changed()
                            {
                                actions.push(AppAction::ToggleEffectsBypass);
                            }
                            ui.separator();
                            let mut scopes_open = self.viewport.scopes.open;
                            if ui
                                .checkbox(&mut scopes_open, lang.t("Video Scopes", "Видеоскопы"))
                                .changed()
                            {
                                actions.push(AppAction::ToggleScopes);
                            }
                        });

                        // Right section: Export CTA (Vermilion #E85D3F) + Command Palette Ctrl+K
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let export_btn = egui::Button::new(
                                RichText::new(lang.t("Export", "Экспорт"))
                                    .strong()
                                    .size(12.0)
                                    .color(Color32::WHITE),
                            )
                            .fill(theme::ACCENT_VERMILION)
                            .stroke(Stroke::NONE)
                            .corner_radius(CornerRadius::same(3))
                            .min_size(Vec2::new(72.0, 24.0));
                            if ui
                                .add_enabled(!export_running, export_btn)
                                .on_hover_text(lang.t(
                                    "Export Video / Audio (Ctrl+E)",
                                    "Экспорт видео / аудио (Ctrl+E)",
                                ))
                                .clicked()
                            {
                                self.open_export_dialog();
                            }

                            let palette_col = if self.dialogs.command_palette.open {
                                theme::TEXT_PRIMARY
                            } else {
                                theme::TEXT_MUTED
                            };
                            let palette_btn = egui::Button::new(
                                RichText::new("    Ctrl+K").size(11.0).color(palette_col),
                            )
                            .fill(theme::BG_ELEVATED)
                            .stroke(Stroke::new(1.0, theme::BORDER_HAIRLINE))
                            .corner_radius(CornerRadius::same(3))
                            .min_size(Vec2::new(70.0, 24.0));
                            let palette_resp = ui.add(palette_btn);
                            icons::draw_search(
                                ui.painter(),
                                Pos2::new(
                                    palette_resp.rect.left() + 13.0,
                                    palette_resp.rect.center().y,
                                ),
                                10.5,
                                palette_col,
                            );
                            if palette_resp
                                .on_hover_text(
                                    lang.t("Command Palette (Ctrl+K)", "Палитра команд (Ctrl+K)"),
                                )
                                .clicked()
                            {
                                self.dialogs.command_palette.open_fresh();
                            }
                        });
                    });

                    // Center: Project filename (*.kdr + dirty dot) + joined Format & FPS popover pill
                    if full_rect.width() >= 760.0 {
                        let center_w = 340.0_f32.min((full_rect.width() * 0.36).max(200.0));
                        let center_rect = Rect::from_center_size(
                            full_rect.center(),
                            Vec2::new(center_w, full_rect.height()),
                        );
                        ui.scope_builder(egui::UiBuilder::new().max_rect(center_rect), |ui| {
                            ui.with_layout(
                                egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
                                |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        let display_name = if self.project.name.ends_with(".kadr") {
                                            self.project.name.clone()
                                        } else {
                                            format!("{}.kadr", self.project.name)
                                        };
                                        ui.label(
                                            RichText::new(display_name)
                                                .size(12.0)
                                                .color(theme::TEXT_PRIMARY),
                                        );
                                        if self.session.unsaved_changes {
                                            icons::inline_dot(ui, 6.0, theme::ACCENT_AMBER)
                                                .on_hover_text(lang.t(
                                                    "Unsaved changes",
                                                    "Есть несохранённые изменения",
                                                ));
                                        }

                                        let cur_dims = (
                                            self.project.settings.width,
                                            self.project.settings.height,
                                        );
                                        let fps_val = self.project.settings.fps.as_f64();
                                        let pill_text = format!(
                                            "{} · {:.0} fps",
                                            format_aspect_badge(cur_dims.0, cur_dims.1),
                                            fps_val
                                        );
                                        egui::Frame::NONE
                                            .fill(theme::BG_ELEVATED)
                                            .stroke(Stroke::new(1.0, theme::BORDER_HAIRLINE))
                                            .corner_radius(CornerRadius::same(3))
                                            .inner_margin(Margin::symmetric(6, 2))
                                            .show(ui, |ui| {
                                                ui.menu_button(
                                                    RichText::new(pill_text)
                                                        .size(11.0)
                                                        .color(theme::TEXT_MUTED),
                                                    |ui| {
                                                        ui.set_min_width(185.0);
                                                        ui.label(
                                                            RichText::new(format!(
                                                                "{}×{} · {:.2} fps",
                                                                cur_dims.0, cur_dims.1, fps_val
                                                            ))
                                                            .size(11.0)
                                                            .color(theme::TEXT_MUTED),
                                                        );
                                                        ui.separator();
                                                        for preset in AspectPreset::ALL {
                                                            let is_cur =
                                                                preset.dimensions() == cur_dims;
                                                            if ui
                                                                .selectable_label(
                                                                    is_cur,
                                                                    preset.name(),
                                                                )
                                                                .clicked()
                                                            {
                                                                actions.push(
                                                                    AppAction::ApplyAspectPreset(
                                                                        preset,
                                                                    ),
                                                                );
                                                                ui.close();
                                                            }
                                                        }
                                                    },
                                                );
                                            });
                                    });
                                },
                            );
                        });
                    }

                    if undo_steps > 0 {
                        let mut changed = false;
                        for _ in 0..undo_steps {
                            if self.history.undo(&mut self.project) {
                                changed = true;
                            } else {
                                break;
                            }
                        }
                        if changed {
                            self.sync_after_project_change();
                        }
                    } else if redo_steps > 0 {
                        let mut changed = false;
                        for _ in 0..redo_steps {
                            if let Ok(true) = self.history.redo(&mut self.project) {
                                changed = true;
                            } else {
                                break;
                            }
                        }
                        if changed {
                            self.sync_after_project_change();
                        }
                    }
                });
            });
    }

    fn show_workspace_rail(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, ui_locked: bool) {
        let lang = self.lang;
        egui::Panel::left("workspace_rail")
            .resizable(false)
            .exact_size(48.0)
            .show_separator_line(false)
            .frame(
                egui::Frame::NONE
                    .fill(theme::BG_PANEL)
                    .stroke(Stroke::new(1.0, theme::BORDER_HAIRLINE))
                    .inner_margin(Margin::symmetric(0, 6)),
            )
            .show(ui, |ui| {
                ui.add_enabled_ui(!ui_locked, |ui| {
                    let mut chosen_ws: Option<WorkspacePreset> = None;
                    ui.vertical_centered(|ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        for preset in WorkspacePreset::ALL {
                            let active = self.workspace == preset;
                            let (rect, resp) =
                                ui.allocate_exact_size(Vec2::new(46.0, 44.0), egui::Sense::click());
                            if resp.clicked() {
                                chosen_ws = Some(preset);
                            }

                            let painter = ui.painter();
                            if active {
                                painter.rect_filled(rect, CornerRadius::ZERO, theme::BG_ELEVATED);
                                // 3px left vermilion active bar (Precision Film-Table spec)
                                let bar = Rect::from_min_max(
                                    rect.min,
                                    Pos2::new(rect.left() + 3.0, rect.bottom()),
                                );
                                painter.rect_filled(
                                    bar,
                                    CornerRadius::ZERO,
                                    theme::ACCENT_VERMILION,
                                );
                            } else if resp.hovered() {
                                painter.rect_filled(
                                    rect,
                                    CornerRadius::ZERO,
                                    theme::BG_ELEVATED.gamma_multiply(0.55),
                                );
                            }

                            let icon_col = if active {
                                theme::TEXT_PRIMARY
                            } else if resp.hovered() {
                                theme::TEXT_PRIMARY.gamma_multiply(0.85)
                            } else {
                                theme::TEXT_MUTED
                            };
                            draw_rail_icon(
                                painter,
                                Pos2::new(rect.center().x, rect.top() + 16.0),
                                preset,
                                icon_col,
                            );
                            painter.text(
                                Pos2::new(rect.center().x, rect.bottom() - 9.0),
                                egui::Align2::CENTER_CENTER,
                                preset.rail_label(lang),
                                egui::FontId::proportional(10.0),
                                if active {
                                    theme::TEXT_PRIMARY
                                } else {
                                    theme::TEXT_MUTED
                                },
                            );

                            resp.on_hover_text(preset.label(lang));
                        }
                    });

                    if let Some(preset) = chosen_ws {
                        self.set_workspace(preset);
                    }

                    // Bottom of left rail: Settings gear menu + subtle live RAM/HW status dot
                    ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
                        ui.add_space(4.0);

                        // Mini status dot with hover diagnostics
                        let hw_lbl = self.playback.active_hw_backend().label();
                        let ram_lbl = self.perf.memory_preset.label();
                        let img_mb = self.playback.image_cache_bytes() as f64 / (1024.0 * 1024.0);
                        let aud_mb = self.playback.audio_cache_bytes() as f64 / (1024.0 * 1024.0);
                        let (dot_rect, dot_resp) =
                            ui.allocate_exact_size(Vec2::new(24.0, 14.0), egui::Sense::hover());
                        let dot_col = if self.dialogs.ai_dialog.is_running() {
                            theme::ACCENT_AMBER
                        } else {
                            theme::ACCENT_AUDIO
                        };
                        ui.painter().circle_filled(dot_rect.center(), 3.5, dot_col);
                        dot_resp.on_hover_text(format!(
                            "RAM: {ram_lbl}\nCache: {:.1} MB img / {:.1} MB audio\nHW: {hw_lbl}",
                            img_mb, aud_mb
                        ));

                        ui.add_space(2.0);

                        // Settings menu button (Language, RAM, VRAM, Proxies, HW Decode)
                        let gear_btn = egui::Button::new("")
                            .fill(Color32::TRANSPARENT)
                            .stroke(Stroke::NONE)
                            .min_size(Vec2::new(30.0, 28.0));
                        icons::icon_menu_button(
                            ui,
                            gear_btn,
                            theme::TEXT_MUTED,
                            |painter, center, col| {
                                icons::draw_gear(painter, center, 15.0, col);
                            },
                            |ui| {
                                ui.set_min_width(220.0);
                                ui.label(
                                    RichText::new(lang.t("Settings & Engine", "Настройки движка"))
                                        .size(12.0)
                                        .strong()
                                        .color(theme::TEXT_PRIMARY),
                                );
                                ui.separator();
                                if ui
                                    .button(format!(
                                        "{}: {} → {}",
                                        lang.t("Language", "Язык"),
                                        lang.short_label(),
                                        lang.toggle().short_label()
                                    ))
                                    .clicked()
                                {
                                    self.lang = self.lang.toggle();
                                    ui.close();
                                }
                                ui.separator();
                                let mut chosen_preset = self.perf.memory_preset;
                                ui.label(
                                    RichText::new(lang.t("RAM Budget", "Лимит ОЗУ"))
                                        .size(11.0)
                                        .color(theme::TEXT_MUTED),
                                );
                                for p in MemoryBudgetPreset::all() {
                                    ui.selectable_value(&mut chosen_preset, p, p.label());
                                }
                                if chosen_preset != self.perf.memory_preset {
                                    self.apply_memory_preset(ctx, chosen_preset);
                                }
                                ui.separator();
                                let mut vram_8bit = self.perf.compact_vram;
                                let supports_16f = self.compositor.context().supports_rgba16float;
                                if ui
                                    .add_enabled(
                                        supports_16f,
                                        egui::Checkbox::new(
                                            &mut vram_8bit,
                                            lang.t(
                                                "8-bit VRAM (Compact)",
                                                "8-бит VRAM (экономный)",
                                            ),
                                        ),
                                    )
                                    .changed()
                                {
                                    self.set_compact_vram(ctx, vram_8bit);
                                }
                                let mut proxies = self.perf.use_proxies;
                                if ui
                                    .checkbox(
                                        &mut proxies,
                                        lang.t("Use Editing Proxies", "Использовать прокси"),
                                    )
                                    .changed()
                                {
                                    self.set_use_proxies(proxies);
                                }
                                let mut hw_dec = self.perf.hw_decode_enabled;
                                let hw_label =
                                    format!("{} ({hw_lbl})", lang.t("HW Decode", "HW декодер"));
                                if ui.checkbox(&mut hw_dec, hw_label).changed() {
                                    self.set_hw_decode(hw_dec);
                                }
                            },
                        );
                    });
                });
            });
    }

    pub(super) fn show_workspace_panels(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        ui_locked: bool,
        actions: &mut Vec<AppAction>,
    ) {
        // 48px Left vertical mode rail spanning full height below the 36px header (Figure 1)
        self.show_workspace_rail(ui, ctx, ui_locked);

        // Bottom timeline
        let timeline_min_h = 140.0;
        let timeline_max_h = (ui.available_rect_before_wrap().height() * 0.75).max(timeline_min_h);
        let timeline_resp = egui::Panel::bottom("timeline_panel")
            .resizable(true)
            .default_size(300.0)
            .min_size(timeline_min_h)
            .max_size(timeline_max_h)
            .show_separator_line(true)
            .frame(egui::Frame::side_top_panel(&ctx.global_style()).fill(theme::BG_PANEL))
            .show(ui, |ui| {
                ui.add_enabled_ui(!ui_locked, |ui| {
                    panels::timeline::show(
                        ui,
                        &self.project,
                        &mut self.playback,
                        &self.media_caches.thumbnails,
                        &self.media_caches.waveforms,
                        &self.media_caches.missing_media,
                        &self.selected_clips,
                        self.selected_transition,
                        self.selected_title,
                        self.selected_caption,
                        self.edit_tool,
                        self.lang,
                        &mut self.timeline_state,
                        actions,
                    );
                });
            });
        let tl_resize_cursor = ctx.output(|o| {
            matches!(
                o.cursor_icon,
                egui::CursorIcon::ResizeVertical
                    | egui::CursorIcon::ResizeNorth
                    | egui::CursorIcon::ResizeSouth
            )
        });
        let tl_resize_active = tl_resize_cursor
            && ctx.input(|i| i.pointer.primary_down())
            && self.dialogs.export_dialog.is_none();
        let tl_resize_hovered =
            tl_resize_cursor && !tl_resize_active && self.dialogs.export_dialog.is_none();

        // Left Media Pool / Transitions (shown in Cut workspace)
        if self.workspace.show_media_pool() {
            let pool_max_w = (ui.available_rect_before_wrap().width() * 0.45).max(190.0);
            egui::Panel::left("media_pool_panel")
                .resizable(true)
                .default_size(256.0)
                .min_size(190.0)
                .max_size(pool_max_w)
                .frame(egui::Frame::side_top_panel(&ctx.global_style()).fill(theme::BG_PANEL))
                .show(ui, |ui| {
                    ui.add_enabled_ui(!ui_locked, |ui| {
                        panels::media_pool::show(
                            ui,
                            &self.project,
                            &self.media_caches.thumbnails,
                            &self.media_caches.scrub_strips,
                            &self.media_caches.proxy_statuses,
                            &self.media_caches.missing_media,
                            &mut self.pool_tab,
                            self.lang,
                            actions,
                        );
                    });
                });
        }

        let primary_selected = self.primary_selected_clip();
        let mut docked_ai_actions = Vec::new();

        // Right Contextual Inspector + Docked Subtitles & AI Panel
        if self.workspace.show_inspector() {
            let default_w = if self.ui_panels.inspector_tab == InspectorTab::Subtitles {
                320.0
            } else {
                290.0
            };
            let insp_max_w = (ui.available_rect_before_wrap().width() * 0.55).max(240.0);
            egui::Panel::right("inspector_panel")
                .resizable(true)
                .default_size(default_w)
                .min_size(240.0)
                .max_size(insp_max_w)
                .frame(egui::Frame::side_top_panel(&ctx.global_style()).fill(theme::BG_PANEL))
                .show(ui, |ui| {
                    ui.add_enabled_ui(!ui_locked, |ui| {
                        panels::inspector::show(
                            ui,
                            ctx,
                            &self.project,
                            self.playback.playhead(),
                            &self.selected_clips,
                            primary_selected,
                            self.selected_transition,
                            self.selected_title,
                            self.selected_caption,
                            self.attr_clipboard.is_some(),
                            &mut self.ui_panels.inspector_tab,
                            &mut self.ui_panels.captions_editor,
                            &mut self.dialogs.ai_dialog,
                            self.lang,
                            actions,
                            &mut docked_ai_actions,
                        );
                    });
                });
        }
        if !docked_ai_actions.is_empty() {
            self.apply_ai_actions(ctx, docked_ai_actions, false);
        }

        // Expanded VU Meter panel in Audio workspace (in other modes, inline horizontal VU sits in transport bar)
        if self.workspace.show_vu_meter() {
            let meter = self.playback.audio_meter();
            egui::Panel::right("vu_meter_panel")
                .resizable(false)
                .exact_size(76.0)
                .frame(
                    egui::Frame::side_top_panel(&ctx.global_style())
                        .fill(theme::BG_PANEL)
                        .inner_margin(Margin::symmetric(4, 6)),
                )
                .show(ui, |ui| {
                    panels::vu_meter::show(ui, &meter, true, self.lang);
                });
        }

        // Center GPU Preview + Single-Row Transport Bar
        let mut desired_preview_dims = self.viewport.preview_target_dims;
        let prev_preview_quality = self.viewport.preview_quality;
        let prev_muted = self.viewport.preview_muted;
        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(&ctx.global_style()).fill(theme::BG_CANVAS))
            .show(ui, |ui| {
                ui.add_enabled_ui(!ui_locked, |ui| {
                    let playhead = self.playback.playhead();
                    let active_cue = self.project.timeline.caption_at(playhead);
                    desired_preview_dims = panels::preview::show(
                        ui,
                        &self.project,
                        &mut self.playback,
                        self.viewport.preview_tex_id,
                        &mut self.viewport.preview_quality,
                        &mut self.viewport.preview_zoom,
                        &mut self.viewport.preview_muted,
                        primary_selected,
                        &mut self.viewport.show_gizmos,
                        &mut self.viewport.show_safe_margins,
                        &mut self.viewport.show_rule_of_thirds,
                        self.viewport.scopes.open,
                        &mut self.viewport.gizmo_state,
                        active_cue,
                        self.lang,
                        actions,
                    );
                });
            });
        if self.viewport.preview_muted != prev_muted {
            self.playback.set_preview_muted(self.viewport.preview_muted);
        }
        if self.viewport.preview_quality != prev_preview_quality {
            self.playback
                .set_decode_scale_div(self.viewport.preview_quality.decode_scale_div());
        } else if self.playback.is_fast_scrubbing() {
            let fps = self.project.settings.fps.as_f64().max(1.0);
            let target_ms = 1000.0 / fps;
            let avg_ms = ctx.input(|i| i.unstable_dt as f64 * 1000.0);
            let rec = self.playback.recommend_auto_decode_scale(avg_ms, target_ms);
            self.playback
                .set_decode_scale_div(rec.max(self.viewport.preview_quality.decode_scale_div()));
        } else {
            self.playback
                .set_decode_scale_div(self.viewport.preview_quality.decode_scale_div());
        }
        if desired_preview_dims != self.viewport.preview_target_dims {
            self.viewport.preview_target_dims = desired_preview_dims;
            ctx.request_repaint();
        }

        // Precision 1px hairline top resize highlight for timeline_panel
        let tl_rect = timeline_resp.response.rect;
        let divider_y = tl_rect.top();
        if tl_resize_active {
            ui.painter().hline(
                tl_rect.x_range(),
                divider_y,
                Stroke::new(2.0, theme::ACCENT_VERMILION),
            );
        } else if tl_resize_hovered {
            ui.painter().hline(
                tl_rect.x_range(),
                divider_y,
                Stroke::new(1.5, theme::ACCENT_VIDEO),
            );
        }
        let pill_col = if tl_resize_active {
            theme::ACCENT_VERMILION
        } else if tl_resize_hovered {
            theme::ACCENT_VIDEO
        } else {
            theme::BORDER_HAIRLINE
        };
        let pill_rect = Rect::from_center_size(
            Pos2::new(tl_rect.center().x, divider_y),
            Vec2::new(40.0, 2.5),
        );
        ui.painter()
            .rect_filled(pill_rect, CornerRadius::same(1), pill_col);
    }

    fn apply_ai_actions(
        &mut self,
        ctx: &egui::Context,
        ai_actions: Vec<AiDialogAction>,
        from_background_worker: bool,
    ) {
        let had_actions = !ai_actions.is_empty();
        for act in ai_actions {
            match act {
                AiDialogAction::ReplaceCaptions(cues) => {
                    let non_empty = !cues.is_empty();
                    self.execute_command(Box::new(ReplaceCaptions::new(cues)));
                    // Per spec Section 2.4: auto-collapse TinyASR workbench on completion
                    // so the subtitle cue table immediately takes center stage.
                    if from_background_worker && non_empty {
                        self.ui_panels.captions_editor.ai_expanded = false;
                    }
                }
                AiDialogAction::ApplyClipGain { clip_id, gain_db } => {
                    self.apply_clip_gain(clip_id, gain_db);
                }
                AiDialogAction::CutSilences { clip_id, intervals } => {
                    self.cut_clip_silences(clip_id, intervals);
                }
                AiDialogAction::ImportAudioFile(path) => {
                    self.import_paths(ctx, &[path]);
                }
                AiDialogAction::Status(msg) => self.set_status(msg),
            }
        }
        if had_actions {
            ctx.request_repaint();
        }
    }

    pub(super) fn show_modals(&mut self, ctx: &egui::Context, ui_locked: bool) {
        // Export modal: release playback caches & wait for background proxy/media workers BEFORE
        // spawning the export thread so export never hits double RAM/VRAM peaks on 4-8 GB systems.
        match export::show(
            ctx,
            &self.project,
            &mut self.dialogs.export_dialog,
            self.lang,
        ) {
            ExportDialogEvent::RequestStart => {
                self.playback.release_caches_for_export();
                self.media_workers
                    .cancel_for_export_and_wait(Duration::from_millis(500));
                self.media_caches
                    .proxy_statuses
                    .retain(|_, st| !matches!(st, ProxyStatus::Generating { .. }));
                self.dialogs.marker_edit = None;
                self.dialogs.command_palette.open = false;
                self.dialogs.ai_dialog.cancel_and_join();
                self.dialogs.ai_dialog.open = false;
                self.timeline_state.clear_interaction();
                self.viewport.gizmo_state.clear();
                if let Some(dlg) = &mut self.dialogs.export_dialog {
                    dlg.start_export(&self.project, ctx.clone());
                }
            }
            ExportDialogEvent::Finished {
                encoder_name,
                error,
            } => {
                self.playback.sync_project(&self.project);
                let assets_to_analyze: Vec<_> = self
                    .project
                    .media
                    .assets
                    .values()
                    .filter(|asset| {
                        if self.media_caches.missing_media.contains(&asset.id) {
                            return false;
                        }
                        let needs_thumb = (asset.video.is_some() || asset.is_image)
                            && !self.media_caches.thumbnails.contains_key(&asset.id);
                        let needs_scrub = asset.video.is_some()
                            && !asset.is_image
                            && !self.media_caches.scrub_strips.contains_key(&asset.id);
                        let needs_wave = asset.audio.is_some()
                            && !self.media_caches.waveforms.entries.contains_key(&asset.id);
                        needs_thumb || needs_scrub || needs_wave
                    })
                    .cloned()
                    .collect();
                for asset in assets_to_analyze {
                    self.spawn_asset_analysis(ctx.clone(), asset);
                }
                if let Some(err) = error {
                    self.set_status(format!(
                        "{}: {err}",
                        self.lang.t("Export failed", "Ошибка экспорта")
                    ));
                } else if let Some(enc) = encoder_name {
                    self.set_status(format!(
                        "{} ({enc})",
                        self.lang.t("Export finished", "Экспорт завершён")
                    ));
                }
            }
            ExportDialogEvent::Status(msg) => self.set_status(msg),
            ExportDialogEvent::None => {}
        }

        // Real-Time Video Scopes floating window (v0.6.0)
        if !ui_locked {
            self.viewport.scopes.show(ctx, self.lang);
        }

        // Command Palette modal (Ctrl+K)
        if !ui_locked {
            if let Some(cmd) = self.dialogs.command_palette.show(ctx, self.lang) {
                self.execute_palette_command(ctx, cmd);
            }
            if let Some(target) = self.dialogs.command_palette.pending_quick_jump.take() {
                let fps = self.project.settings.fps.as_f64().max(1.0);
                let cur = self.playback.playhead().as_secs_f64();
                let next_s = match target {
                    crate::dialogs::command_palette::QuickJumpTarget::AbsoluteSecs(s) => s,
                    crate::dialogs::command_palette::QuickJumpTarget::DeltaFrames(f) => {
                        cur + (f as f64) / fps
                    }
                    crate::dialogs::command_palette::QuickJumpTarget::DeltaSecs(s) => cur + s,
                };
                self.playback.seek(Time::from_secs_f64(next_s.max(0.0)));
            }
        }

        // Always poll background AI / Smart Audio / Download workers even when Subtitles tab isn't open
        if !ui_locked {
            let bg_ai_actions = self.dialogs.ai_dialog.poll_background(ctx, self.lang);
            if !bg_ai_actions.is_empty() {
                self.apply_ai_actions(ctx, bg_ai_actions, true);
            }
            self.dialogs.ai_dialog.show_help_window(ctx, self.lang);
        }

        // Marker edit modal (label & color; blocked while export/recovery lock is active)
        if !ui_locked && let Some(mut prompt) = self.dialogs.marker_edit.take() {
            let mut save_marker = false;
            let mut cancel_marker = false;
            let lang = self.lang;
            egui::Window::new(lang.t("Edit Marker", "Редактировать маркер"))
                .order(egui::Order::Foreground)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.set_min_width(300.0);
                    ui.horizontal(|ui| {
                        ui.label(lang.t("Label:", "Подпись:"));
                        let resp = ui.text_edit_singleline(&mut prompt.label);
                        if prompt.focus_input {
                            resp.request_focus();
                            prompt.focus_input = false;
                        }
                        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            cancel_marker = true;
                        } else if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))
                        {
                            save_marker = true;
                        }
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(lang.t("Color:", "Цвет:"));
                        for color in MarkerColor::ALL {
                            let [r, g, b] = color.rgb();
                            let swatch = Color32::from_rgb(r, g, b);
                            let selected = prompt.color == color;
                            let btn = egui::Button::new("")
                                .fill(swatch)
                                .min_size(egui::vec2(22.0, 20.0));
                            let resp = ui.add(btn).on_hover_text(color.name());
                            if selected {
                                let lum = 0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32;
                                let dot_col = if lum > 165.0 {
                                    Color32::from_rgb(20, 22, 26)
                                } else {
                                    Color32::WHITE
                                };
                                icons::draw_dot(ui.painter(), resp.rect.center(), 3.2, dot_col);
                            }
                            if resp.clicked() {
                                prompt.color = color;
                            }
                        }
                    });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button(lang.t("Save", "Сохранить")).clicked() {
                            save_marker = true;
                        }
                        if ui.button(lang.t("Cancel", "Отмена")).clicked() {
                            cancel_marker = true;
                        }
                    });
                });
            if save_marker {
                self.execute_command(Box::new(UpdateMarker::new(
                    prompt.marker_id,
                    None,
                    Some(prompt.label),
                    Some(prompt.color),
                )));
            } else if !cancel_marker {
                self.dialogs.marker_edit = Some(prompt);
            }
        }

        // Close confirmation modal (unsaved edits or active export)
        if self.dialogs.close_confirm_open {
            let mut close_now = false;
            let mut dismiss = false;
            let is_exporting = self.export_is_running();
            let lang = self.lang;
            egui::Window::new(if is_exporting {
                lang.t("Export In Progress", "Идёт экспорт")
            } else {
                lang.t("Unsaved Changes", "Несохранённые изменения")
            })
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_min_width(340.0);
                if is_exporting {
                    ui.label(lang.t(
                        "An export is currently running. Cancel it and quit?",
                        "Сейчас выполняется экспорт. Отменить его и выйти?",
                    ));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui
                            .button(lang.t("Cancel Export & Quit", "Отменить экспорт и выйти"))
                            .clicked()
                        {
                            if let Some(dlg) = &mut self.dialogs.export_dialog {
                                dlg.cancel_and_join();
                            }
                            close_now = true;
                        }
                        if ui
                            .button(lang.t("Keep Exporting", "Продолжить экспорт"))
                            .clicked()
                        {
                            dismiss = true;
                        }
                    });
                } else {
                    ui.label(lang.t(
                        "You have unsaved changes. Save before closing?",
                        "Есть несохранённые изменения. Сохранить перед выходом?",
                    ));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui
                            .button(lang.t("Save & Quit", "Сохранить и выйти"))
                            .clicked()
                            && self.save_current_project(false)
                        {
                            close_now = true;
                        }
                        if ui
                            .button(lang.t("Discard & Quit", "Выйти без сохранения"))
                            .clicked()
                        {
                            self.session.join_autosave();
                            self.session.unsaved_changes = false;
                            self.session.autosave_dirty = false;
                            remove_autosave(self.session.project_path.as_deref());
                            close_now = true;
                        }
                        if ui.button(lang.t("Cancel", "Отмена")).clicked() {
                            dismiss = true;
                        }
                    });
                }
            });
            if close_now {
                self.dialogs.close_confirm_open = false;
                self.session.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else if dismiss {
                self.dialogs.close_confirm_open = false;
            }
        }

        // Autosave recovery modal (on launch or opening a project with a newer .autosave)
        if let Some(prompt) = self.dialogs.recovery_prompt.take() {
            let mut decision: Option<bool> = None;
            let lang = self.lang;
            egui::Window::new(lang.t("Recover Autosave", "Восстановление автосохранения"))
                .order(egui::Order::Foreground)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.set_min_width(360.0);
                    ui.label(lang.t(
                        "A newer autosave file was found:",
                        "Найден более новый файл автосохранения:",
                    ));
                    ui.monospace(prompt.autosave_path.display().to_string());
                    ui.add_space(6.0);
                    ui.label(lang.t(
                        "Restore unsaved edits or discard the autosave?",
                        "Восстановить несохранённые правки или удалить автосохранение?",
                    ));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui
                            .button(lang.t("Recover Autosave", "Восстановить"))
                            .clicked()
                        {
                            decision = Some(true);
                        }
                        if ui.button(lang.t("Discard", "Отклонить")).clicked() {
                            decision = Some(false);
                        }
                    });
                });
            match decision {
                Some(true) => match load_project(&prompt.autosave_path) {
                    Ok(proj) => {
                        self.reset_project_state(ctx, proj, prompt.main_path);
                        self.mark_dirty();
                        self.set_status(self.lang.t(
                            "Recovered autosave — save project to keep changes",
                            "Автосохранение восстановлено — сохраните проект",
                        ));
                    }
                    Err(e) => self.set_status(format!(
                        "{}: {e}",
                        self.lang.t(
                            "Autosave load failed",
                            "Не удалось загрузить автосохранение"
                        )
                    )),
                },
                Some(false) => {
                    remove_autosave(prompt.main_path.as_deref());
                }
                None => {
                    self.dialogs.recovery_prompt = Some(prompt);
                }
            }
        }

        // Non-blocking status toast in bottom-right corner (2.5s with smooth fade-out)
        if let Some((msg, when)) = &self.viewport.status_msg {
            let age = when.elapsed().as_secs_f32();
            if age < 2.5 {
                theme::draw_toast_overlay(ctx, msg, age);
            } else {
                self.viewport.status_msg = None;
            }
        }
    }
}

fn format_aspect_badge(w: u32, h: u32) -> String {
    match (w, h) {
        (1920, 1080) => "16:9 · 1080p".to_string(),
        (3840, 2160) => "16:9 · 4K".to_string(),
        (1280, 720) => "16:9 · 720p".to_string(),
        (1080, 1920) => "9:16 · 1080p".to_string(),
        (1080, 1080) => "1:1 · 1080p".to_string(),
        (1440, 1080) => "4:3 · 1080p".to_string(),
        (2560, 1080) => "21:9 · 1080p".to_string(),
        _ => format!("{w}×{h}"),
    }
}

/// Crisp vector-painted icons for the 48px left workspace rail (Precision Film-Table).
fn draw_rail_icon(painter: &egui::Painter, center: Pos2, preset: WorkspacePreset, color: Color32) {
    let s = Stroke::new(1.4, color);
    match preset {
        WorkspacePreset::Edit => {
            // Filmstrip frame with sprocket ticks
            let r = Rect::from_center_size(center, Vec2::new(15.0, 12.0));
            painter.rect_stroke(r, CornerRadius::same(1), s, egui::StrokeKind::Inside);
            painter.line_segment(
                [
                    Pos2::new(r.left() + 3.5, r.top()),
                    Pos2::new(r.left() + 3.5, r.bottom()),
                ],
                Stroke::new(1.0, color),
            );
            painter.line_segment(
                [
                    Pos2::new(r.right() - 3.5, r.top()),
                    Pos2::new(r.right() - 3.5, r.bottom()),
                ],
                Stroke::new(1.0, color),
            );
            painter.line_segment(
                [
                    Pos2::new(r.left() + 3.5, center.y),
                    Pos2::new(r.right() - 3.5, center.y),
                ],
                Stroke::new(1.0, color),
            );
        }
        WorkspacePreset::Color => {
            // 3 interlocking color-grading wheels
            painter.circle_stroke(Pos2::new(center.x, center.y - 3.0), 4.0, s);
            painter.circle_stroke(Pos2::new(center.x - 3.5, center.y + 2.5), 4.0, s);
            painter.circle_stroke(Pos2::new(center.x + 3.5, center.y + 2.5), 4.0, s);
        }
        WorkspacePreset::Audio => {
            // 4-bar audio level / equalizer meter
            let heights = [6.0_f32, 12.0, 9.0, 5.0];
            for (i, h) in heights.iter().enumerate() {
                let x = center.x - 5.25 + i as f32 * 3.5;
                painter.line_segment(
                    [
                        Pos2::new(x, center.y + 6.0),
                        Pos2::new(x, center.y + 6.0 - *h),
                    ],
                    Stroke::new(1.8, color),
                );
            }
        }
        WorkspacePreset::TitlesAi => {
            // Rounded subtitle frame with two horizontal text lines
            let r = Rect::from_center_size(center, Vec2::new(16.0, 12.0));
            painter.rect_stroke(r, CornerRadius::same(2), s, egui::StrokeKind::Inside);
            painter.line_segment(
                [
                    Pos2::new(r.left() + 3.0, center.y - 1.5),
                    Pos2::new(r.right() - 3.0, center.y - 1.5),
                ],
                Stroke::new(1.3, color),
            );
            painter.line_segment(
                [
                    Pos2::new(r.left() + 3.0, center.y + 2.5),
                    Pos2::new(r.right() - 6.0, center.y + 2.5),
                ],
                Stroke::new(1.3, color),
            );
        }
    }
}

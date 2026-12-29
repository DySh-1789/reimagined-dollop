use super::KadrApp;
use crate::dialogs::ai::AiDialogAction;
use crate::dialogs::export::{self, ExportDialogEvent};
use crate::panels::{self, AppAction};
use crate::theme;
use crate::workspace::WorkspacePreset;
use egui::{Color32, CornerRadius, Margin, Pos2, RichText, Stroke, Vec2};
use kadr_core::{
    AspectPreset, MarkerColor, MemoryBudgetPreset, Project, RemoveCaption, ReplaceCaptions, Time,
    UpdateMarker, load_project, remove_autosave,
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
                    .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                    .inner_margin(Margin::symmetric(10, 4)),
            )
            .show(ui, |ui| {
                ui.add_enabled_ui(!ui_locked, |ui| {
                    let full_rect = ui.available_rect_before_wrap();
                    let mut undo_steps = 0usize;
                    let mut redo_steps = 0usize;

                    ui.horizontal_centered(|ui| {
                        // Left: Brand + File / Edit menus + project name + dirty dot + format badge
                        ui.label(
                            RichText::new("KADR")
                                .strong()
                                .size(12.5)
                                .color(theme::ACCENT_BLUE),
                        );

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
                            ui.separator();
                            ui.menu_button(
                                lang.t("Performance & Engine", "Производительность"),
                                |ui| {
                                    ui.set_min_width(220.0);
                                    let mut chosen_preset = self.perf.memory_preset;
                                    ui.label(
                                        RichText::new(lang.t("RAM Budget", "Лимит ОЗУ"))
                                            .small()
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
                                    let supports_16f =
                                        self.compositor.context().supports_rgba16float;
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
                                    let hw_label = format!(
                                        "{} ({})",
                                        lang.t("HW Decode", "HW декодер"),
                                        self.playback.active_hw_backend().label()
                                    );
                                    if ui.checkbox(&mut hw_dec, hw_label).changed() {
                                        self.set_hw_decode(hw_dec);
                                    }
                                },
                            );
                            if ui
                                .button(format!(
                                    "{}: {} -> {}",
                                    lang.t("Language", "Язык"),
                                    lang.short_label(),
                                    lang.toggle().short_label()
                                ))
                                .clicked()
                            {
                                self.lang = self.lang.toggle();
                                ui.close();
                            }
                        });

                        ui.menu_button(lang.t("Edit", "Правка"), |ui| {
                            ui.set_min_width(210.0);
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
                            ui.separator();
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
                            ui.separator();
                            if ui
                                .button(
                                    lang.t(
                                        "AI Studio & Smart Audio...",
                                        "AI-студия и умное аудио...",
                                    ),
                                )
                                .clicked()
                            {
                                actions.push(AppAction::OpenAiDialog);
                                ui.close();
                            }
                        });

                        ui.separator();

                        // Project name (truncated so it never collides with center tabs) + amber dirty dot
                        ui.add_sized(
                            Vec2::new(120.0_f32.min(full_rect.width() * 0.14).max(60.0), 20.0),
                            egui::Label::new(
                                RichText::new(&self.project.name)
                                    .size(12.0)
                                    .color(theme::TEXT_PRIMARY),
                            )
                            .truncate(),
                        );
                        if self.session.unsaved_changes {
                            ui.label(
                                RichText::new("•")
                                    .strong()
                                    .size(14.0)
                                    .color(theme::ACCENT_AMBER),
                            )
                            .on_hover_text(
                                lang.t("Unsaved changes", "Есть несохранённые изменения"),
                            );
                        }

                        // Clickable aspect/resolution badge (e.g. 16:9 · 1080p)
                        let cur_dims = (self.project.settings.width, self.project.settings.height);
                        let badge_text = format_aspect_badge(cur_dims.0, cur_dims.1);
                        ui.menu_button(
                            RichText::new(badge_text)
                                .size(11.0)
                                .color(theme::TEXT_MUTED),
                            |ui| {
                                ui.set_min_width(180.0);
                                ui.label(
                                    RichText::new(format!(
                                        "{}x{} · {:.0} fps",
                                        cur_dims.0,
                                        cur_dims.1,
                                        self.project.settings.fps.as_f64()
                                    ))
                                    .small()
                                    .color(theme::TEXT_MUTED),
                                );
                                ui.separator();
                                for preset in AspectPreset::ALL {
                                    let is_cur = preset.dimensions() == cur_dims;
                                    if ui.selectable_label(is_cur, preset.name()).clicked() {
                                        actions.push(AppAction::ApplyAspectPreset(preset));
                                        ui.close();
                                    }
                                }
                            },
                        );

                        // Inline workspace switcher fallback on narrow windows (< 960px)
                        if full_rect.width() < 960.0 {
                            ui.separator();
                            let mut inline_ws: Option<WorkspacePreset> = None;
                            egui::ComboBox::from_id_salt("narrow_workspace_combo")
                                .width(92.0)
                                .selected_text(self.workspace.label(lang))
                                .show_ui(ui, |ui| {
                                    for preset in WorkspacePreset::ALL {
                                        if ui
                                            .selectable_label(
                                                self.workspace == preset,
                                                preset.label(lang),
                                            )
                                            .clicked()
                                        {
                                            inline_ws = Some(preset);
                                        }
                                    }
                                });
                            if let Some(preset) = inline_ws {
                                self.set_workspace(preset);
                            }
                        }

                        // Right section: Export CTA + Undo/Redo + History + Ctrl+K pill
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let export_btn = egui::Button::new(
                                RichText::new(lang.t("Export", "Экспорт"))
                                    .strong()
                                    .size(11.5)
                                    .color(Color32::WHITE),
                            )
                            .fill(theme::ACCENT_BLUE)
                            .stroke(Stroke::new(1.0, theme::ACCENT_BLUE))
                            .corner_radius(CornerRadius::same(4))
                            .min_size(Vec2::new(66.0, 24.0));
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

                            // History dropdown
                            ui.menu_button(
                                RichText::new(lang.t("History", "История"))
                                    .size(11.0)
                                    .color(theme::TEXT_MUTED),
                                |ui| {
                                    ui.set_min_width(220.0);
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
                                        lang.t("Undo Stack", "Стек отмены"),
                                        undo_list.len()
                                    ));
                                    if undo_list.is_empty() {
                                        ui.weak(lang.t("Empty", "Пусто"));
                                    } else {
                                        egui::ScrollArea::vertical()
                                            .id_salt("history_undo_scroll")
                                            .max_height(150.0)
                                            .show(ui, |ui| {
                                                for (idx, lbl) in undo_list.iter().rev().enumerate()
                                                {
                                                    if ui.button(format!("<- {lbl}")).clicked() {
                                                        undo_steps = idx + 1;
                                                        ui.close();
                                                    }
                                                }
                                            });
                                    }

                                    ui.separator();
                                    ui.strong(format!(
                                        "{} ({})",
                                        lang.t("Redo Stack", "Стек повтора"),
                                        redo_list.len()
                                    ));
                                    if redo_list.is_empty() {
                                        ui.weak(lang.t("Empty", "Пусто"));
                                    } else {
                                        egui::ScrollArea::vertical()
                                            .id_salt("history_redo_scroll")
                                            .max_height(120.0)
                                            .show(ui, |ui| {
                                                for (idx, lbl) in redo_list.iter().rev().enumerate()
                                                {
                                                    if ui.button(format!("-> {lbl}")).clicked() {
                                                        redo_steps = idx + 1;
                                                        ui.close();
                                                    }
                                                }
                                            });
                                    }
                                },
                            );

                            let redo_enabled = self.history.can_redo();
                            let redo_resp = ui
                                .add_enabled(
                                    redo_enabled,
                                    egui::Button::new("").min_size(Vec2::new(24.0, 24.0)),
                                )
                                .on_hover_text(
                                    self.history
                                        .redo_label()
                                        .unwrap_or(lang.t("Nothing to redo", "Нечего повторять")),
                                );
                            {
                                let c = redo_resp.rect.center();
                                let col = if redo_enabled {
                                    theme::TEXT_PRIMARY
                                } else {
                                    theme::TEXT_MUTED
                                };
                                let s = Stroke::new(1.5, col);
                                ui.painter().line_segment(
                                    [
                                        Pos2::new(c.x - 4.5, c.y + 3.0),
                                        Pos2::new(c.x - 4.5, c.y - 1.5),
                                    ],
                                    s,
                                );
                                ui.painter().line_segment(
                                    [
                                        Pos2::new(c.x - 4.5, c.y - 1.5),
                                        Pos2::new(c.x + 4.5, c.y - 1.5),
                                    ],
                                    s,
                                );
                                ui.painter().line_segment(
                                    [
                                        Pos2::new(c.x + 1.5, c.y - 4.5),
                                        Pos2::new(c.x + 4.5, c.y - 1.5),
                                    ],
                                    s,
                                );
                                ui.painter().line_segment(
                                    [
                                        Pos2::new(c.x + 1.5, c.y + 1.5),
                                        Pos2::new(c.x + 4.5, c.y - 1.5),
                                    ],
                                    s,
                                );
                            }
                            if redo_resp.clicked()
                                && let Ok(true) = self.history.redo(&mut self.project)
                            {
                                self.sync_after_project_change();
                            }

                            let undo_enabled = self.history.can_undo();
                            let undo_resp = ui
                                .add_enabled(
                                    undo_enabled,
                                    egui::Button::new("").min_size(Vec2::new(24.0, 24.0)),
                                )
                                .on_hover_text(
                                    self.history
                                        .undo_label()
                                        .unwrap_or(lang.t("Nothing to undo", "Нечего отменять")),
                                );
                            {
                                let c = undo_resp.rect.center();
                                let col = if undo_enabled {
                                    theme::TEXT_PRIMARY
                                } else {
                                    theme::TEXT_MUTED
                                };
                                let s = Stroke::new(1.5, col);
                                ui.painter().line_segment(
                                    [
                                        Pos2::new(c.x + 4.5, c.y + 3.0),
                                        Pos2::new(c.x + 4.5, c.y - 1.5),
                                    ],
                                    s,
                                );
                                ui.painter().line_segment(
                                    [
                                        Pos2::new(c.x + 4.5, c.y - 1.5),
                                        Pos2::new(c.x - 4.5, c.y - 1.5),
                                    ],
                                    s,
                                );
                                ui.painter().line_segment(
                                    [
                                        Pos2::new(c.x - 1.5, c.y - 4.5),
                                        Pos2::new(c.x - 4.5, c.y - 1.5),
                                    ],
                                    s,
                                );
                                ui.painter().line_segment(
                                    [
                                        Pos2::new(c.x - 1.5, c.y + 1.5),
                                        Pos2::new(c.x - 4.5, c.y - 1.5),
                                    ],
                                    s,
                                );
                            }
                            if undo_resp.clicked() && self.history.undo(&mut self.project) {
                                self.sync_after_project_change();
                            }

                            if theme::pill_toggle(
                                ui,
                                "Ctrl+K",
                                self.dialogs.command_palette.open,
                                theme::ACCENT_BLUE,
                            )
                            .on_hover_text(
                                lang.t("Command Palette (Ctrl+K)", "Палитра команд (Ctrl+K)"),
                            )
                            .clicked()
                            {
                                self.dialogs.command_palette.open_fresh();
                            }
                        });
                    });

                    // Center: 4 segmented workspace tabs (Edit | Color | Audio | Titles & AI)
                    let mut chosen_ws: Option<WorkspacePreset> = None;
                    if full_rect.width() >= 960.0 {
                        let center_w = 360.0_f32.min((full_rect.width() * 0.38).max(240.0));
                        let center_rect = egui::Rect::from_center_size(
                            full_rect.center(),
                            Vec2::new(center_w, full_rect.height()),
                        );
                        ui.scope_builder(egui::UiBuilder::new().max_rect(center_rect), |ui| {
                            ui.with_layout(
                                egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
                                |ui| {
                                    egui::Frame::NONE
                                        .fill(theme::BG_CARD)
                                        .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                                        .corner_radius(CornerRadius::same(6))
                                        .inner_margin(Margin::same(2))
                                        .show(ui, |ui| {
                                            ui.spacing_mut().item_spacing.x = 2.0;
                                            ui.horizontal(|ui| {
                                                for preset in WorkspacePreset::ALL {
                                                    if theme::tab_button(
                                                        ui,
                                                        preset.label(lang),
                                                        self.workspace == preset,
                                                    )
                                                    .clicked()
                                                    {
                                                        chosen_ws = Some(preset);
                                                    }
                                                }
                                            });
                                        });
                                },
                            );
                        });
                    }
                    if let Some(preset) = chosen_ws {
                        self.set_workspace(preset);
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

    pub(super) fn show_workspace_panels(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        ui_locked: bool,
        actions: &mut Vec<AppAction>,
    ) {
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

        // Left Media Pool / Transitions (shown per workspace preset)
        if self.workspace.show_media_pool() {
            egui::Panel::left("media_pool_panel")
                .resizable(true)
                .default_size(270.0)
                .min_size(200.0)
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

        // Right Inspector (shown per workspace preset)
        if self.workspace.show_inspector() {
            egui::Panel::right("inspector_panel")
                .resizable(true)
                .default_size(275.0)
                .min_size(210.0)
                .frame(egui::Frame::side_top_panel(&ctx.global_style()).fill(theme::BG_PANEL))
                .show(ui, |ui| {
                    ui.add_enabled_ui(!ui_locked, |ui| {
                        panels::inspector::show(
                            ui,
                            &self.project,
                            self.playback.playhead(),
                            &self.selected_clips,
                            primary_selected,
                            self.selected_transition,
                            self.selected_title,
                            self.selected_caption,
                            self.attr_clipboard.is_some(),
                            &mut self.ui_panels.inspector_tab,
                            self.lang,
                            actions,
                        );
                    });
                });
        }

        // Real-Time Stereo VU / Peak Meter panel next to the preview
        if self.workspace.show_vu_meter() {
            let meter_w = if self.workspace.wide_vu_meter() {
                88.0
            } else {
                52.0
            };
            let meter = self.playback.audio_meter();
            egui::Panel::right("vu_meter_panel")
                .resizable(false)
                .exact_size(meter_w)
                .frame(
                    egui::Frame::side_top_panel(&ctx.global_style())
                        .fill(theme::BG_PANEL)
                        .inner_margin(egui::Margin::symmetric(4, 6)),
                )
                .show(ui, |ui| {
                    panels::vu_meter::show(ui, &meter, self.workspace.wide_vu_meter(), self.lang);
                });
        }

        // Center GPU Preview (with Transform Gizmos, Safe Margins, Rule of Thirds, Titles & Bypass)
        let mut desired_preview_dims = self.viewport.preview_target_dims;
        let prev_preview_quality = self.viewport.preview_quality;
        egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(&ctx.global_style()).fill(theme::BG_CANVAS))
            .show(ui, |ui| {
                ui.add_enabled_ui(!ui_locked, |ui| {
                    let playhead = self.playback.playhead();
                    let active_caption = self.project.timeline.caption_at(playhead);
                    desired_preview_dims = panels::preview::show(
                        ui,
                        &self.project,
                        &mut self.playback,
                        self.viewport.preview_tex_id,
                        &mut self.viewport.preview_quality,
                        primary_selected,
                        &mut self.viewport.show_gizmos,
                        &mut self.viewport.show_safe_margins,
                        &mut self.viewport.show_rule_of_thirds,
                        self.viewport.scopes.open,
                        &mut self.viewport.gizmo_state,
                        active_caption,
                        self.lang,
                        actions,
                    );
                });
            });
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

        // Highlight the top resize handle of timeline_panel so it stands out cleanly on hover/drag
        let tl_rect = timeline_resp.response.rect;
        let divider_y = tl_rect.top();
        if tl_resize_active {
            ui.painter().hline(
                tl_rect.x_range(),
                divider_y,
                egui::Stroke::new(3.0, theme::ACCENT_BLUE),
            );
        } else if tl_resize_hovered {
            ui.painter().hline(
                tl_rect.x_range(),
                divider_y,
                egui::Stroke::new(2.5, Color32::from_rgb(96, 165, 250)),
            );
        }
        let pill_col = if tl_resize_active {
            theme::ACCENT_BLUE
        } else if tl_resize_hovered {
            Color32::from_rgb(147, 197, 253)
        } else {
            Color32::from_rgb(76, 84, 102)
        };
        let pill_rect = egui::Rect::from_center_size(
            egui::pos2(tl_rect.center().x, divider_y),
            egui::vec2(44.0, 3.0),
        );
        ui.painter()
            .rect_filled(pill_rect, egui::CornerRadius::same(2), pill_col);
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

        // AI Studio, Smart Audio & Subtitles modal
        if !ui_locked {
            let primary_selected = self.primary_selected_clip();
            let ai_actions =
                self.dialogs
                    .ai_dialog
                    .show(ctx, &self.project, primary_selected, self.lang);
            let had_ai_actions = !ai_actions.is_empty();
            for act in ai_actions {
                match act {
                    AiDialogAction::ReplaceCaptions(cues) => {
                        self.execute_command(Box::new(ReplaceCaptions::new(cues)));
                    }
                    AiDialogAction::RemoveCaption(id) => {
                        self.execute_command(Box::new(RemoveCaption::new(id)));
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
            if had_ai_actions {
                ctx.request_repaint();
            }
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
                            let btn = egui::Button::new(if selected { "●" } else { " " })
                                .fill(swatch)
                                .min_size(egui::vec2(22.0, 20.0));
                            if ui.add(btn).on_hover_text(color.name()).clicked() {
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

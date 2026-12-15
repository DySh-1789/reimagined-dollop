use super::KadrApp;
use crate::dialogs::ai::AiDialogAction;
use crate::dialogs::export::{self, ExportDialogEvent};
use crate::panels::{self, AppAction};
use crate::workspace::WorkspacePreset;
use egui::Color32;
use kadr_core::{
    MarkerColor, MemoryBudgetPreset, Project, Rational, RemoveCaption, ReplaceCaptions,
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
            .frame(
                egui::Frame::side_top_panel(&ctx.global_style())
                    .fill(Color32::from_rgb(20, 22, 27)),
            )
            .show(ui, |ui| {
                ui.add_enabled_ui(!ui_locked, |ui| {
                    ui.horizontal(|ui| {
                        ui.strong(
                            egui::RichText::new("KADR").color(Color32::from_rgb(56, 189, 248)),
                        );
                        ui.separator();
                        if ui.button(lang.t("New", "Новый")).clicked() {
                            self.session.join_autosave();
                            remove_autosave(self.session.project_path.as_deref());
                            self.reset_project_state(ctx, Project::new("Untitled"), None);
                            self.set_status(lang.t("New project created", "Создан новый проект"));
                        }
                        if ui.button(lang.t("Open", "Открыть")).clicked() {
                            self.open_project_dialog(ctx);
                        }
                        if ui.button(lang.t("Save", "Сохранить")).clicked() {
                            let _ = self.save_current_project(false);
                        }
                        if ui.button(lang.t("Import", "Импорт")).clicked() {
                            actions.push(AppAction::OpenImportDialog);
                        }
                        ui.separator();
                        if ui
                            .add_enabled(
                                self.history.can_undo(),
                                egui::Button::new(lang.t("Undo", "Отмена")),
                            )
                            .on_hover_text(
                                self.history
                                    .undo_label()
                                    .unwrap_or(lang.t("Nothing to undo", "Нечего отменять")),
                            )
                            .clicked()
                            && self.history.undo(&mut self.project)
                        {
                            self.sync_after_project_change();
                        }
                        if ui
                            .add_enabled(
                                self.history.can_redo(),
                                egui::Button::new(lang.t("Redo", "Повтор")),
                            )
                            .on_hover_text(
                                self.history
                                    .redo_label()
                                    .unwrap_or(lang.t("Nothing to redo", "Нечего повторять")),
                            )
                            .clicked()
                            && let Ok(true) = self.history.redo(&mut self.project)
                        {
                            self.sync_after_project_change();
                        }
                        if ui
                            .button(lang.t("Split", "Разрез"))
                            .on_hover_text(
                                lang.t("Split at Playhead (S)", "Разрезать под курсором (S)"),
                            )
                            .clicked()
                        {
                            self.split_selected_or_under_playhead();
                        }
                        ui.separator();

                        // Workspace presets: Edit / Color / Audio / Export
                        for preset in WorkspacePreset::ALL {
                            if ui
                                .selectable_label(self.workspace == preset, preset.label(lang))
                                .clicked()
                            {
                                self.workspace = preset;
                                if preset == WorkspacePreset::Export
                                    && !export_running
                                    && self.dialogs.export_dialog.is_none()
                                {
                                    self.open_export_dialog();
                                }
                            }
                        }
                        ui.separator();

                        let seq_label = format!(
                            "{}x{} · {:.0}fps",
                            self.project.settings.width,
                            self.project.settings.height,
                            self.project.settings.fps.as_f64()
                        );
                        egui::ComboBox::from_id_salt("seq_preset")
                            .width(116.0)
                            .selected_text(seq_label)
                            .show_ui(ui, |ui| {
                                for (label, w, h, fps) in [
                                    ("1080p 30fps", 1920, 1080, Rational::fps(30, 1)),
                                    ("1080p 60fps", 1920, 1080, Rational::fps(60, 1)),
                                    ("4K 30fps", 3840, 2160, Rational::fps(30, 1)),
                                    ("720p 30fps", 1280, 720, Rational::fps(30, 1)),
                                    (
                                        "Vertical 9:16 (1080x1920)",
                                        1080,
                                        1920,
                                        Rational::fps(30, 1),
                                    ),
                                ] {
                                    if ui.selectable_label(false, label).clicked() {
                                        self.project.settings.width = w;
                                        self.project.settings.height = h;
                                        self.project.settings.fps = fps;
                                        self.viewport.last_rendered_hash = u64::MAX;
                                        self.viewport.last_rendered_rev = u64::MAX;
                                        self.mark_dirty();
                                        self.playback.sync_project(&self.project);
                                    }
                                }
                            });

                        let mut chosen_preset = self.perf.memory_preset;
                        egui::ComboBox::from_id_salt("ram_budget")
                            .width(96.0)
                            .selected_text(format!("RAM: {}", self.perf.memory_preset.short_label()))
                            .show_ui(ui, |ui| {
                                for p in MemoryBudgetPreset::all() {
                                    ui.selectable_value(&mut chosen_preset, p, p.label());
                                }
                            })
                            .response
                            .on_hover_text(lang.t(
                                "Cache & decoder worker memory budget",
                                "Лимит памяти кэша и декодеров",
                            ));
                        if chosen_preset != self.perf.memory_preset {
                            self.apply_memory_preset(ctx, chosen_preset);
                        }

                        let mut vram_8bit = self.perf.compact_vram;
                        let supports_16f = self.compositor.context().supports_rgba16float;
                        if ui
                            .add_enabled(
                                supports_16f,
                                egui::Checkbox::new(&mut vram_8bit, "8-bit"),
                            )
                            .on_hover_text(if supports_16f {
                                lang.t(
                                    "Use Rgba8UnormSrgb render targets (halves VRAM for <=2 GB iGPUs)",
                                    "8-битный рендер (вдвое меньше VRAM для iGPU <=2 ГБ)",
                                )
                            } else {
                                lang.t(
                                    "Adapter lacks float16 filtering; 8-bit VRAM mode active",
                                    "GPU не поддерживает float16; активен режим 8-bit VRAM",
                                )
                            })
                            .changed()
                        {
                            self.set_compact_vram(ctx, vram_8bit);
                        }

                        if ui
                            .selectable_label(
                                self.perf.use_proxies,
                                lang.t("Proxies", "Прокси"),
                            )
                            .on_hover_text(lang.t(
                                "Use generated editing proxies during playback (export always uses originals)",
                                "Использовать прокси при монтаже (экспорт всегда рендерит оригиналы)",
                            ))
                            .clicked()
                        {
                            self.set_use_proxies(!self.perf.use_proxies);
                        }

                        let hw_label = format!("HW: {}", self.playback.active_hw_backend().label());
                        if ui
                            .selectable_label(self.perf.hw_decode_enabled, hw_label)
                            .on_hover_text(lang.t(
                                "Toggle hardware video decoding (D3D11VA / VAAPI / CUDA / VideoToolbox with CPU fallback)",
                                "Аппаратное декодирование видео (D3D11VA / VAAPI / CUDA / VideoToolbox с откатом на CPU)",
                            ))
                            .clicked()
                        {
                            self.set_hw_decode(!self.perf.hw_decode_enabled);
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .button(
                                    egui::RichText::new(lang.t("Export MP4", "Экспорт MP4"))
                                        .strong(),
                                )
                                .clicked()
                                && !export_running
                            {
                                self.open_export_dialog();
                            }
                            if ui
                                .selectable_label(
                                    self.dialogs.ai_dialog.open,
                                    lang.t("AI & Captions", "AI и субтитры"),
                                )
                                .on_hover_text(lang.t(
                                    "Open AI Studio (Whisper subtitles, background removal, SRT/VTT)",
                                    "Открыть AI-модели и субтитры (Whisper, удаление фона, SRT/VTT)",
                                ))
                                .clicked()
                            {
                                actions.push(AppAction::OpenAiDialog);
                            }
                            if ui
                                .button(lang.short_label())
                                .on_hover_text(format!(
                                    "{}: {} — {}",
                                    lang.t("Language", "Язык"),
                                    lang.display_name(),
                                    lang.t(
                                        "click to switch EN / RU",
                                        "нажмите для переключения EN / RU"
                                    )
                                ))
                                .clicked()
                            {
                                self.lang = self.lang.toggle();
                            }
                            if ui
                                .button("Cmd")
                                .on_hover_text(lang.t(
                                    "Command Palette (Ctrl+Shift+P)",
                                    "Палитра команд (Ctrl+Shift+P)",
                                ))
                                .clicked()
                            {
                                self.dialogs.command_palette.open_fresh();
                            }
                            if let Some((msg, when)) = &self.viewport.status_msg {
                                if when.elapsed() < Duration::from_secs(5) {
                                    ui.colored_label(Color32::from_rgb(250, 204, 21), msg);
                                } else {
                                    self.viewport.status_msg = None;
                                }
                            }
                        });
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
        // Bottom timeline
        let timeline_min_h = 140.0;
        let timeline_max_h = (ui.available_rect_before_wrap().height() * 0.75).max(timeline_min_h);
        let timeline_resp = egui::Panel::bottom("timeline_panel")
            .resizable(true)
            .default_size(300.0)
            .min_size(timeline_min_h)
            .max_size(timeline_max_h)
            .show_separator_line(true)
            .frame(
                egui::Frame::side_top_panel(&ctx.global_style())
                    .fill(Color32::from_rgb(18, 20, 25)),
            )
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
                .frame(
                    egui::Frame::side_top_panel(&ctx.global_style())
                        .fill(Color32::from_rgb(22, 24, 30)),
                )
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
                .default_size(265.0)
                .min_size(200.0)
                .frame(
                    egui::Frame::side_top_panel(&ctx.global_style())
                        .fill(Color32::from_rgb(22, 24, 30)),
                )
                .show(ui, |ui| {
                    ui.add_enabled_ui(!ui_locked, |ui| {
                        panels::inspector::show(
                            ui,
                            &self.project,
                            self.playback.playhead(),
                            &self.selected_clips,
                            primary_selected,
                            self.selected_transition,
                            self.workspace,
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
                        .fill(Color32::from_rgb(18, 20, 25))
                        .inner_margin(egui::Margin::symmetric(4, 6)),
                )
                .show(ui, |ui| {
                    panels::vu_meter::show(ui, &meter, self.workspace.wide_vu_meter(), self.lang);
                });
        }

        // Center GPU Preview (with interactive Transform Gizmos & Safe Margins)
        let mut desired_preview_dims = self.viewport.preview_target_dims;
        let prev_preview_quality = self.viewport.preview_quality;
        egui::CentralPanel::default()
            .frame(
                egui::Frame::central_panel(&ctx.global_style()).fill(Color32::from_rgb(14, 15, 19)),
            )
            .show(ui, |ui| {
                ui.add_enabled_ui(!ui_locked, |ui| {
                    let playhead = self.playback.playhead();
                    let active_caption = self
                        .project
                        .timeline
                        .caption_at(playhead)
                        .map(|c| c.text.as_str());
                    desired_preview_dims = panels::preview::show(
                        ui,
                        &self.project,
                        &mut self.playback,
                        self.viewport.preview_tex_id,
                        &mut self.viewport.preview_quality,
                        primary_selected,
                        &mut self.viewport.show_gizmos,
                        &mut self.viewport.show_safe_margins,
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
                egui::Stroke::new(3.0, Color32::from_rgb(56, 189, 248)),
            );
        } else if tl_resize_hovered {
            ui.painter().hline(
                tl_rect.x_range(),
                divider_y,
                egui::Stroke::new(2.5, Color32::from_rgb(96, 165, 250)),
            );
        }
        let pill_col = if tl_resize_active {
            Color32::from_rgb(56, 189, 248)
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
        match export::show(ctx, &mut self.dialogs.export_dialog, self.lang) {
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
            ExportDialogEvent::Finished(enc_name) => {
                self.playback.sync_project(&self.project);
                if let Some(enc) = enc_name {
                    self.set_status(format!(
                        "{} ({enc})",
                        self.lang.t("Export finished", "Экспорт завершён")
                    ));
                }
            }
            ExportDialogEvent::None => {}
        }

        // Command Palette modal (Ctrl+Shift+P)
        if !ui_locked && let Some(cmd) = self.dialogs.command_palette.show(ctx, self.lang) {
            self.execute_palette_command(ctx, cmd);
        }

        // AI Studio & Subtitles modal
        if !ui_locked {
            let primary_selected = self.primary_selected_clip();
            let ai_actions =
                self.dialogs
                    .ai_dialog
                    .show(ctx, &self.project, primary_selected, self.lang);
            for act in ai_actions {
                match act {
                    AiDialogAction::ReplaceCaptions(cues) => {
                        self.execute_command(Box::new(ReplaceCaptions::new(cues)));
                    }
                    AiDialogAction::RemoveCaption(id) => {
                        self.execute_command(Box::new(RemoveCaption::new(id)));
                    }
                    AiDialogAction::Status(msg) => self.set_status(msg),
                }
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
    }
}

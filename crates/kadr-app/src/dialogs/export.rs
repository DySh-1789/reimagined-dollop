use kadr_core::{Project, format_youtube_chapters};
use kadr_export::{
    ExportHandle, ExportPreset, ExportProgress, ExportSettings, spawn_export_with_repaint,
};
use kadr_media::available_h264_encoders;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

fn cached_h264_encoders(preference: &[String]) -> Vec<String> {
    static CACHED: OnceLock<Mutex<HashMap<Vec<String>, Vec<String>>>> = OnceLock::new();
    let cache = CACHED.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(encoders) = guard.get(preference) {
            return encoders.clone();
        }
    }
    const MAX_ENCODER_CACHE_ENTRIES: usize = 8;
    let computed = available_h264_encoders(preference);
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= MAX_ENCODER_CACHE_ENTRIES {
        guard.clear();
    }
    guard.entry(preference.to_vec()).or_insert(computed).clone()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExportDialogEvent {
    None,
    /// Emitted when the user clicks "Start Export"; the caller must release playback caches and
    /// stop background media/proxy workers before invoking [`ExportDialogState::start_export`].
    RequestStart,
    Finished {
        encoder_name: Option<String>,
        error: Option<String>,
    },
    Status(String),
}

pub struct ExportDialogState {
    pub settings: ExportSettings,
    pub available_encoders: Vec<String>,
    pub selected_encoder: String,
    pub active_encoder_name: Option<String>,
    pub active_export: Option<ExportHandle>,
    pub last_progress: Option<ExportProgress>,
    was_running: bool,
}

impl ExportDialogState {
    pub fn new(project: &Project, compact_vram: bool, hw_decode: bool) -> Self {
        let default_out = std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(format!("{}.mp4", project.name.replace(' ', "_")));
        let mut settings = ExportSettings::from_project(project, default_out);
        settings.compact_vram = compact_vram;
        settings.hw_decode = hw_decode;
        let has_visible_captions =
            !project.timeline.captions.is_empty() && !project.timeline.captions_hidden;
        settings.export_srt_sidecar = has_visible_captions;
        settings.burn_in_captions =
            has_visible_captions && project.timeline.caption_appearance.burn_in_default;
        let encoders = cached_h264_encoders(&settings.encoder_preference);
        let selected_encoder = encoders
            .first()
            .cloned()
            .unwrap_or_else(|| "libx264".into());
        Self {
            settings,
            available_encoders: encoders,
            selected_encoder,
            active_encoder_name: None,
            active_export: None,
            last_progress: None,
            was_running: false,
        }
    }

    pub fn is_running(&self) -> bool {
        self.active_export
            .as_ref()
            .is_some_and(|h| !h.is_finished())
    }

    /// Spawns the background export thread after the caller has flushed playback caches and
    /// stopped competing media/proxy workers.
    pub fn start_export(&mut self, project: &Project, ctx: egui::Context) {
        if self.is_running() {
            return;
        }
        let expected_ext = if self.settings.audio_only_wav {
            "wav"
        } else {
            "mp4"
        };
        let ext_matches = self
            .settings
            .output_path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case(expected_ext));
        if !ext_matches && !self.settings.output_path.as_os_str().is_empty() {
            self.settings.output_path.set_extension(expected_ext);
        }
        let mut cfg = self.settings.clone();
        let mut pref = vec![self.selected_encoder.clone()];
        for e in &self.settings.encoder_preference {
            if e != &self.selected_encoder {
                pref.push(e.clone());
            }
        }
        cfg.encoder_preference = pref;
        self.active_encoder_name = None;
        self.last_progress = None;
        let on_progress: Arc<dyn Fn() + Send + Sync> = Arc::new(move || ctx.request_repaint());
        self.active_export = Some(spawn_export_with_repaint(
            project.clone(),
            cfg,
            Some(on_progress),
        ));
        self.was_running = true;
    }

    pub fn cancel_and_join(&mut self) {
        if let Some(handle) = self.active_export.take() {
            handle.request_cancel();
            let _ = handle.join();
        }
        self.was_running = false;
    }
}

impl Drop for ExportDialogState {
    fn drop(&mut self) {
        self.cancel_and_join();
    }
}

pub fn show(
    ctx: &egui::Context,
    project: &Project,
    state: &mut Option<ExportDialogState>,
    lang: crate::i18n::Language,
) -> ExportDialogEvent {
    let Some(dlg) = state.as_mut() else {
        return ExportDialogEvent::None;
    };

    let finished = dlg
        .active_export
        .as_ref()
        .is_some_and(ExportHandle::is_finished);

    if finished {
        if let Some(mut handle) = dlg.active_export.take() {
            let join_res = handle.join_ref();
            while let Ok(p) = handle.progress_rx.try_recv() {
                if let Some(ref enc) = p.encoder_name {
                    dlg.active_encoder_name = Some(enc.clone());
                }
                dlg.last_progress = Some(p);
            }
            if let Err(err) = join_res {
                let already_recorded = dlg
                    .last_progress
                    .as_ref()
                    .and_then(|p| p.error.as_ref())
                    .is_some();
                if !already_recorded {
                    let prev = dlg.last_progress.as_ref();
                    dlg.last_progress = Some(ExportProgress {
                        current_frame: prev.map_or(0, |p| p.current_frame),
                        total_frames: prev.map_or(1, |p| p.total_frames),
                        fraction: prev.map_or(0.0, |p| p.fraction),
                        eta_secs: 0.0,
                        encoder_name: dlg.active_encoder_name.clone(),
                        done: true,
                        error: Some(err.to_string()),
                    });
                }
            }
        }
    } else if let Some(handle) = &dlg.active_export {
        while let Ok(p) = handle.progress_rx.try_recv() {
            if let Some(ref enc) = p.encoder_name {
                dlg.active_encoder_name = Some(enc.clone());
            }
            dlg.last_progress = Some(p);
        }
    }

    let is_running = dlg.active_export.is_some();
    let mut event = ExportDialogEvent::None;
    if dlg.was_running && !is_running {
        dlg.was_running = false;
        let err = dlg.last_progress.as_ref().and_then(|p| p.error.clone());
        event = ExportDialogEvent::Finished {
            encoder_name: if err.is_some() {
                None
            } else {
                dlg.active_encoder_name.clone()
            },
            error: err,
        };
    }
    if is_running {
        // Export thread wakes the UI immediately on throttled progress/completion/error events;
        // keep a low-frequency 500ms fallback only to observe unexpected thread termination.
        ctx.request_repaint_after(std::time::Duration::from_millis(500));
    }

    let mut close_requested = false;
    let win_title = if dlg.settings.audio_only_wav {
        lang.t("Export Audio (WAV)", "Экспорт аудио (WAV)")
    } else {
        lang.t("Export Video (MP4)", "Экспорт видео (MP4)")
    };
    egui::Window::new(win_title)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            ui.set_min_width(450.0);
            ui.weak(lang.t(
                "Final export always renders from original full-resolution source files.",
                "Финальный экспорт всегда использует оригинальные исходные файлы.",
            ));
            ui.add_space(4.0);
            ui.add_enabled_ui(!is_running, |ui| {
                egui::Grid::new("export_grid")
                    .num_columns(2)
                    .spacing([12.0, 8.0])
                    .show(ui, |ui| {
                        ui.label(lang.t("Preset:", "Пресет:"));
                        egui::ComboBox::from_id_salt("export_preset")
                            .width(260.0)
                            .selected_text(dlg.settings.preset.name())
                            .show_ui(ui, |ui| {
                                for &p in ExportPreset::ALL {
                                    if ui
                                        .selectable_label(dlg.settings.preset == p, p.name())
                                        .clicked()
                                    {
                                        if p == ExportPreset::Custom {
                                            dlg.settings.preset = ExportPreset::Custom;
                                            dlg.settings.audio_only_wav = false;
                                        } else {
                                            p.apply(&mut dlg.settings);
                                        }
                                        if dlg.settings.audio_only_wav {
                                            dlg.settings.output_path.set_extension("wav");
                                        } else {
                                            dlg.settings.output_path.set_extension("mp4");
                                        }
                                    }
                                }
                            });
                        ui.end_row();

                        if !dlg.settings.audio_only_wav {
                            ui.label(lang.t("Resolution:", "Разрешение:"));
                            ui.horizontal(|ui| {
                                let mut w = dlg.settings.width as i32;
                                let mut h = dlg.settings.height as i32;
                                if ui
                                    .add(egui::DragValue::new(&mut w).range(64..=7680))
                                    .changed()
                                {
                                    dlg.settings.width = (w as u32) & !1;
                                    dlg.settings.preset = ExportPreset::Custom;
                                }
                                ui.label("x");
                                if ui
                                    .add(egui::DragValue::new(&mut h).range(64..=4320))
                                    .changed()
                                {
                                    dlg.settings.height = (h as u32) & !1;
                                    dlg.settings.preset = ExportPreset::Custom;
                                }
                            });
                            ui.end_row();

                            ui.label(lang.t("Encoder:", "Кодировщик:"));
                            egui::ComboBox::from_id_salt("export_encoder")
                                .selected_text(&dlg.selected_encoder)
                                .show_ui(ui, |ui| {
                                    for enc in &dlg.available_encoders {
                                        ui.selectable_value(
                                            &mut dlg.selected_encoder,
                                            enc.clone(),
                                            enc,
                                        );
                                    }
                                });
                            ui.end_row();

                            ui.label(lang.t("Quality (CRF):", "Качество (CRF):"));
                            let mut crf = dlg.settings.crf as i32;
                            if ui.add(egui::Slider::new(&mut crf, 12..=32)).changed() {
                                dlg.settings.crf = crf as u8;
                            }
                            ui.end_row();

                            ui.label(lang.t("GPU Target:", "GPU режим:"));
                            ui.checkbox(
                                &mut dlg.settings.compact_vram,
                                lang.t(
                                    "8-bit sRGB compositing (lower VRAM for iGPU)",
                                    "8-бит sRGB композитинг (меньше VRAM для iGPU)",
                                ),
                            );
                            ui.end_row();

                            ui.label(lang.t("HW Decode:", "HW декодер:"));
                            ui.checkbox(
                                &mut dlg.settings.hw_decode,
                                lang.t(
                                    "Hardware video decoding (D3D11VA / VAAPI / CUDA / VideoToolbox)",
                                    "Аппаратное декодирование (D3D11VA / VAAPI / CUDA / VideoToolbox)",
                                ),
                            );
                            ui.end_row();
                        }

                        ui.label(lang.t("Subtitles:", "Субтитры:"));
                        let cue_count = project.timeline.captions.len();
                        let has_captions = cue_count > 0;
                        if !has_captions {
                            dlg.settings.export_srt_sidecar = false;
                            dlg.settings.export_ass_sidecar = false;
                            dlg.settings.burn_in_captions = false;
                        } else if project.timeline.captions_hidden {
                            dlg.settings.burn_in_captions = false;
                        }
                        ui.horizontal(|ui| {
                            ui.add_enabled_ui(has_captions, |ui| {
                                ui.checkbox(
                                    &mut dlg.settings.export_srt_sidecar,
                                    lang.t("Export .srt", "Экспорт .srt"),
                                );
                                ui.checkbox(
                                    &mut dlg.settings.export_ass_sidecar,
                                    lang.t("Export .ass", "Экспорт .ass"),
                                )
                                .on_hover_text(lang.t(
                                    "Exports styled .ass using the active caption preset",
                                    "Экспортирует стилизованный .ass с текущим пресетом субтитров",
                                ));
                                if !dlg.settings.audio_only_wav {
                                    let burn_enabled = !project.timeline.captions_hidden;
                                    ui.add_enabled(
                                        burn_enabled,
                                        egui::Checkbox::new(
                                            &mut dlg.settings.burn_in_captions,
                                            lang.t("Burn-in", "Вжечь в видео"),
                                        ),
                                    )
                                    .on_hover_text(lang.t(
                                        "Render active subtitle style directly into exported video frames",
                                        "Вжечь активный стиль субтитров прямо в кадры экспортируемого видео",
                                    ))
                                    .on_disabled_hover_text(lang.t(
                                        "Captions track is hidden (unmute CC lane to burn in)",
                                        "Дорожка субтитров скрыта (включите дорожку CC для вжигания)",
                                    ));
                                }
                            });
                            ui.weak(format!("({cue_count})"));
                        });
                        ui.end_row();

                        ui.label(lang.t("Chapters:", "Главы:"));
                        ui.horizontal(|ui| {
                            if ui
                                .button(lang.t(
                                    "Copy YouTube Chapters",
                                    "Копировать главы YouTube",
                                ))
                                .on_hover_text(lang.t(
                                    "Copies timeline markers formatted as YouTube chapters to clipboard",
                                    "Копирует маркеры таймлайна в формате глав YouTube в буфер обмена",
                                ))
                                .clicked()
                            {
                                let chapters = format_youtube_chapters(&project.timeline);
                                if chapters.trim().is_empty() {
                                    event = ExportDialogEvent::Status(
                                        lang.t(
                                            "No timeline markers to export as YouTube chapters",
                                            "Нет маркеров на таймлайне для глав YouTube",
                                        )
                                        .to_string(),
                                    );
                                } else {
                                    ui.ctx().copy_text(chapters);
                                    event = ExportDialogEvent::Status(
                                        lang.t(
                                            "YouTube chapters copied to clipboard",
                                            "Главы YouTube скопированы в буфер обмена",
                                        )
                                        .to_string(),
                                    );
                                }
                            }
                            ui.weak(format!(
                                "({} {})",
                                project.timeline.markers.len(),
                                lang.t("markers", "марк.")
                            ));
                        });
                        ui.end_row();

                        ui.label(lang.t("Output File:", "Выходной файл:"));
                        ui.horizontal(|ui| {
                            let mut path_str =
                                dlg.settings.output_path.to_string_lossy().into_owned();
                            if ui.text_edit_singleline(&mut path_str).changed() {
                                dlg.settings.output_path = PathBuf::from(path_str);
                            }
                            if ui.button(lang.t("Browse...", "Обзор...")).clicked() {
                                let fallback_name = if dlg.settings.audio_only_wav {
                                    "export.wav"
                                } else {
                                    "export.mp4"
                                };
                                let file_name = dlg
                                    .settings
                                    .output_path
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .filter(|n| !n.is_empty())
                                    .unwrap_or(fallback_name);
                                let mut dialog = if dlg.settings.audio_only_wav {
                                    rfd::FileDialog::new()
                                        .add_filter("WAV Audio", &["wav"])
                                        .set_file_name(file_name)
                                } else {
                                    rfd::FileDialog::new()
                                        .add_filter("MP4 Video", &["mp4"])
                                        .set_file_name(file_name)
                                };
                                if let Some(parent) = dlg
                                    .settings
                                    .output_path
                                    .parent()
                                    .filter(|p| !p.as_os_str().is_empty())
                                {
                                    dialog = dialog.set_directory(parent);
                                }
                                if let Some(p) = dialog.save_file() {
                                    dlg.settings.output_path = p;
                                }
                            }
                        });
                        ui.end_row();
                    });
            });

            if let Some(ref enc) = dlg.active_encoder_name {
                ui.add_space(4.0);
                let fallback = enc != &dlg.selected_encoder || enc == "libopenh264";
                let msg = if enc != &dlg.selected_encoder {
                    format!(
                        "{}: {enc} ({} {})",
                        lang.t("Active encoder", "Активный кодировщик"),
                        lang.t("fallback from", "фолбэк с"),
                        dlg.selected_encoder
                    )
                } else {
                    format!("{}: {enc}", lang.t("Active encoder", "Активный кодировщик"))
                };
                if fallback {
                    ui.colored_label(egui::Color32::from_rgb(250, 204, 21), msg);
                } else {
                    ui.small(msg);
                }
            }

            ui.separator();
            if let Some(prog) = &dlg.last_progress {
                let enc_suffix = dlg
                    .active_encoder_name
                    .as_deref()
                    .map(|e| format!(" ({e})"))
                    .unwrap_or_default();
                ui.add(
                    egui::ProgressBar::new(prog.fraction)
                        .show_percentage()
                        .text(if prog.error.is_some() {
                            lang.t("Export Failed", "Ошибка экспорта").to_string()
                        } else if prog.done {
                            format!(
                                "{}{enc_suffix}!",
                                lang.t("Export Complete", "Экспорт завершён")
                            )
                        } else {
                            format!(
                                "{} {}/{} (ETA {:.1}s)",
                                lang.t("Frame", "Кадр"),
                                prog.current_frame,
                                prog.total_frames,
                                prog.eta_secs
                            )
                        }),
                );
                if let Some(err) = &prog.error {
                    ui.add_space(4.0);
                    ui.colored_label(
                        egui::Color32::from_rgb(248, 113, 113),
                        format!("{}: {err}", lang.t("Error", "Ошибка")),
                    );
                }
            }

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if is_running {
                    if ui
                        .button(lang.t("Cancel Export", "Отменить экспорт"))
                        .clicked()
                        && let Some(h) = &dlg.active_export
                    {
                        h.request_cancel();
                    }
                } else {
                    if ui
                        .button(lang.t("Start Export", "Начать экспорт"))
                        .clicked()
                    {
                        event = ExportDialogEvent::RequestStart;
                    }
                    if ui.button(lang.t("Close", "Закрыть")).clicked() {
                        close_requested = true;
                    }
                }
            });
        });

    if close_requested {
        *state = None;
    }
    event
}

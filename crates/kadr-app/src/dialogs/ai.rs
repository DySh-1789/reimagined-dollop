use crate::i18n::Language;
use crossbeam_channel::{Receiver, bounded};
use egui::Color32;
use kadr_core::{
    CaptionCue, CaptionId, ClipId, Project, format_srt, format_vtt, parse_srt, parse_vtt,
};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum WhisperModel {
    Tiny,
    #[default]
    Base,
    Small,
    Medium,
}

impl WhisperModel {
    pub const ALL: [Self; 4] = [Self::Tiny, Self::Base, Self::Small, Self::Medium];

    pub const fn label(self, lang: Language) -> &'static str {
        match self {
            Self::Tiny => lang.t("Tiny (~150 MB RAM)", "Tiny (~150 МБ ОЗУ)"),
            Self::Base => lang.t("Base (~300 MB RAM)", "Base (~300 МБ ОЗУ)"),
            Self::Small => lang.t("Small (~800 MB RAM)", "Small (~800 МБ ОЗУ)"),
            Self::Medium => lang.t("Medium (~2 GB RAM)", "Medium (~2 ГБ ОЗУ)"),
        }
    }

    pub const fn suggested_filename(self) -> &'static str {
        match self {
            Self::Tiny => "ggml-tiny.bin",
            Self::Base => "ggml-base.bin",
            Self::Small => "ggml-small.bin",
            Self::Medium => "ggml-medium.bin",
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum BgRemovalModel {
    #[default]
    None,
    ModNetFast,
    Rmbg14,
}

impl BgRemovalModel {
    pub const ALL: [Self; 3] = [Self::None, Self::ModNetFast, Self::Rmbg14];

    pub const fn label(self, lang: Language) -> &'static str {
        match self {
            Self::None => lang.t("None (Disabled)", "Нет (отключено)"),
            Self::ModNetFast => lang.t(
                "MODNet Fast (~250 MB RAM, CPU/iGPU)",
                "MODNet Fast (~250 МБ ОЗУ, CPU/iGPU)",
            ),
            Self::Rmbg14 => lang.t(
                "RMBG-1.4 (~1.2 GB RAM, High Quality)",
                "RMBG-1.4 (~1.2 ГБ ОЗУ, высокое качество)",
            ),
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum WhisperLanguage {
    #[default]
    Auto,
    Ru,
    En,
}

impl WhisperLanguage {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Ru, Self::En];

    pub const fn cli_code(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Ru => "ru",
            Self::En => "en",
        }
    }

    pub const fn label(self, lang: Language) -> &'static str {
        match self {
            Self::Auto => lang.t("Auto", "Авто"),
            Self::Ru => lang.t("Russian (ru)", "Русский (ru)"),
            Self::En => lang.t("English (en)", "Английский (en)"),
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum AiDevice {
    #[default]
    Auto,
    Cpu,
    Gpu,
}

impl AiDevice {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Cpu, Self::Gpu];

    pub const fn label(self, lang: Language) -> &'static str {
        match self {
            Self::Auto => lang.t("Auto", "Авто"),
            Self::Cpu => "CPU",
            Self::Gpu => "GPU",
        }
    }
}

#[derive(Debug)]
pub enum AiDialogAction {
    ReplaceCaptions(Vec<CaptionCue>),
    RemoveCaption(CaptionId),
    Status(String),
}

pub struct AiDialogState {
    pub open: bool,
    pub whisper_model: WhisperModel,
    pub whisper_lang: WhisperLanguage,
    pub device: AiDevice,
    pub whisper_bin_path: String,
    pub whisper_model_path: String,
    pub bg_model: BgRemovalModel,
    pub bg_model_path: String,
    pub last_status: Option<String>,
    pub last_error: Option<String>,
    cancel_flag: Arc<AtomicBool>,
    result_rx: Option<Receiver<Result<Vec<CaptionCue>, String>>>,
    worker_handle: Option<std::thread::JoinHandle<()>>,
}

impl Default for AiDialogState {
    fn default() -> Self {
        Self::new()
    }
}

impl AiDialogState {
    pub fn new() -> Self {
        Self {
            open: false,
            whisper_model: WhisperModel::default(),
            whisper_lang: WhisperLanguage::default(),
            device: AiDevice::default(),
            whisper_bin_path: detect_whisper_binary(),
            whisper_model_path: String::new(),
            bg_model: BgRemovalModel::default(),
            bg_model_path: String::new(),
            last_status: None,
            last_error: None,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            result_rx: None,
            worker_handle: None,
        }
    }

    pub fn is_running(&self) -> bool {
        self.worker_handle
            .as_ref()
            .is_some_and(|h| !h.is_finished())
    }

    pub fn cancel_and_join(&mut self) {
        self.cancel_flag.store(true, Ordering::Release);
        self.result_rx = None;
        if let Some(handle) = self.worker_handle.take() {
            let _ = handle.join();
        }
    }

    pub fn reset_for_project(&mut self) {
        self.cancel_and_join();
        self.open = false;
        self.last_status = None;
        self.last_error = None;
    }

    fn poll_worker(&mut self, lang: Language, actions: &mut Vec<AiDialogAction>) {
        let mut finished_result: Option<Result<Vec<CaptionCue>, String>> = None;
        if let Some(rx) = &self.result_rx
            && let Ok(res) = rx.try_recv()
        {
            finished_result = Some(res);
        }

        if finished_result.is_none()
            && self
                .worker_handle
                .as_ref()
                .is_some_and(std::thread::JoinHandle::is_finished)
        {
            if let Some(handle) = self.worker_handle.take() {
                let _ = handle.join();
            }
            if let Some(rx) = self.result_rx.take()
                && let Ok(res) = rx.try_recv()
            {
                finished_result = Some(res);
            }
        }

        if let Some(res) = finished_result {
            self.result_rx = None;
            if let Some(handle) = self.worker_handle.take() {
                let _ = handle.join();
            }
            match res {
                Ok(cues) => {
                    let count = cues.len();
                    self.last_error = None;
                    let msg = format!(
                        "{}: {count}",
                        lang.t("Subtitles generated", "Субтитры сгенерированы")
                    );
                    self.last_status = Some(msg.clone());
                    actions.push(AiDialogAction::ReplaceCaptions(cues));
                    actions.push(AiDialogAction::Status(msg));
                }
                Err(err) => {
                    self.last_status = None;
                    self.last_error = Some(err.clone());
                    actions.push(AiDialogAction::Status(err));
                }
            }
        }
    }

    fn start_whisper(&mut self, ctx: egui::Context, media_path: PathBuf, lang: Language) {
        if self.is_running() {
            return;
        }
        self.cancel_and_join();

        let bin_path = self.whisper_bin_path.trim().to_string();
        if bin_path.is_empty() {
            self.last_error = Some(
                lang.t(
                    "Specify the path to whisper-cli / whisper binary first.",
                    "Укажите путь к исполняемому файлу whisper-cli / whisper.",
                )
                .to_string(),
            );
            return;
        }

        let model_path = self.whisper_model_path.trim().to_string();
        if model_path.is_empty() {
            self.last_error = Some(format!(
                "{} ({})",
                lang.t(
                    "Select a local Whisper .bin/.gguf model file first",
                    "Сначала выберите локальный файл модели Whisper .bin/.gguf",
                ),
                self.whisper_model.suggested_filename()
            ));
            return;
        }

        let lang_code = self.whisper_lang.cli_code().to_string();
        let device = self.device;
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Arc::clone(&cancel);

        let (tx, rx) = bounded(1);
        self.result_rx = Some(rx);
        self.last_error = None;
        self.last_status = Some(
            lang.t(
                "Running whisper-cli in background...",
                "Выполняется whisper-cli в фоновом потоке...",
            )
            .to_string(),
        );

        let spawn_res = std::thread::Builder::new()
            .name("kadr-ai-whisper".to_string())
            .spawn(move || {
                let res = run_whisper_cli(
                    &bin_path,
                    &model_path,
                    &media_path,
                    &lang_code,
                    device,
                    &cancel,
                    lang,
                );
                let _ = tx.send(res);
                ctx.request_repaint();
            });

        match spawn_res {
            Ok(handle) => {
                self.worker_handle = Some(handle);
            }
            Err(e) => {
                self.result_rx = None;
                self.last_status = None;
                self.last_error = Some(format!(
                    "{}: {e}",
                    lang.t(
                        "Failed to start background AI thread",
                        "Не удалось запустить фоновый поток AI"
                    )
                ));
            }
        }
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        project: &Project,
        primary_selected: Option<ClipId>,
        lang: Language,
    ) -> Vec<AiDialogAction> {
        let mut actions = Vec::new();
        self.poll_worker(lang, &mut actions);

        let is_running = self.is_running();
        if is_running {
            ctx.request_repaint_after(Duration::from_millis(250));
        }

        if !self.open {
            return actions;
        }

        let mut window_open = self.open;
        let mut trigger_whisper = false;
        let mut trigger_cancel = false;

        egui::Window::new(lang.t("AI Studio & Captions", "AI-модели и субтитры"))
            .open(&mut window_open)
            .collapsible(false)
            .resizable(true)
            .default_width(520.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_min_width(480.0);
                ui.weak(lang.t(
                    "Local AI presets tuned for low-spec PCs (no cloud upload required).",
                    "Локальные AI-пресеты для слабых ПК (без загрузки в облако).",
                ));
                ui.add_space(6.0);

                // --- Whisper Subtitles Section ---
                ui.strong(lang.t(
                    "Auto Subtitles (whisper.cpp CLI)",
                    "Автосубтитры (whisper.cpp CLI)",
                ));
                ui.add_space(4.0);
                ui.add_enabled_ui(!is_running, |ui| {
                    egui::Grid::new("ai_whisper_grid")
                        .num_columns(2)
                        .spacing([10.0, 6.0])
                        .show(ui, |ui| {
                            ui.label(lang.t("Whisper Model:", "Модель Whisper:"));
                            egui::ComboBox::from_id_salt("ai_whisper_model")
                                .selected_text(self.whisper_model.label(lang))
                                .width(260.0)
                                .show_ui(ui, |ui| {
                                    for m in WhisperModel::ALL {
                                        ui.selectable_value(
                                            &mut self.whisper_model,
                                            m,
                                            m.label(lang),
                                        );
                                    }
                                });
                            ui.end_row();

                            ui.label(lang.t("Language:", "Язык:"));
                            ui.horizontal(|ui| {
                                egui::ComboBox::from_id_salt("ai_whisper_lang")
                                    .selected_text(self.whisper_lang.label(lang))
                                    .width(140.0)
                                    .show_ui(ui, |ui| {
                                        for wl in WhisperLanguage::ALL {
                                            ui.selectable_value(
                                                &mut self.whisper_lang,
                                                wl,
                                                wl.label(lang),
                                            );
                                        }
                                    });
                                ui.add_space(8.0);
                                ui.label(lang.t("Device:", "Устройство:"));
                                egui::ComboBox::from_id_salt("ai_device")
                                    .selected_text(self.device.label(lang))
                                    .width(84.0)
                                    .show_ui(ui, |ui| {
                                        for dev in AiDevice::ALL {
                                            ui.selectable_value(
                                                &mut self.device,
                                                dev,
                                                dev.label(lang),
                                            );
                                        }
                                    });
                            });
                            ui.end_row();

                            ui.label("whisper-cli:");
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.whisper_bin_path)
                                        .desired_width(210.0)
                                        .hint_text("whisper-cli"),
                                );
                                if ui.button(lang.t("Detect", "Найти")).clicked() {
                                    self.whisper_bin_path = detect_whisper_binary();
                                }
                                if ui.button(lang.t("Browse...", "Обзор...")).clicked()
                                    && let Some(p) = rfd::FileDialog::new().pick_file()
                                {
                                    self.whisper_bin_path = p.to_string_lossy().into_owned();
                                }
                            });
                            ui.end_row();

                            ui.label(lang.t("Model File:", "Файл модели:"));
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.whisper_model_path)
                                        .desired_width(270.0)
                                        .hint_text(self.whisper_model.suggested_filename()),
                                );
                                if ui.button(lang.t("Browse...", "Обзор...")).clicked()
                                    && let Some(p) = rfd::FileDialog::new()
                                        .add_filter("Whisper Model", &["bin", "gguf"])
                                        .pick_file()
                                {
                                    self.whisper_model_path = p.to_string_lossy().into_owned();
                                }
                            });
                            ui.end_row();
                        });
                });

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if is_running {
                        ui.spinner();
                        ui.label(lang.t("Transcribing...", "Распознавание..."));
                        if ui.button(lang.t("Cancel", "Отмена")).clicked() {
                            trigger_cancel = true;
                        }
                    } else if ui
                        .button(lang.t(
                            "Generate Subtitles (Whisper)",
                            "Сгенерировать субтитры (Whisper)",
                        ))
                        .clicked()
                    {
                        trigger_whisper = true;
                    }
                });

                if let Some(err) = &self.last_error {
                    ui.add_space(4.0);
                    ui.colored_label(Color32::from_rgb(248, 113, 113), err);
                } else if let Some(st) = &self.last_status {
                    ui.add_space(4.0);
                    ui.colored_label(Color32::from_rgb(56, 189, 248), st);
                }

                ui.separator();

                // --- Background Removal Preset Section ---
                ui.strong(lang.t("Background Removal", "Удаление фона"));
                ui.add_space(4.0);
                egui::Grid::new("ai_bg_grid")
                    .num_columns(2)
                    .spacing([10.0, 6.0])
                    .show(ui, |ui| {
                        ui.label(lang.t("Model Preset:", "Пресет модели:"));
                        egui::ComboBox::from_id_salt("ai_bg_model")
                            .selected_text(self.bg_model.label(lang))
                            .width(260.0)
                            .show_ui(ui, |ui| {
                                for m in BgRemovalModel::ALL {
                                    ui.selectable_value(&mut self.bg_model, m, m.label(lang));
                                }
                            });
                        ui.end_row();

                        if self.bg_model != BgRemovalModel::None {
                            ui.label(lang.t("ONNX / CLI Path:", "Путь ONNX / CLI:"));
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.bg_model_path)
                                        .desired_width(270.0)
                                        .hint_text(lang.t(
                                            "Path to .onnx model or CLI runner",
                                            "Путь к .onnx модели или CLI",
                                        )),
                                );
                                if ui.button(lang.t("Browse...", "Обзор...")).clicked()
                                    && let Some(p) = rfd::FileDialog::new()
                                        .add_filter("ONNX / Executable", &["onnx", "exe", "bin"])
                                        .pick_file()
                                {
                                    self.bg_model_path = p.to_string_lossy().into_owned();
                                }
                            });
                            ui.end_row();
                        }
                    });

                ui.separator();

                // --- Subtitles Import / Export & List ---
                ui.horizontal(|ui| {
                    ui.strong(format!(
                        "{} ({})",
                        lang.t("Project Subtitles", "Субтитры проекта"),
                        project.timeline.captions.len()
                    ));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(
                                !project.timeline.captions.is_empty(),
                                egui::Button::new(lang.t("Clear", "Очистить")),
                            )
                            .clicked()
                        {
                            let msg = lang.t("Subtitles cleared", "Субтитры очищены").to_string();
                            self.last_error = None;
                            self.last_status = Some(msg.clone());
                            actions.push(AiDialogAction::ReplaceCaptions(Vec::new()));
                            actions.push(AiDialogAction::Status(msg));
                        }
                        if ui
                            .add_enabled(
                                !project.timeline.captions.is_empty(),
                                egui::Button::new(lang.t("Export VTT", "Экспорт VTT")),
                            )
                            .clicked()
                            && let Some(path) = rfd::FileDialog::new()
                                .add_filter("WebVTT", &["vtt"])
                                .set_file_name("subtitles.vtt")
                                .save_file()
                        {
                            let vtt = format_vtt(&project.timeline.captions);
                            match std::fs::write(&path, vtt) {
                                Ok(()) => {
                                    let msg = format!(
                                        "{}: {}",
                                        lang.t("Exported VTT", "Экспортирован VTT"),
                                        path.display()
                                    );
                                    self.last_error = None;
                                    self.last_status = Some(msg.clone());
                                    actions.push(AiDialogAction::Status(msg));
                                }
                                Err(e) => {
                                    self.last_error = Some(format!(
                                        "{}: {e}",
                                        lang.t("Export failed", "Ошибка экспорта")
                                    ));
                                }
                            }
                        }
                        if ui
                            .add_enabled(
                                !project.timeline.captions.is_empty(),
                                egui::Button::new(lang.t("Export SRT", "Экспорт SRT")),
                            )
                            .clicked()
                            && let Some(path) = rfd::FileDialog::new()
                                .add_filter("SubRip SRT", &["srt"])
                                .set_file_name("subtitles.srt")
                                .save_file()
                        {
                            let srt = format_srt(&project.timeline.captions);
                            match std::fs::write(&path, srt) {
                                Ok(()) => {
                                    let msg = format!(
                                        "{}: {}",
                                        lang.t("Exported SRT", "Экспортирован SRT"),
                                        path.display()
                                    );
                                    self.last_error = None;
                                    self.last_status = Some(msg.clone());
                                    actions.push(AiDialogAction::Status(msg));
                                }
                                Err(e) => {
                                    self.last_error = Some(format!(
                                        "{}: {e}",
                                        lang.t("Export failed", "Ошибка экспорта")
                                    ));
                                }
                            }
                        }
                        if ui
                            .button(lang.t("Import SRT/VTT", "Импорт SRT/VTT"))
                            .clicked()
                            && let Some(path) = rfd::FileDialog::new()
                                .add_filter("Subtitles", &["srt", "vtt"])
                                .pick_file()
                        {
                            match std::fs::read_to_string(&path) {
                                Ok(content) => {
                                    let is_vtt = path
                                        .extension()
                                        .and_then(|e| e.to_str())
                                        .is_some_and(|e| e.eq_ignore_ascii_case("vtt"));
                                    let cues = if is_vtt {
                                        parse_vtt(&content)
                                    } else {
                                        parse_srt(&content)
                                    };
                                    let msg = format!(
                                        "{}: {}",
                                        lang.t("Imported cues", "Импортировано реплик"),
                                        cues.len()
                                    );
                                    self.last_error = None;
                                    self.last_status = Some(msg.clone());
                                    actions.push(AiDialogAction::ReplaceCaptions(cues));
                                    actions.push(AiDialogAction::Status(msg));
                                }
                                Err(e) => {
                                    self.last_error = Some(format!(
                                        "{}: {e}",
                                        lang.t("Failed to read file", "Не удалось прочитать файл")
                                    ));
                                }
                            }
                        }
                    });
                });

                ui.add_space(4.0);
                if project.timeline.captions.is_empty() {
                    ui.weak(lang.t(
                        "No subtitles yet. Import an .srt/.vtt file or run Whisper above.",
                        "Субтитров пока нет. Импортируйте .srt/.vtt или запустите Whisper выше.",
                    ));
                } else {
                    let fps = project.settings.fps;
                    egui::ScrollArea::vertical()
                        .id_salt("ai_captions_list")
                        .max_height(160.0)
                        .show(ui, |ui| {
                            for (idx, cue) in project.timeline.captions.iter().enumerate() {
                                ui.horizontal(|ui| {
                                    ui.monospace(format!(
                                        "{:>2}. {} - {}",
                                        idx + 1,
                                        cue.start.format_timecode(fps),
                                        cue.end.format_timecode(fps)
                                    ));
                                    let preview_text = cue.text.replace('\n', " ");
                                    ui.label(preview_text);
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui
                                                .small_button("x")
                                                .on_hover_text(
                                                    lang.t(
                                                        "Remove subtitle cue",
                                                        "Удалить субтитр",
                                                    ),
                                                )
                                                .clicked()
                                            {
                                                actions.push(AiDialogAction::RemoveCaption(cue.id));
                                            }
                                        },
                                    );
                                });
                            }
                        });
                }
            });

        self.open = window_open;

        if trigger_cancel {
            self.cancel_flag.store(true, Ordering::Release);
            self.last_status = Some(
                lang.t("Cancelling whisper-cli...", "Отмена whisper-cli...")
                    .to_string(),
            );
        }

        if trigger_whisper {
            if let Some(media_path) = resolve_source_media_path(project, primary_selected) {
                self.start_whisper(ctx.clone(), media_path, lang);
            } else {
                self.last_error = Some(
                    lang.t(
                        "No media asset found in project. Import an audio/video clip first.",
                        "В проекте нет медиафайлов. Сначала импортируйте аудио или видео.",
                    )
                    .to_string(),
                );
            }
        }

        actions
    }
}

fn resolve_source_media_path(
    project: &Project,
    primary_selected: Option<ClipId>,
) -> Option<PathBuf> {
    if let Some(cid) = primary_selected
        && let Some((_, clip)) = project.timeline.find_clip(cid)
        && let Some(asset) = project.media.get(clip.source)
    {
        return Some(asset.path.clone());
    }
    for trk in &project.timeline.audio_tracks {
        if let Some(clip) = trk.clips.first()
            && let Some(asset) = project.media.get(clip.source)
        {
            return Some(asset.path.clone());
        }
    }
    for trk in &project.timeline.video_tracks {
        if let Some(clip) = trk.clips.first()
            && let Some(asset) = project.media.get(clip.source)
        {
            return Some(asset.path.clone());
        }
    }
    project.media.assets.values().next().map(|a| a.path.clone())
}

fn detect_whisper_binary() -> String {
    let candidates: &[&str] = if cfg!(windows) {
        &["whisper-cli.exe", "whisper.exe"]
    } else {
        &["whisper-cli", "whisper"]
    };
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for bin in candidates {
                let full = dir.join(bin);
                if full.is_file() {
                    return full.to_string_lossy().into_owned();
                }
            }
        }
    }
    "whisper-cli".to_string()
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct ChildGuard {
    child: std::process::Child,
    reaped: bool,
}

impl ChildGuard {
    fn new(child: std::process::Child) -> Self {
        Self {
            child,
            reaped: false,
        }
    }

    fn try_wait(&mut self) -> io::Result<Option<std::process::ExitStatus>> {
        let res = self.child.try_wait()?;
        if res.is_some() {
            self.reaped = true;
        }
        Ok(res)
    }

    fn kill_and_wait(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.reaped = true;
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.kill_and_wait();
    }
}

fn read_stderr_tail(path: &Path) -> String {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return String::new();
    };
    let lines: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let start = lines.len().saturating_sub(3);
    let tail = lines[start..].join(" | ");
    if tail.chars().count() > 360 {
        let truncated: String = tail.chars().take(360).collect();
        format!("{truncated}...")
    } else {
        tail
    }
}

fn run_whisper_cli(
    bin_path: &str,
    model_path: &str,
    media_path: &Path,
    lang_code: &str,
    device: AiDevice,
    cancel: &AtomicBool,
    ui_lang: Language,
) -> Result<Vec<CaptionCue>, String> {
    if cancel.load(Ordering::Acquire) {
        return Err(ui_lang.t("Cancelled", "Отменено").to_string());
    }

    static RUN_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp_dir = std::env::temp_dir().join(format!("kadr_whisper_{}_{seq}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).map_err(|e| {
        format!(
            "{}: {e}",
            ui_lang.t(
                "Failed to create temp directory for whisper-cli",
                "Не удалось создать временную папку для whisper-cli"
            )
        )
    })?;
    // Declared before `child` so `child` drops (kills & waits, releasing file handles)
    // before `temp_dir` is removed on Windows/Unix.
    let _temp_guard = TempDirGuard(temp_dir.clone());
    let out_base = temp_dir.join("out");
    let srt_path = temp_dir.join("out.srt");
    let stderr_path = temp_dir.join("stderr.log");

    let stderr_stdio = std::fs::File::create(&stderr_path)
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());

    let mut cmd = ProcessCommand::new(bin_path);
    cmd.arg("-m")
        .arg(model_path)
        .arg("-l")
        .arg(lang_code)
        .arg("-f")
        .arg(media_path)
        .arg("-osrt")
        .arg("-of")
        .arg(&out_base)
        .stdout(Stdio::null())
        .stderr(stderr_stdio);

    if device == AiDevice::Cpu {
        cmd.arg("-ng");
    }

    let raw_child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(format!(
                "{} ('{bin_path}'). {}",
                ui_lang.t("whisper-cli not found", "whisper-cli не найден"),
                ui_lang.t(
                    "Install whisper.cpp and add whisper-cli to PATH, or browse to its executable.",
                    "Установите whisper.cpp и добавьте whisper-cli в PATH либо укажите путь вручную."
                )
            ));
        }
        Err(e) => {
            return Err(format!(
                "{}: {e}",
                ui_lang.t(
                    "Failed to launch whisper-cli",
                    "Не удалось запустить whisper-cli"
                )
            ));
        }
    };
    let mut child = ChildGuard::new(raw_child);

    loop {
        if cancel.load(Ordering::Acquire) {
            child.kill_and_wait();
            return Err(ui_lang
                .t("Transcription cancelled", "Распознавание отменено")
                .to_string());
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    let stderr_tail = read_stderr_tail(&stderr_path);
                    return Err(if stderr_tail.is_empty() {
                        format!(
                            "{} ({status})",
                            ui_lang.t(
                                "whisper-cli exited with error",
                                "whisper-cli завершился с ошибкой"
                            )
                        )
                    } else {
                        format!("whisper-cli: {stderr_tail}")
                    });
                }
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                child.kill_and_wait();
                return Err(format!(
                    "{}: {e}",
                    ui_lang.t(
                        "Error waiting for whisper-cli",
                        "Ошибка ожидания whisper-cli"
                    )
                ));
            }
        }
    }

    let srt_content = std::fs::read_to_string(&srt_path).map_err(|e| {
        format!(
            "{}: {e}",
            ui_lang.t(
                "whisper-cli finished but output .srt was not found",
                "whisper-cli завершился, но выходной .srt не найден"
            )
        )
    })?;

    Ok(parse_srt(&srt_content))
}

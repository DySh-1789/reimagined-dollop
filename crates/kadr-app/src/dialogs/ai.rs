use crate::dialogs::tinyasr_engine::{
    SILERO_VAD_FILENAME, TINYASR_HF_URL, TINYASR_REPO_URL, TINYLID_FILENAME, TinyAsrLanguage,
    TinyAsrModel, TinyAsrOutput, TranscriptionTarget, default_tinyasr_models_dir, find_silero_vad,
    find_tinyasr_model, find_tinylid, is_bundled_path, is_managed_tinyasr_path,
    language_code_label, resolve_transcription_target, run_tinyasr_transcription,
    tinyasr_asset_download_url, tinyasr_model_download_url,
};
use crate::i18n::Language;
use crossbeam_channel::{Receiver, bounded};
use egui::Color32;
use kadr_audio::{LoudnessStats, SilenceConfig, detect_silences, measure_loudness};
use kadr_core::{
    CaptionCue, CaptionId, ClipId, Project, Time, format_srt, format_vtt, is_webvtt_content,
    parse_srt, parse_vtt,
};
use kadr_media::decode_audio_streaming_cancellable;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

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
pub enum LoudnessTarget {
    #[default]
    YouTube,
    Podcast,
    Broadcast,
}

impl LoudnessTarget {
    pub const ALL: [Self; 3] = [Self::YouTube, Self::Podcast, Self::Broadcast];

    pub const fn lufs(self) -> f32 {
        match self {
            Self::YouTube => -14.0,
            Self::Podcast => -16.0,
            Self::Broadcast => -23.0,
        }
    }

    pub const fn label(self, lang: Language) -> &'static str {
        match self {
            Self::YouTube => lang.t("-14 LUFS (YouTube / Web)", "-14 LUFS (YouTube / Веб)"),
            Self::Podcast => lang.t("-16 LUFS (Podcast)", "-16 LUFS (Подкаст)"),
            Self::Broadcast => lang.t("-23 LUFS (Broadcast EBU)", "-23 LUFS (Вещание EBU)"),
        }
    }
}

#[derive(Debug)]
pub enum AiDialogAction {
    ReplaceCaptions(Vec<CaptionCue>),
    RemoveCaption(CaptionId),
    ApplyClipGain {
        clip_id: ClipId,
        gain_db: f32,
    },
    CutSilences {
        clip_id: ClipId,
        intervals: Vec<(Time, Time)>,
    },
    ImportAudioFile(PathBuf),
    Status(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VocalRemovalMode {
    #[default]
    FfmpegCenterCut,
    MdxNetOnnx,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VocalStemTarget {
    #[default]
    Instrumental,
    VocalsOnly,
}

impl VocalStemTarget {
    pub const ALL: [Self; 2] = [Self::Instrumental, Self::VocalsOnly];

    pub const fn label(self, lang: Language) -> &'static str {
        match self {
            Self::Instrumental => lang.t(
                "Remove vocals (keep music)",
                "Удалить голос (оставить музыку)",
            ),
            Self::VocalsOnly => lang.t("Keep vocals only (speech)", "Оставить только голос (речь)"),
        }
    }
}

impl VocalRemovalMode {
    pub const ALL: [Self; 2] = [Self::FfmpegCenterCut, Self::MdxNetOnnx];

    pub const fn label(self, lang: Language) -> &'static str {
        match self {
            Self::FfmpegCenterCut => lang.t(
                "FFmpeg Center-Cut (L-R, instant, 0 MB)",
                "FFmpeg Center-Cut (L-R, мгновенно, 0 МБ)",
            ),
            Self::MdxNetOnnx => lang.t("MDX-Net ONNX (AI, ~67 MB)", "MDX-Net ONNX (AI, ~67 МБ)"),
        }
    }
}

enum AudioJobResult {
    Loudness {
        clip_id: ClipId,
        target_lufs: f32,
        stats: LoudnessStats,
    },
    Silences {
        clip_id: ClipId,
        intervals: Vec<(Time, Time)>,
    },
    VocalsRemoved {
        output_path: PathBuf,
        mode: VocalRemovalMode,
        target: VocalStemTarget,
    },
    Denoised {
        output_path: PathBuf,
    },
}

struct ClipAudioTarget {
    clip_id: ClipId,
    path: PathBuf,
    stream_index: usize,
    source_in: Time,
    source_end: Time,
    sample_rate: u32,
}

pub struct AiDialogState {
    pub open: bool,
    pub help_open: bool,
    help_status_cache: Option<[bool; 7]>,
    pub tinyasr_model: TinyAsrModel,
    pub tinyasr_lang: TinyAsrLanguage,
    pub tinyasr_model_path: String,
    pub vocal_mode: VocalRemovalMode,
    pub vocal_stem_target: VocalStemTarget,
    pub draft_chapters_text: String,
    pub vocal_cli_path: String,
    pub vocal_model_path: String,
    pub last_vocal_output: Option<PathBuf>,
    pub bg_model: BgRemovalModel,
    pub bg_model_path: String,
    pub loudness_target: LoudnessTarget,
    pub last_loudness: Option<(ClipId, LoudnessStats)>,
    pub silence_cfg: SilenceConfig,
    pub detected_silences: Option<(ClipId, Vec<(Time, Time)>)>,
    pub auto_cut_on_detect: bool,
    pub last_status: Option<String>,
    pub last_error: Option<String>,
    cancel_flag: Arc<AtomicBool>,
    audio_cancel_flag: Arc<AtomicBool>,
    download_cancel_flag: Arc<AtomicBool>,
    download_progress_bytes: Arc<AtomicU64>,
    result_rx: Option<Receiver<Result<TinyAsrOutput, String>>>,
    worker_handle: Option<std::thread::JoinHandle<()>>,
    audio_rx: Option<Receiver<Result<AudioJobResult, String>>>,
    audio_handle: Option<std::thread::JoinHandle<()>>,
    download_rx: Option<Receiver<Result<PathBuf, String>>>,
    download_handle: Option<std::thread::JoinHandle<()>>,
    vocal_download_cancel_flag: Arc<AtomicBool>,
    vocal_download_progress_bytes: Arc<AtomicU64>,
    vocal_download_rx: Option<Receiver<Result<PathBuf, String>>>,
    vocal_download_handle: Option<std::thread::JoinHandle<()>>,
    was_open: bool,
    cached_model_ready: bool,
    cached_model_bundled: bool,
    cached_vocal_model_ready: bool,
}

impl Default for AiDialogState {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for AiDialogState {
    fn drop(&mut self) {
        self.cancel_and_join();
    }
}

impl AiDialogState {
    pub fn new() -> Self {
        let default_model = TinyAsrModel::default();
        let initial_found = find_tinyasr_model(default_model);
        let vad_ready = find_silero_vad(initial_found.as_deref().and_then(Path::parent)).is_some();
        let cached_model_bundled = initial_found.as_deref().is_some_and(is_bundled_path);
        let cached_model_ready = initial_found.is_some() && vad_ready;
        let initial_model_path = initial_found
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let initial_vocal_cached = find_cached_vocal_model();
        let cached_vocal_model_ready = initial_vocal_cached.is_some();
        let initial_vocal_model_path = initial_vocal_cached
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        Self {
            open: false,
            help_open: false,
            help_status_cache: None,
            tinyasr_model: default_model,
            tinyasr_lang: TinyAsrLanguage::default(),
            tinyasr_model_path: initial_model_path,
            vocal_mode: VocalRemovalMode::default(),
            vocal_stem_target: VocalStemTarget::default(),
            draft_chapters_text: String::new(),
            vocal_cli_path: detect_audio_separator_binary(),
            vocal_model_path: initial_vocal_model_path,
            last_vocal_output: None,
            bg_model: BgRemovalModel::default(),
            bg_model_path: String::new(),
            loudness_target: LoudnessTarget::default(),
            last_loudness: None,
            silence_cfg: SilenceConfig::default(),
            detected_silences: None,
            auto_cut_on_detect: false,
            last_status: None,
            last_error: None,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            audio_cancel_flag: Arc::new(AtomicBool::new(false)),
            download_cancel_flag: Arc::new(AtomicBool::new(false)),
            download_progress_bytes: Arc::new(AtomicU64::new(0)),
            result_rx: None,
            worker_handle: None,
            audio_rx: None,
            audio_handle: None,
            download_rx: None,
            download_handle: None,
            vocal_download_cancel_flag: Arc::new(AtomicBool::new(false)),
            vocal_download_progress_bytes: Arc::new(AtomicU64::new(0)),
            vocal_download_rx: None,
            vocal_download_handle: None,
            was_open: false,
            cached_model_ready,
            cached_model_bundled,
            cached_vocal_model_ready,
        }
    }

    fn refresh_tinyasr_model_status(&mut self) {
        let found = find_tinyasr_model(self.tinyasr_model);
        let trimmed = self.tinyasr_model_path.trim();
        let custom_exists = !trimmed.is_empty() && Path::new(trimmed).is_file();
        let extra_dir = if !trimmed.is_empty() {
            Path::new(trimmed).parent()
        } else {
            found.as_deref().and_then(Path::parent)
        };
        let vad_ready = find_silero_vad(extra_dir).is_some();
        self.cached_model_bundled = if custom_exists {
            is_bundled_path(Path::new(trimmed))
        } else {
            found.as_deref().is_some_and(is_bundled_path)
        };
        self.cached_model_ready = (custom_exists || found.is_some()) && vad_ready;
        if trimmed.is_empty()
            && let Some(p) = found
        {
            self.tinyasr_model_path = p.to_string_lossy().into_owned();
        }
    }

    pub fn trigger_auto_cut_silence(
        &mut self,
        ctx: &egui::Context,
        project: &Project,
        primary_selected: Option<ClipId>,
        lang: Language,
    ) {
        self.open = true;
        if self.is_audio_running() {
            return;
        }
        if let Some(target) = resolve_selected_audio_target(project, primary_selected) {
            self.start_audio_silence(ctx.clone(), target, self.silence_cfg, true, lang);
        } else {
            self.last_status = None;
            self.last_error = Some(
                lang.t(
                    "Select a clip with audio on the timeline first.",
                    "Сначала выберите клип со звуком на таймлайне.",
                )
                .to_string(),
            );
        }
    }

    pub fn is_running(&self) -> bool {
        self.worker_handle
            .as_ref()
            .is_some_and(|h| !h.is_finished())
    }

    pub fn is_audio_running(&self) -> bool {
        self.audio_handle.as_ref().is_some_and(|h| !h.is_finished())
    }

    pub fn is_downloading(&self) -> bool {
        self.download_handle
            .as_ref()
            .is_some_and(|h| !h.is_finished())
    }

    pub fn is_downloading_vocal_model(&self) -> bool {
        self.vocal_download_handle
            .as_ref()
            .is_some_and(|h| !h.is_finished())
    }

    pub fn cancel_transcription_and_join(&mut self) {
        self.cancel_flag.store(true, Ordering::Release);
        self.result_rx = None;
        if let Some(handle) = self.worker_handle.take() {
            let _ = handle.join();
        }
    }

    pub fn cancel_audio_and_join(&mut self) {
        self.audio_cancel_flag.store(true, Ordering::Release);
        self.audio_rx = None;
        self.auto_cut_on_detect = false;
        if let Some(handle) = self.audio_handle.take() {
            let _ = handle.join();
        }
    }

    pub fn cancel_download_and_join(&mut self) {
        self.download_cancel_flag.store(true, Ordering::Release);
        self.download_rx = None;
        if let Some(handle) = self.download_handle.take() {
            let _ = handle.join();
        }
        self.download_progress_bytes.store(0, Ordering::Relaxed);
    }

    pub fn cancel_vocal_download_and_join(&mut self) {
        self.vocal_download_cancel_flag
            .store(true, Ordering::Release);
        self.vocal_download_rx = None;
        if let Some(handle) = self.vocal_download_handle.take() {
            let _ = handle.join();
        }
        self.vocal_download_progress_bytes
            .store(0, Ordering::Relaxed);
    }

    pub fn cancel_and_join(&mut self) {
        self.cancel_transcription_and_join();
        self.cancel_audio_and_join();
        self.cancel_download_and_join();
        self.cancel_vocal_download_and_join();
    }

    pub fn reset_for_project(&mut self) {
        self.cancel_and_join();
        self.open = false;
        self.last_loudness = None;
        self.detected_silences = None;
        self.last_vocal_output = None;
        self.draft_chapters_text.clear();
        self.auto_cut_on_detect = false;
        self.last_status = None;
        self.last_error = None;
    }

    fn poll_worker(&mut self, lang: Language, actions: &mut Vec<AiDialogAction>) {
        let mut finished_result: Option<Result<TinyAsrOutput, String>> = None;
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
            let panicked = self
                .worker_handle
                .take()
                .is_some_and(|handle| handle.join().is_err());
            if let Some(rx) = self.result_rx.take()
                && let Ok(res) = rx.try_recv()
            {
                finished_result = Some(res);
            } else {
                let err = if panicked {
                    lang.t(
                        "TinyASR worker panicked unexpectedly.",
                        "Фоновый поток TinyASR завершился аварийно.",
                    )
                } else {
                    lang.t(
                        "TinyASR worker exited without a result.",
                        "Фоновый поток TinyASR завершился без результата.",
                    )
                };
                finished_result = Some(Err(err.to_string()));
            }
        }

        if let Some(res) = finished_result {
            self.result_rx = None;
            if let Some(handle) = self.worker_handle.take() {
                let _ = handle.join();
            }
            match res {
                Ok(out) => {
                    let count = out.cues.len();
                    self.last_error = None;
                    let msg = format!(
                        "{} (TinyASR, {}): {count}",
                        lang.t("Subtitles generated", "Субтитры сгенерированы"),
                        out.detected_lang
                    );
                    self.last_status = Some(msg.clone());
                    actions.push(AiDialogAction::ReplaceCaptions(out.cues));
                    actions.push(AiDialogAction::Status(msg));
                }
                Err(err) => {
                    self.last_status = None;
                    self.last_error = Some(err.clone());
                    actions.push(AiDialogAction::Status(err));
                }
            }
        }

        // Poll background Smart Audio worker (loudness / silence detection)
        let mut audio_res: Option<Result<AudioJobResult, String>> = None;
        if let Some(rx) = &self.audio_rx
            && let Ok(res) = rx.try_recv()
        {
            audio_res = Some(res);
        }
        if audio_res.is_none()
            && self
                .audio_handle
                .as_ref()
                .is_some_and(std::thread::JoinHandle::is_finished)
        {
            let panicked = self
                .audio_handle
                .take()
                .is_some_and(|handle| handle.join().is_err());
            if let Some(rx) = self.audio_rx.take()
                && let Ok(res) = rx.try_recv()
            {
                audio_res = Some(res);
            } else {
                self.auto_cut_on_detect = false;
                let err = if panicked {
                    lang.t(
                        "Audio worker panicked unexpectedly.",
                        "Фоновый аудио-поток завершился аварийно.",
                    )
                } else if self.audio_cancel_flag.load(Ordering::Acquire) {
                    lang.t("Audio processing cancelled", "Обработка аудио отменена")
                } else {
                    lang.t(
                        "Audio worker exited without a result.",
                        "Фоновый аудио-поток завершился без результата.",
                    )
                };
                audio_res = Some(Err(err.to_string()));
            }
        }
        if let Some(res) = audio_res {
            self.audio_rx = None;
            if let Some(handle) = self.audio_handle.take() {
                let _ = handle.join();
            }
            match res {
                Ok(AudioJobResult::Loudness {
                    clip_id,
                    target_lufs,
                    stats,
                }) => {
                    self.last_loudness = Some((clip_id, stats));
                    self.last_error = None;
                    let gain_db = stats.suggested_gain_db.clamp(-24.0, 24.0);
                    let msg = format!(
                        "{}: {:.1} LUFS -> {target_lufs:.0} LUFS ({gain_db:+.1} dB)",
                        lang.t("Normalized loudness", "Громкость нормализована"),
                        stats.integrated_lufs
                    );
                    self.last_status = Some(msg.clone());
                    actions.push(AiDialogAction::ApplyClipGain { clip_id, gain_db });
                    actions.push(AiDialogAction::Status(msg));
                }
                Ok(AudioJobResult::Silences { clip_id, intervals }) => {
                    let auto_cut = std::mem::take(&mut self.auto_cut_on_detect);
                    self.last_error = None;
                    if auto_cut {
                        self.detected_silences = None;
                        if intervals.is_empty() {
                            let msg = lang
                                .t("No silences detected", "Пауз тишины не найдено")
                                .to_string();
                            self.last_status = Some(msg.clone());
                            actions.push(AiDialogAction::Status(msg));
                        } else {
                            let count = intervals.len();
                            let msg = match lang {
                                Language::En => {
                                    format!("Automatically cut {count} silence intervals")
                                }
                                Language::Ru => {
                                    format!("Автоматически вырезано {count} пауз тишины")
                                }
                            };
                            self.last_status = Some(msg.clone());
                            actions.push(AiDialogAction::CutSilences { clip_id, intervals });
                            actions.push(AiDialogAction::Status(msg));
                        }
                    } else {
                        let count = intervals.len();
                        let total_secs: f64 = intervals
                            .iter()
                            .map(|(s, e)| (*e - *s).as_secs_f64().max(0.0))
                            .sum();
                        self.detected_silences = Some((clip_id, intervals));
                        let msg = format!(
                            "{}: {count} ({total_secs:.2}s)",
                            lang.t("Detected silence intervals", "Найдено пауз тишины")
                        );
                        self.last_status = Some(msg.clone());
                        actions.push(AiDialogAction::Status(msg));
                    }
                }
                Ok(AudioJobResult::VocalsRemoved {
                    output_path,
                    mode,
                    target,
                }) => {
                    self.last_error = None;
                    self.last_vocal_output = Some(output_path.clone());
                    let action_lbl = match target {
                        VocalStemTarget::Instrumental => lang.t("Vocals removed", "Голос удалён"),
                        VocalStemTarget::VocalsOnly => lang.t("Vocals isolated", "Голос выделен"),
                    };
                    let msg = format!(
                        "{action_lbl} ({}): {}",
                        match mode {
                            VocalRemovalMode::FfmpegCenterCut => "FFmpeg",
                            VocalRemovalMode::MdxNetOnnx => "MDX-Net ONNX",
                        },
                        output_path.display()
                    );
                    self.last_status = Some(msg.clone());
                    actions.push(AiDialogAction::Status(msg));
                }
                Ok(AudioJobResult::Denoised { output_path }) => {
                    self.last_error = None;
                    self.last_vocal_output = Some(output_path.clone());
                    let msg = format!(
                        "{}: {}",
                        lang.t("Noise reduced (FFmpeg)", "Шум подавлен (FFmpeg)"),
                        output_path.display()
                    );
                    self.last_status = Some(msg.clone());
                    actions.push(AiDialogAction::Status(msg));
                }
                Err(err) => {
                    self.auto_cut_on_detect = false;
                    self.last_status = None;
                    self.last_error = Some(err.clone());
                    actions.push(AiDialogAction::Status(err));
                }
            }
        }

        // Poll background TinyASR model download worker
        let mut download_res: Option<Result<PathBuf, String>> = None;
        if let Some(rx) = &self.download_rx
            && let Ok(res) = rx.try_recv()
        {
            download_res = Some(res);
        }
        if download_res.is_none()
            && self
                .download_handle
                .as_ref()
                .is_some_and(std::thread::JoinHandle::is_finished)
        {
            let panicked = self
                .download_handle
                .take()
                .is_some_and(|handle| handle.join().is_err());
            if let Some(rx) = self.download_rx.take()
                && let Ok(res) = rx.try_recv()
            {
                download_res = Some(res);
            } else {
                let err = if panicked {
                    lang.t(
                        "Model download worker panicked unexpectedly.",
                        "Поток загрузки модели завершился аварийно.",
                    )
                } else {
                    lang.t(
                        "Model download worker exited without a result.",
                        "Поток загрузки модели завершился без результата.",
                    )
                };
                download_res = Some(Err(err.to_string()));
            }
        }
        if let Some(res) = download_res {
            self.download_rx = None;
            if let Some(handle) = self.download_handle.take() {
                let _ = handle.join();
            }
            self.download_progress_bytes.store(0, Ordering::Relaxed);
            match res {
                Ok(path) => {
                    self.tinyasr_model_path = path.to_string_lossy().into_owned();
                    self.refresh_tinyasr_model_status();
                    self.help_status_cache = None;
                    self.last_error = None;
                    let msg = format!(
                        "{}: {}",
                        lang.t("TinyASR model downloaded", "Модель TinyASR скачана"),
                        path.display()
                    );
                    self.last_status = Some(msg.clone());
                    actions.push(AiDialogAction::Status(msg));
                }
                Err(err) => {
                    self.last_status = None;
                    self.last_error = Some(err.clone());
                    actions.push(AiDialogAction::Status(err));
                }
            }
        }

        // Poll background MDX-Net vocal removal model downloader
        let mut vocal_dl_res: Option<Result<PathBuf, String>> = None;
        if let Some(rx) = &self.vocal_download_rx
            && let Ok(res) = rx.try_recv()
        {
            vocal_dl_res = Some(res);
        }
        if vocal_dl_res.is_none()
            && self
                .vocal_download_handle
                .as_ref()
                .is_some_and(std::thread::JoinHandle::is_finished)
        {
            let panicked = self
                .vocal_download_handle
                .take()
                .is_some_and(|handle| handle.join().is_err());
            if let Some(rx) = self.vocal_download_rx.take()
                && let Ok(res) = rx.try_recv()
            {
                vocal_dl_res = Some(res);
            } else {
                let err = if panicked {
                    lang.t(
                        "MDX-Net download worker panicked unexpectedly.",
                        "Поток загрузки MDX-Net завершился аварийно.",
                    )
                } else {
                    lang.t(
                        "MDX-Net download worker exited without a result.",
                        "Поток загрузки MDX-Net завершился без результата.",
                    )
                };
                vocal_dl_res = Some(Err(err.to_string()));
            }
        }
        if let Some(res) = vocal_dl_res {
            self.vocal_download_rx = None;
            if let Some(handle) = self.vocal_download_handle.take() {
                let _ = handle.join();
            }
            self.vocal_download_progress_bytes
                .store(0, Ordering::Relaxed);
            match res {
                Ok(path) => {
                    self.vocal_model_path = path.to_string_lossy().into_owned();
                    self.cached_vocal_model_ready = find_cached_vocal_model().is_some();
                    self.help_status_cache = None;
                    self.last_error = None;
                    let msg = format!(
                        "{}: {}",
                        lang.t("MDX-Net model downloaded", "Модель MDX-Net скачана"),
                        path.display()
                    );
                    self.last_status = Some(msg.clone());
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

    fn start_vocal_model_download(&mut self, ctx: egui::Context, lang: Language) {
        if self.is_downloading_vocal_model() {
            return;
        }
        self.cancel_vocal_download_and_join();

        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(AtomicU64::new(0));
        self.vocal_download_cancel_flag = Arc::clone(&cancel);
        self.vocal_download_progress_bytes = Arc::clone(&progress);

        let (tx, rx) = bounded(1);
        self.vocal_download_rx = Some(rx);
        self.last_error = None;
        self.last_status = Some(
            lang.t(
                "Downloading MDX-Net ONNX model...",
                "Загрузка модели MDX-Net ONNX...",
            )
            .to_string(),
        );

        let spawn_res = std::thread::Builder::new()
            .name("kadr-vocal-model-download".to_string())
            .spawn(move || {
                let res = run_vocal_model_download(&cancel, &progress, lang);
                let _ = tx.send(res);
                ctx.request_repaint();
            });
        match spawn_res {
            Ok(handle) => {
                self.vocal_download_handle = Some(handle);
            }
            Err(e) => {
                self.vocal_download_rx = None;
                self.last_status = None;
                self.last_error = Some(format!(
                    "{}: {e}",
                    lang.t(
                        "Failed to start MDX-Net download thread",
                        "Не удалось запустить поток загрузки MDX-Net"
                    )
                ));
            }
        }
    }

    fn start_vocal_removal(&mut self, ctx: egui::Context, media_path: PathBuf, lang: Language) {
        if self.is_audio_running() {
            return;
        }
        self.cancel_audio_and_join();

        let mode = self.vocal_mode;
        let target = self.vocal_stem_target;
        let cli_path = self.vocal_cli_path.trim().to_string();
        let model_path = self.vocal_model_path.trim().to_string();
        let cancel = Arc::new(AtomicBool::new(false));
        self.audio_cancel_flag = Arc::clone(&cancel);

        let (tx, rx) = bounded(1);
        self.audio_rx = Some(rx);
        self.last_error = None;
        self.last_status = Some(
            match mode {
                VocalRemovalMode::FfmpegCenterCut => lang.t(
                    "Removing vocals via FFmpeg...",
                    "Удаление голоса через FFmpeg...",
                ),
                VocalRemovalMode::MdxNetOnnx => lang.t(
                    "Removing vocals via MDX-Net ONNX...",
                    "Удаление голоса через MDX-Net ONNX...",
                ),
            }
            .to_string(),
        );

        let spawn_res = std::thread::Builder::new()
            .name("kadr-ai-vocal-remove".to_string())
            .spawn(move || {
                let res = run_vocal_removal(
                    &media_path,
                    mode,
                    target,
                    &cli_path,
                    &model_path,
                    &cancel,
                    lang,
                )
                .map(|output_path| AudioJobResult::VocalsRemoved {
                    output_path,
                    mode,
                    target,
                });
                let _ = tx.send(res);
                ctx.request_repaint();
            });
        match spawn_res {
            Ok(handle) => {
                self.audio_handle = Some(handle);
            }
            Err(e) => {
                self.audio_rx = None;
                self.last_status = None;
                self.last_error = Some(format!(
                    "{}: {e}",
                    lang.t(
                        "Failed to start vocal removal thread",
                        "Не удалось запустить поток удаления голоса"
                    )
                ));
            }
        }
    }

    fn start_audio_denoise(&mut self, ctx: egui::Context, media_path: PathBuf, lang: Language) {
        if self.is_audio_running() {
            return;
        }
        self.cancel_audio_and_join();

        let cancel = Arc::new(AtomicBool::new(false));
        self.audio_cancel_flag = Arc::clone(&cancel);

        let (tx, rx) = bounded(1);
        self.audio_rx = Some(rx);
        self.last_error = None;
        self.last_status = Some(
            lang.t(
                "Reducing noise via FFmpeg (afftdn)...",
                "Шумоподавление через FFmpeg (afftdn)...",
            )
            .to_string(),
        );

        let spawn_res = std::thread::Builder::new()
            .name("kadr-ai-denoise".to_string())
            .spawn(move || {
                let res = run_ffmpeg_denoise(&media_path, &cancel, lang)
                    .map(|output_path| AudioJobResult::Denoised { output_path });
                let _ = tx.send(res);
                ctx.request_repaint();
            });
        match spawn_res {
            Ok(handle) => {
                self.audio_handle = Some(handle);
            }
            Err(e) => {
                self.audio_rx = None;
                self.last_status = None;
                self.last_error = Some(format!(
                    "{}: {e}",
                    lang.t(
                        "Failed to start noise reduction thread",
                        "Не удалось запустить поток шумоподавления"
                    )
                ));
            }
        }
    }

    fn start_model_download(&mut self, ctx: egui::Context, model: TinyAsrModel, lang: Language) {
        if self.is_downloading() {
            return;
        }
        self.cancel_download_and_join();

        let cancel = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(AtomicU64::new(0));
        self.download_cancel_flag = Arc::clone(&cancel);
        self.download_progress_bytes = Arc::clone(&progress);

        let (tx, rx) = bounded(1);
        self.download_rx = Some(rx);
        self.last_error = None;
        self.last_status = Some(format!(
            "{} ({})...",
            lang.t("Downloading TinyASR model", "Загрузка модели TinyASR"),
            model.filename()
        ));

        let spawn_res = std::thread::Builder::new()
            .name("kadr-tinyasr-download".to_string())
            .spawn(move || {
                let res = run_tinyasr_model_download(model, &cancel, &progress, lang);
                let _ = tx.send(res);
                ctx.request_repaint();
            });

        match spawn_res {
            Ok(handle) => {
                self.download_handle = Some(handle);
            }
            Err(e) => {
                self.download_rx = None;
                self.last_status = None;
                self.last_error = Some(format!(
                    "{}: {e}",
                    lang.t(
                        "Failed to start model download thread",
                        "Не удалось запустить поток загрузки модели"
                    )
                ));
            }
        }
    }

    fn start_tinyasr(&mut self, ctx: egui::Context, target: TranscriptionTarget, lang: Language) {
        if self.is_running() {
            return;
        }
        self.cancel_transcription_and_join();

        let mut model_path_str = self.tinyasr_model_path.trim().to_string();
        if model_path_str.is_empty()
            && let Some(found) = find_tinyasr_model(self.tinyasr_model)
        {
            model_path_str = found.to_string_lossy().into_owned();
            self.tinyasr_model_path = model_path_str.clone();
        }
        if model_path_str.is_empty() {
            self.last_error = Some(format!(
                "{} ({})",
                lang.t(
                    "TinyASR model not found. Click 'Download Model' or select a .tzf/.tzf.gz file",
                    "Модель TinyASR не найдена. Нажмите «Скачать модель» или выберите файл .tzf/.tzf.gz",
                ),
                self.tinyasr_model.filename()
            ));
            return;
        }

        let model_path = PathBuf::from(model_path_str);
        let requested_lang = self.tinyasr_lang.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Arc::clone(&cancel);

        let (tx, rx) = bounded(1);
        self.result_rx = Some(rx);
        self.last_error = None;
        self.last_status = Some(
            lang.t(
                "Transcribing locally with Telegram TinyASR...",
                "Локальное распознавание через Telegram TinyASR...",
            )
            .to_string(),
        );

        let spawn_res = std::thread::Builder::new()
            .name("kadr-ai-tinyasr".to_string())
            .spawn(move || {
                let res =
                    run_tinyasr_transcription(&model_path, &target, &requested_lang, &cancel, lang);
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

    fn start_audio_loudness(
        &mut self,
        ctx: egui::Context,
        target: ClipAudioTarget,
        target_lufs: f32,
        lang: Language,
    ) {
        if self.is_audio_running() {
            return;
        }
        self.cancel_audio_and_join();
        let cancel = Arc::new(AtomicBool::new(false));
        self.audio_cancel_flag = Arc::clone(&cancel);
        let (tx, rx) = bounded(1);
        self.audio_rx = Some(rx);
        self.last_error = None;
        self.last_status = Some(
            lang.t("Measuring loudness...", "Измерение громкости (LUFS)...")
                .to_string(),
        );
        let spawn_res = std::thread::Builder::new()
            .name("kadr-audio-loudness".to_string())
            .spawn(move || {
                let res = if cancel.load(Ordering::Acquire) {
                    Err(lang.t("Cancelled", "Отменено").to_string())
                } else {
                    decode_clip_audio_range(&target, &cancel, lang).map(|clipped| {
                        let stats = measure_loudness(&clipped, target.sample_rate, target_lufs);
                        AudioJobResult::Loudness {
                            clip_id: target.clip_id,
                            target_lufs,
                            stats,
                        }
                    })
                };
                let _ = tx.send(res);
                ctx.request_repaint();
            });
        match spawn_res {
            Ok(h) => self.audio_handle = Some(h),
            Err(e) => {
                self.audio_rx = None;
                self.last_status = None;
                self.last_error = Some(format!(
                    "{}: {e}",
                    lang.t(
                        "Failed to spawn audio thread",
                        "Не удалось запустить аудио-поток"
                    )
                ));
            }
        }
    }

    fn start_audio_silence(
        &mut self,
        ctx: egui::Context,
        target: ClipAudioTarget,
        cfg: SilenceConfig,
        auto_cut: bool,
        lang: Language,
    ) {
        if self.is_audio_running() {
            return;
        }
        self.cancel_audio_and_join();
        self.auto_cut_on_detect = auto_cut;
        let cancel = Arc::new(AtomicBool::new(false));
        self.audio_cancel_flag = Arc::clone(&cancel);
        let (tx, rx) = bounded(1);
        self.audio_rx = Some(rx);
        self.last_error = None;
        self.last_status = Some(
            lang.t("Detecting silences...", "Поиск пауз тишины...")
                .to_string(),
        );
        let spawn_res = std::thread::Builder::new()
            .name("kadr-audio-silence".to_string())
            .spawn(move || {
                let res = if cancel.load(Ordering::Acquire) {
                    Err(lang.t("Cancelled", "Отменено").to_string())
                } else {
                    decode_clip_audio_range(&target, &cancel, lang).map(|clipped| {
                        let intervals = detect_silences(&clipped, target.sample_rate, cfg);
                        AudioJobResult::Silences {
                            clip_id: target.clip_id,
                            intervals,
                        }
                    })
                };
                let _ = tx.send(res);
                ctx.request_repaint();
            });
        match spawn_res {
            Ok(h) => self.audio_handle = Some(h),
            Err(e) => {
                self.audio_rx = None;
                self.auto_cut_on_detect = false;
                self.last_status = None;
                self.last_error = Some(format!(
                    "{}: {e}",
                    lang.t(
                        "Failed to spawn audio thread",
                        "Не удалось запустить аудио-поток"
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
        let audio_running = self.is_audio_running();
        let is_downloading = self.is_downloading();
        let is_downloading_vocal = self.is_downloading_vocal_model();
        if is_running || audio_running || is_downloading || is_downloading_vocal {
            ctx.request_repaint_after(Duration::from_millis(250));
        }

        if !self.open {
            self.was_open = false;
            return actions;
        }
        if !self.was_open {
            self.was_open = true;
            self.refresh_tinyasr_model_status();
            self.cached_vocal_model_ready = find_cached_vocal_model().is_some();
        }

        let mut window_open = self.open;
        let mut trigger_tinyasr = false;
        let mut trigger_vocal_remove = false;
        let mut trigger_denoise = false;
        let mut trigger_vocal_download = false;
        let mut trigger_cancel_vocal_download = false;
        let mut trigger_cancel = false;
        let mut trigger_download = false;
        let mut trigger_cancel_download = false;
        let mut trigger_loudness = false;
        let mut trigger_silence = false;

        egui::Window::new(lang.t("AI Studio & Captions", "AI-модели и субтитры"))
            .open(&mut window_open)
            .collapsible(false)
            .resizable(true)
            .default_width(540.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_min_width(500.0);
                egui::ScrollArea::vertical()
                    .max_height(600.0)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.weak(lang.t(
                                "Local AI & Smart Audio tools tuned for low-spec PCs (no cloud upload).",
                                "Локальные AI и Smart Audio инструменты для слабых ПК (без облака).",
                            ));
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .selectable_label(
                                            self.help_open,
                                            lang.t("Help", "Справка"),
                                        )
                                        .on_hover_text(lang.t(
                                            "Show all AI Studio dependencies and download links",
                                            "Показать все зависимости AI Studio и ссылки на скачивание",
                                        ))
                                        .clicked()
                                    {
                                        self.help_open = !self.help_open;
                                        if self.help_open {
                                            self.help_status_cache = None;
                                        }
                                    }
                                },
                            );
                        });
                        ui.add_space(6.0);

                        // --- Smart Audio Tools Section (v0.6.0) ---
                        ui.strong(lang.t(
                            "Smart Audio Tools (Selected Clip)",
                            "Умное аудио (выбранный клип)",
                        ));
                        ui.add_space(4.0);
                        let audio_target = resolve_selected_audio_target(project, primary_selected);
                        if audio_target.is_none() {
                            ui.weak(lang.t(
                                "Select a clip with audio on the timeline to run loudness normalization or silence removal.",
                                "Выберите клип со звуком на таймлайне для нормализации громкости или удаления тишины.",
                            ));
                        }
                        ui.add_enabled_ui(!audio_running && audio_target.is_some(), |ui| {
                            egui::Grid::new("ai_smart_audio_grid")
                                .num_columns(2)
                                .spacing([10.0, 6.0])
                                .show(ui, |ui| {
                                    ui.label(lang.t("Target Loudness:", "Целевая громкость:"));
                                    ui.horizontal(|ui| {
                                        egui::ComboBox::from_id_salt("ai_lufs_target")
                                            .selected_text(self.loudness_target.label(lang))
                                            .width(200.0)
                                            .show_ui(ui, |ui| {
                                                for t in LoudnessTarget::ALL {
                                                    ui.selectable_value(
                                                        &mut self.loudness_target,
                                                        t,
                                                        t.label(lang),
                                                    );
                                                }
                                            });
                                        if ui
                                            .button(lang.t(
                                                "Auto-Normalize",
                                                "Нормализовать",
                                            ))
                                            .clicked()
                                        {
                                            trigger_loudness = true;
                                        }
                                    });
                                    ui.end_row();

                                    ui.label(lang.t("Silence Threshold:", "Порог тишины:"));
                                    ui.add(
                                        egui::Slider::new(
                                            &mut self.silence_cfg.threshold_db,
                                            -60.0..=-10.0,
                                        )
                                        .suffix(" dB"),
                                    );
                                    ui.end_row();

                                    ui.label(lang.t("Min Silence:", "Мин. пауза:"));
                                    ui.add(
                                        egui::Slider::new(
                                            &mut self.silence_cfg.min_duration_secs,
                                            0.1..=3.0,
                                        )
                                        .suffix(" s"),
                                    );
                                    ui.end_row();

                                    ui.label(lang.t("Cut Padding:", "Отступ:"));
                                    ui.add(
                                        egui::Slider::new(
                                            &mut self.silence_cfg.padding_secs,
                                            0.0..=0.5,
                                        )
                                        .suffix(" s"),
                                    );
                                    ui.end_row();
                                });

                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                if audio_running {
                                    ui.spinner();
                                    ui.label(lang.t("Processing audio...", "Обработка аудио..."));
                                    if ui.button(lang.t("Cancel", "Отмена")).clicked() {
                                        self.audio_cancel_flag.store(true, Ordering::Release);
                                    }
                                } else {
                                    if ui
                                        .button(lang.t(
                                            "Auto-Detect Silences",
                                            "Найти паузы тишины",
                                        ))
                                        .clicked()
                                    {
                                        self.auto_cut_on_detect = false;
                                        trigger_silence = true;
                                    }
                                    if ui
                                        .button(lang.t(
                                            "Auto-Cut Silences (1-Click)",
                                            "Авто-вырезка пауз (1 клик)",
                                        ))
                                        .clicked()
                                    {
                                        self.auto_cut_on_detect = true;
                                        trigger_silence = true;
                                    }
                                    if let Some((cid, ref intervals)) = self.detected_silences
                                        && primary_selected == Some(cid)
                                        && project.timeline.find_clip(cid).is_some()
                                        && !intervals.is_empty()
                                        && ui
                                            .button(format!(
                                                "{} ({})",
                                                lang.t("Cut Silences", "Вырезать тишину"),
                                                intervals.len()
                                            ))
                                            .clicked()
                                    {
                                        actions.push(AiDialogAction::CutSilences {
                                            clip_id: cid,
                                            intervals: intervals.clone(),
                                        });
                                        self.detected_silences = None;
                                    }
                                }
                            });
                        });

                        if let Some((_, stats)) = self.last_loudness {
                            ui.small(format!(
                                "LUFS: {:.1} | True Peak: {:.1} dBTP | Gain: {:+.1} dB",
                                stats.integrated_lufs,
                                stats.true_peak_dbtp,
                                stats.suggested_gain_db
                            ));
                        }

                        ui.separator();

                        // --- Telegram TinyASR Subtitles Section ---
                        ui.strong(lang.t(
                            "Auto Subtitles (Telegram TinyASR — built-in)",
                            "Автосубтитры (Telegram TinyASR — встроен)",
                        ));
                        ui.add_space(4.0);
                        ui.add_enabled_ui(!is_running, |ui| {
                            egui::Grid::new("ai_tinyasr_grid")
                                .num_columns(2)
                                .spacing([10.0, 6.0])
                                .show(ui, |ui| {
                                    ui.label(lang.t("Language Pack:", "Языковой пакет:"));
                                    ui.horizontal(|ui| {
                                        let prev_model = self.tinyasr_model;
                                        ui.add_enabled_ui(!is_downloading, |ui| {
                                            egui::ComboBox::from_id_salt("ai_tinyasr_model")
                                                .selected_text(self.tinyasr_model.label(lang))
                                                .width(235.0)
                                                .show_ui(ui, |ui| {
                                                    for m in TinyAsrModel::ALL {
                                                        ui.selectable_value(
                                                            &mut self.tinyasr_model,
                                                            m,
                                                            m.label(lang),
                                                        );
                                                    }
                                                });
                                        });
                                        if self.tinyasr_model != prev_model {
                                            if let TinyAsrLanguage::Code(ref code) =
                                                self.tinyasr_lang
                                                && !self
                                                    .tinyasr_model
                                                    .languages()
                                                    .contains(&code.as_str())
                                            {
                                                self.tinyasr_lang = TinyAsrLanguage::Auto;
                                            }
                                            let found = find_tinyasr_model(self.tinyasr_model);
                                            let cur_trimmed = self.tinyasr_model_path.trim();
                                            let managed = !cur_trimmed.is_empty()
                                                && is_managed_tinyasr_path(Path::new(cur_trimmed));
                                            if cur_trimmed.is_empty() || managed {
                                                self.tinyasr_model_path = found
                                                    .as_ref()
                                                    .map(|p| p.to_string_lossy().into_owned())
                                                    .unwrap_or_default();
                                            }
                                            self.refresh_tinyasr_model_status();
                                        }
                                        if is_downloading {
                                            ui.spinner();
                                            let mb = self
                                                .download_progress_bytes
                                                .load(Ordering::Relaxed)
                                                as f64
                                                / (1024.0 * 1024.0);
                                            ui.label(format!(
                                                "{mb:.1} {}",
                                                lang.t("MB", "МБ")
                                            ));
                                            if ui.button(lang.t("Cancel", "Отмена")).clicked() {
                                                trigger_cancel_download = true;
                                            }
                                        } else {
                                            let cached_ready = self.cached_model_ready;
                                            let bundled = self.cached_model_bundled;
                                            if !bundled
                                                && ui
                                                    .button(if cached_ready {
                                                        lang.t("Re-download", "Перескачать")
                                                    } else {
                                                        lang.t("Download Model", "Скачать модель")
                                                    })
                                                    .on_hover_text(tinyasr_model_download_url(
                                                        self.tinyasr_model,
                                                    ))
                                                    .clicked()
                                            {
                                                trigger_download = true;
                                            }
                                            if cached_ready {
                                                ui.colored_label(
                                                    Color32::from_rgb(74, 222, 128),
                                                    if bundled {
                                                        lang.t("Bundled", "Встроено")
                                                    } else {
                                                        lang.t("Ready", "Готово")
                                                    },
                                                );
                                            }
                                        }
                                    });
                                    ui.end_row();

                                    ui.label(lang.t("Language:", "Язык:"));
                                    ui.horizontal(|ui| {
                                        egui::ComboBox::from_id_salt("ai_tinyasr_lang")
                                            .selected_text(self.tinyasr_lang.label(lang))
                                            .width(185.0)
                                            .show_ui(ui, |ui| {
                                                ui.selectable_value(
                                                    &mut self.tinyasr_lang,
                                                    TinyAsrLanguage::Auto,
                                                    TinyAsrLanguage::Auto.label(lang),
                                                );
                                                for &code in self.tinyasr_model.languages() {
                                                    ui.selectable_value(
                                                        &mut self.tinyasr_lang,
                                                        TinyAsrLanguage::Code(code.to_string()),
                                                        language_code_label(code, lang),
                                                    );
                                                }
                                            });
                                        ui.weak(lang.t(
                                            "Built-in SIMD CPU engine (~46 MB RAM)",
                                            "Встроенный SIMD CPU движок (~46 МБ ОЗУ)",
                                        ));
                                    });
                                    ui.end_row();

                                    ui.label(lang.t("Model File:", "Файл модели:"));
                                    ui.add_enabled_ui(!is_downloading, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.add(
                                                egui::TextEdit::singleline(
                                                    &mut self.tinyasr_model_path,
                                                )
                                                .desired_width(245.0)
                                                .hint_text(self.tinyasr_model.filename()),
                                            );
                                            if ui
                                                .button(lang.t("Auto", "Авто"))
                                                .on_hover_text(lang.t(
                                                    "Locate bundled or cached TinyASR model",
                                                    "Найти встроенную или скачанную модель TinyASR",
                                                ))
                                                .clicked()
                                            {
                                                self.tinyasr_model_path =
                                                    find_tinyasr_model(self.tinyasr_model)
                                                        .map(|p| p.to_string_lossy().into_owned())
                                                        .unwrap_or_default();
                                                self.refresh_tinyasr_model_status();
                                            }
                                            if ui.button(lang.t("Browse...", "Обзор...")).clicked()
                                                && let Some(p) = rfd::FileDialog::new()
                                                    .add_filter("TinyASR Model", &["tzf", "gz"])
                                                    .pick_file()
                                            {
                                                self.tinyasr_model_path =
                                                    p.to_string_lossy().into_owned();
                                                self.refresh_tinyasr_model_status();
                                            }
                                        });
                                    });
                                    ui.end_row();
                                });
                        });

                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.weak(lang.t("Models:", "Модели:"));
                            if ui
                                .link(lang.t(
                                    "Telegram TinyASR (GitHub)",
                                    "Telegram TinyASR (GitHub)",
                                ))
                                .on_hover_text(TINYASR_REPO_URL)
                                .clicked()
                                && let Err(e) = open_url_in_browser(TINYASR_REPO_URL)
                            {
                                ui.ctx().copy_text(TINYASR_REPO_URL.to_string());
                                self.last_error = Some(format!(
                                    "{} ({e})",
                                    lang.t(
                                        "Could not open browser — link copied to clipboard",
                                        "Не удалось открыть браузер — ссылка скопирована в буфер обмена"
                                    )
                                ));
                            }
                            ui.weak("|");
                            if ui
                                .link(lang.t(
                                    "All 75 Languages (Hugging Face)",
                                    "Все 75 языков (Hugging Face)",
                                ))
                                .on_hover_text(TINYASR_HF_URL)
                                .clicked()
                                && let Err(e) = open_url_in_browser(TINYASR_HF_URL)
                            {
                                ui.ctx().copy_text(TINYASR_HF_URL.to_string());
                                self.last_error = Some(format!(
                                    "{} ({e})",
                                    lang.t(
                                        "Could not open browser — link copied to clipboard",
                                        "Не удалось открыть браузер — ссылка скопирована в буфер обмена"
                                    )
                                ));
                            }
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
                                .add_enabled(
                                    !is_downloading,
                                    egui::Button::new(lang.t(
                                        "Generate Subtitles (TinyASR)",
                                        "Сгенерировать субтитры (TinyASR)",
                                    )),
                                )
                                .clicked()
                            {
                                trigger_tinyasr = true;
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
                        // --- Vocal Removal (FFmpeg Center-Cut + MDX-Net ONNX) ---
                        ui.strong(lang.t(
                            "Vocal Removal (Voice Remover)",
                            "Удаление голоса из аудио",
                        ));
                        ui.add_space(4.0);
                        let vocal_downloading = self.is_downloading_vocal_model();
                        let audio_busy_now = self.is_audio_running();
                        egui::Grid::new("ai_vocal_grid")
                            .num_columns(2)
                            .spacing([10.0, 6.0])
                            .show(ui, |ui| {
                                ui.label(lang.t("Method:", "Метод:"));
                                egui::ComboBox::from_id_salt("ai_vocal_mode")
                                    .selected_text(self.vocal_mode.label(lang))
                                    .width(280.0)
                                    .show_ui(ui, |ui| {
                                        for m in VocalRemovalMode::ALL {
                                            ui.selectable_value(
                                                &mut self.vocal_mode,
                                                m,
                                                m.label(lang),
                                            );
                                        }
                                    });
                                ui.end_row();

                                ui.label(lang.t("Output:", "Результат:"));
                                egui::ComboBox::from_id_salt("ai_vocal_target")
                                    .selected_text(self.vocal_stem_target.label(lang))
                                    .width(280.0)
                                    .show_ui(ui, |ui| {
                                        for t in VocalStemTarget::ALL {
                                            ui.selectable_value(
                                                &mut self.vocal_stem_target,
                                                t,
                                                t.label(lang),
                                            );
                                        }
                                    });
                                ui.end_row();

                                if self.vocal_mode == VocalRemovalMode::MdxNetOnnx {
                                    ui.label("audio-separator:");
                                    ui.horizontal(|ui| {
                                        ui.add(
                                            egui::TextEdit::singleline(&mut self.vocal_cli_path)
                                                .desired_width(220.0)
                                                .hint_text("audio-separator"),
                                        );
                                        if ui.button(lang.t("Auto", "Авто")).clicked() {
                                            self.vocal_cli_path = detect_audio_separator_binary();
                                        }
                                        if ui.button(lang.t("Browse...", "Обзор...")).clicked()
                                            && let Some(p) = rfd::FileDialog::new()
                                                .add_filter("Executable", &["exe", "cmd", "bat", "bin"])
                                                .pick_file()
                                        {
                                            self.vocal_cli_path =
                                                p.to_string_lossy().into_owned();
                                        }
                                    });
                                    ui.end_row();

                                    ui.label(lang.t("ONNX Model:", "ONNX-модель:"));
                                    ui.horizontal(|ui| {
                                        ui.add_enabled_ui(!vocal_downloading, |ui| {
                                            ui.add(
                                                egui::TextEdit::singleline(
                                                    &mut self.vocal_model_path,
                                                )
                                                .desired_width(220.0)
                                                .hint_text(mdx_vocal_model_filename()),
                                            );
                                            if ui.button(lang.t("Browse...", "Обзор...")).clicked()
                                                && let Some(p) = rfd::FileDialog::new()
                                                    .add_filter("ONNX Model", &["onnx"])
                                                    .pick_file()
                                            {
                                                self.vocal_model_path =
                                                    p.to_string_lossy().into_owned();
                                            }
                                        });
                                        if vocal_downloading {
                                            let mb = self
                                                .vocal_download_progress_bytes
                                                .load(Ordering::Relaxed)
                                                as f64
                                                / (1024.0 * 1024.0);
                                            ui.label(format!(
                                                "{mb:.1} {}",
                                                lang.t("MB", "МБ")
                                            ));
                                            if ui.button(lang.t("Cancel", "Отмена")).clicked() {
                                                trigger_cancel_vocal_download = true;
                                            }
                                        } else if ui
                                            .button(if self.cached_vocal_model_ready {
                                                lang.t("Re-download", "Перескачать")
                                            } else {
                                                lang.t("Download", "Скачать")
                                            })
                                            .on_hover_text(mdx_vocal_model_download_url())
                                            .clicked()
                                        {
                                            trigger_vocal_download = true;
                                        }
                                    });
                                    ui.end_row();
                                }
                            });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(
                                    !audio_busy_now,
                                    egui::Button::new(lang.t(
                                        "Remove Vocals",
                                        "Удалить голос",
                                    )),
                                )
                                .clicked()
                            {
                                trigger_vocal_remove = true;
                            }
                            if ui
                                .add_enabled(
                                    !audio_busy_now,
                                    egui::Button::new(lang.t(
                                        "Denoise (FFmpeg)",
                                        "Шумоподавление (FFmpeg)",
                                    )),
                                )
                                .on_hover_text(
                                    "highpass=f=80,afftdn=nf=-25 -> *_denoised.wav",
                                )
                                .clicked()
                            {
                                trigger_denoise = true;
                            }
                            if self.vocal_mode == VocalRemovalMode::FfmpegCenterCut {
                                ui.weak(lang.t(
                                    "Instant stereo L-R fallback (no model needed).",
                                    "Мгновенный стерео L-R fallback (без модели).",
                                ));
                            } else {
                                ui.weak(lang.t(
                                    "Requires audio-separator CLI + ONNX model.",
                                    "Требуется audio-separator CLI и ONNX-модель.",
                                ));
                            }
                        });
                        if let Some(out_path) = self.last_vocal_output.clone() {
                            ui.horizontal(|ui| {
                                ui.small(format!(
                                    "{}: {}",
                                    lang.t("Saved", "Сохранено"),
                                    out_path.display()
                                ));
                                if ui
                                    .small_button(lang.t("Import", "Импортировать"))
                                    .on_hover_text(lang.t(
                                        "Import processed audio file into project",
                                        "Импортировать обработанный аудиофайл в проект",
                                    ))
                                    .clicked()
                                {
                                    actions.push(AiDialogAction::ImportAudioFile(out_path));
                                }
                            });
                        }

                        ui.separator();

                        ui.strong(lang.t(
                            "Background Removal (Preview / Coming Soon)",
                            "Удаление фона (скоро)",
                        ));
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
                                            ui.selectable_value(
                                                &mut self.bg_model,
                                                m,
                                                m.label(lang),
                                            );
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
                                                .add_filter(
                                                    "ONNX / Executable",
                                                    &["onnx", "exe", "bin"],
                                                )
                                                .pick_file()
                                        {
                                            self.bg_model_path =
                                                p.to_string_lossy().into_owned();
                                        }
                                    });
                                    ui.end_row();
                                }
                            });

                        ui.separator();

                        if !self.draft_chapters_text.is_empty() {
                            ui.horizontal(|ui| {
                                ui.strong(lang.t("Draft Chapters", "Черновик глав"));
                                if ui.small_button(lang.t("Copy", "Копировать")).clicked() {
                                    ctx.copy_text(self.draft_chapters_text.clone());
                                }
                                if ui.small_button("x").clicked() {
                                    self.draft_chapters_text.clear();
                                }
                            });
                            ui.add(
                                egui::TextEdit::multiline(&mut self.draft_chapters_text)
                                    .desired_rows(4)
                                    .desired_width(f32::INFINITY),
                            );
                            ui.add_space(4.0);
                        }

                        // --- Subtitles Import / Export & List ---
                        ui.horizontal(|ui| {
                            ui.strong(format!(
                                "{} ({})",
                                lang.t("Project Subtitles", "Субтитры проекта"),
                                project.timeline.captions.len()
                            ));
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add_enabled(
                                            !project.timeline.captions.is_empty(),
                                            egui::Button::new(lang.t("Chapters", "Главы")),
                                        )
                                        .on_hover_text(lang.t(
                                            "Draft timestamped chapters from subtitles",
                                            "Сформировать черновик глав из субтитров",
                                        ))
                                        .clicked()
                                    {
                                        let ch = draft_chapters_from_captions(
                                            &project.timeline.captions,
                                            2.0,
                                            10.0,
                                        );
                                        self.draft_chapters_text = ch
                                            .into_iter()
                                            .map(|(t, title)| {
                                                format!("{} {title}", format_chapter_timestamp(t))
                                            })
                                            .collect::<Vec<_>>()
                                            .join("\n");
                                    }
                                    let captions_locked = project.timeline.captions_locked;
                                    if ui
                                        .add_enabled(
                                            !project.timeline.captions.is_empty()
                                                && !captions_locked,
                                            egui::Button::new(lang.t("Clear", "Очистить")),
                                        )
                                        .on_disabled_hover_text(if captions_locked {
                                            lang.t(
                                                "Captions track is locked",
                                                "Дорожка субтитров заблокирована",
                                            )
                                        } else {
                                            ""
                                        })
                                        .clicked()
                                    {
                                        let msg = lang
                                            .t("Subtitles cleared", "Субтитры очищены")
                                            .to_string();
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
                                        .add_enabled(
                                            !captions_locked,
                                            egui::Button::new(
                                                lang.t("Import SRT/VTT", "Импорт SRT/VTT"),
                                            ),
                                        )
                                        .on_disabled_hover_text(lang.t(
                                            "Captions track is locked",
                                            "Дорожка субтитров заблокирована",
                                        ))
                                        .clicked()
                                        && let Some(path) = rfd::FileDialog::new()
                                            .add_filter("Subtitles", &["srt", "vtt"])
                                            .pick_file()
                                    {
                                        match std::fs::read_to_string(&path) {
                                            Ok(content) => {
                                                let is_vtt = is_webvtt_content(&content)
                                                    || path
                                                        .extension()
                                                        .and_then(|e| e.to_str())
                                                        .is_some_and(|e| {
                                                            e.eq_ignore_ascii_case("vtt")
                                                        });
                                                let cues = if is_vtt {
                                                    parse_vtt(&content)
                                                } else {
                                                    parse_srt(&content)
                                                };
                                                if cues.is_empty() {
                                                    self.last_status = None;
                                                    self.last_error = Some(
                                                        lang.t(
                                                            "No valid subtitle cues found in file. Existing subtitles were kept.",
                                                            "В файле не найдено корректных субтитров. Текущие субтитры сохранены.",
                                                        )
                                                        .to_string(),
                                                    );
                                                } else {
                                                    let msg = format!(
                                                        "{}: {}",
                                                        lang.t(
                                                            "Imported cues",
                                                            "Импортировано реплик"
                                                        ),
                                                        cues.len()
                                                    );
                                                    self.last_error = None;
                                                    self.last_status = Some(msg.clone());
                                                    actions.push(AiDialogAction::ReplaceCaptions(
                                                        cues,
                                                    ));
                                                    actions.push(AiDialogAction::Status(msg));
                                                }
                                            }
                                            Err(e) => {
                                                self.last_error = Some(format!(
                                                    "{}: {e}",
                                                    lang.t(
                                                        "Failed to read file",
                                                        "Не удалось прочитать файл"
                                                    )
                                                ));
                                            }
                                        }
                                    }
                                },
                            );
                        });

                        ui.add_space(4.0);
                        if project.timeline.captions.is_empty() {
                            ui.weak(lang.t(
                                "No subtitles yet. Import an .srt/.vtt file or run TinyASR above.",
                                "Субтитров пока нет. Импортируйте .srt/.vtt или запустите TinyASR выше.",
                            ));
                        } else {
                            let fps = project.settings.fps;
                            let captions_locked = project.timeline.captions_locked;
                            egui::ScrollArea::vertical()
                                .id_salt("ai_captions_list")
                                .max_height(140.0)
                                .show(ui, |ui| {
                                    for (idx, cue) in project.timeline.captions.iter().enumerate() {
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui
                                                    .add_enabled(
                                                        !captions_locked,
                                                        egui::Button::new("x").small(),
                                                    )
                                                    .on_hover_text(lang.t(
                                                        "Remove subtitle cue",
                                                        "Удалить субтитр",
                                                    ))
                                                    .clicked()
                                                {
                                                    actions.push(AiDialogAction::RemoveCaption(
                                                        cue.id,
                                                    ));
                                                }
                                                ui.with_layout(
                                                    egui::Layout::left_to_right(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        ui.monospace(format!(
                                                            "{:>2}. {} - {}",
                                                            idx + 1,
                                                            cue.start.format_timecode(fps),
                                                            cue.end.format_timecode(fps)
                                                        ));
                                                        let preview_text =
                                                            cue.text.replace('\n', " ");
                                                        ui.add(
                                                            egui::Label::new(preview_text)
                                                                .truncate(),
                                                        )
                                                        .on_hover_text(&cue.text);
                                                    },
                                                );
                                            },
                                        );
                                    }
                                });
                        }
                    });
            });

        self.open = window_open;

        if self.help_open {
            let mut help_open = self.help_open;
            egui::Window::new(lang.t(
                "AI Studio — Dependencies & Downloads",
                "AI Studio — зависимости и ссылки",
            ))
            .open(&mut help_open)
            .collapsible(false)
            .resizable(true)
            .default_width(560.0)
            .anchor(egui::Align2::CENTER_CENTER, [24.0, 24.0])
            .show(ctx, |ui| {
                ui.set_min_width(480.0);
                egui::ScrollArea::vertical()
                    .max_height(520.0)
                    .show(ui, |ui| {
                        let mut refresh_deps = false;
                        ui.horizontal(|ui| {
                            ui.strong(lang.t("Dependency Status", "Статус зависимостей"));
                            if ui.small_button(lang.t("Refresh", "Обновить")).clicked() {
                                refresh_deps = true;
                            }
                        });
                        if refresh_deps || self.help_status_cache.is_none() {
                            let model_trimmed = self.tinyasr_model_path.trim();
                            let extra_dir = if !model_trimmed.is_empty() {
                                Path::new(model_trimmed).parent()
                            } else {
                                None
                            };
                            self.help_status_cache = Some([
                                !model_trimmed.is_empty() && Path::new(model_trimmed).is_file(),
                                find_silero_vad(extra_dir).is_some(),
                                find_tinylid(extra_dir).is_some(),
                                command_exists_on_path("ffmpeg"),
                                command_exists_on_path(self.vocal_cli_path.trim()),
                                command_exists_on_path("curl"),
                                !self.vocal_model_path.trim().is_empty()
                                    && Path::new(self.vocal_model_path.trim()).is_file(),
                            ]);
                        }
                        let st = self.help_status_cache.unwrap_or([false; 7]);
                        let ok_color = egui::Color32::from_rgb(76, 175, 80);
                        let miss_color = egui::Color32::from_rgb(229, 115, 115);
                        egui::Grid::new("ai_help_status_grid")
                            .num_columns(2)
                            .spacing([12.0, 2.0])
                            .show(ui, |ui| {
                                ui.label("Telegram TinyASR");
                                ui.colored_label(
                                    ok_color,
                                    lang.t("Built-in", "Встроен"),
                                );
                                ui.end_row();
                                let checks: [(&str, bool); 7] = [
                                    ("TinyASR model (.tzf.gz)", st[0]),
                                    ("Silero VAD (silero_vad.onnx.gz)", st[1]),
                                    ("TinyLID (tinylid.bin.gz)", st[2]),
                                    ("ffmpeg", st[3]),
                                    ("audio-separator", st[4]),
                                    ("curl", st[5]),
                                    ("MDX-Net model", st[6]),
                                ];
                                for (name, ok) in checks {
                                    ui.label(name);
                                    ui.colored_label(
                                        if ok { ok_color } else { miss_color },
                                        if ok {
                                            lang.t("Found", "Найден")
                                        } else {
                                            lang.t("Missing", "Не найден")
                                        },
                                    );
                                    ui.end_row();
                                }
                            });
                        ui.separator();

                        ui.strong(lang.t(
                            "1. Telegram TinyASR (Built-in Auto Subtitles)",
                            "1. Telegram TinyASR (встроенные автосубтитры)",
                        ));
                        ui.small(lang.t(
                            "Compiled directly into Kadr (Apache-2.0, zero external CLI required). The release .zip bundles EN/RU/UK + Silero VAD + TinyLID in models/tinyasr/.",
                            "Встроен прямо в Kadr (Apache-2.0, внешний CLI не требуется). Релизный .zip включает EN/RU/UK + Silero VAD + TinyLID в папке models/tinyasr/.",
                        ));
                        ui.hyperlink_to(
                            "GitHub: dkaraush/tinyasr",
                            TINYASR_REPO_URL,
                        );

                        ui.separator();

                        ui.strong(lang.t(
                            "2. TinyASR Language Packs (75 Languages, ~30–38 MB each)",
                            "2. Языковые пакеты TinyASR (75 языков, ~30–38 МБ каждый)",
                        ));
                        ui.hyperlink_to(
                            lang.t(
                                "Hugging Face repository (TelegramMessenger/TinyASR)",
                                "Репозиторий Hugging Face (TelegramMessenger/TinyASR)",
                            ),
                            TINYASR_HF_URL,
                        );
                        for model in [
                            TinyAsrModel::EnRuUk,
                            TinyAsrModel::EnEsItPt,
                            TinyAsrModel::FrDe,
                            TinyAsrModel::KkKy,
                            TinyAsrModel::Uz,
                            TinyAsrModel::TrAz,
                        ] {
                            ui.hyperlink_to(
                                model.label(lang),
                                tinyasr_model_download_url(model),
                            );
                        }

                        ui.separator();

                        ui.strong(lang.t(
                            "3. FFmpeg (Audio Extraction & Center-Cut Vocal Removal)",
                            "3. FFmpeg (извлечение аудио и удаление голоса Center-Cut)",
                        ));
                        ui.hyperlink_to(
                            lang.t("Official FFmpeg downloads", "Официальный сайт FFmpeg"),
                            "https://ffmpeg.org/download.html",
                        );
                        ui.hyperlink_to(
                            lang.t(
                                "Windows builds (Gyan.dev)",
                                "Сборки для Windows (Gyan.dev)",
                            ),
                            "https://www.gyan.dev/ffmpeg/builds/",
                        );

                        ui.separator();

                        ui.strong(lang.t(
                            "4. audio-separator CLI (AI Vocal Removal)",
                            "4. audio-separator CLI (AI-удаление голоса)",
                        ));
                        ui.hyperlink_to(
                            "GitHub: nomadkaraoke/python-audio-separator",
                            "https://github.com/nomadkaraoke/python-audio-separator",
                        );
                        ui.small(lang.t(
                            "Install: pip install \"audio-separator[cpu]\" (or [dml] for DirectML on Windows)",
                            "Установка: pip install \"audio-separator[cpu]\" (или [dml] для DirectML на Windows)",
                        ));

                        ui.separator();

                        ui.strong(lang.t(
                            "5. MDX-Net ONNX Model (~67 MB, AI Vocal Removal)",
                            "5. Модель MDX-Net ONNX (~67 МБ, AI-удаление голоса)",
                        ));
                        ui.hyperlink_to(
                            mdx_vocal_model_filename(),
                            mdx_vocal_model_download_url(),
                        );
                        ui.hyperlink_to(
                            lang.t(
                                "Hugging Face repository (seanghay/uvr_models)",
                                "Репозиторий Hugging Face (seanghay/uvr_models)",
                            ),
                            "https://huggingface.co/seanghay/uvr_models/tree/main",
                        );

                        ui.separator();

                        ui.strong(lang.t(
                            "6. System Utilities (Background Downloads)",
                            "6. Системные утилиты (фоновые загрузки)",
                        ));
                        ui.hyperlink_to(
                            lang.t(
                                "curl (built into Windows 10/11, macOS, Linux)",
                                "curl (встроен в Windows 10/11, macOS, Linux)",
                            ),
                            "https://curl.se/download.html",
                        );
                    });
            });
            self.help_open = help_open;
        }

        if trigger_cancel {
            self.cancel_flag.store(true, Ordering::Release);
            self.last_status = Some(
                lang.t("Cancelling TinyASR...", "Отмена TinyASR...")
                    .to_string(),
            );
        }

        if trigger_cancel_download {
            self.download_cancel_flag.store(true, Ordering::Release);
            self.last_status = Some(
                lang.t("Cancelling model download...", "Отмена загрузки модели...")
                    .to_string(),
            );
        }

        if trigger_download {
            self.start_model_download(ctx.clone(), self.tinyasr_model, lang);
        }

        if trigger_loudness
            && let Some(target) = resolve_selected_audio_target(project, primary_selected)
        {
            self.start_audio_loudness(ctx.clone(), target, self.loudness_target.lufs(), lang);
        }

        if trigger_silence
            && let Some(target) = resolve_selected_audio_target(project, primary_selected)
        {
            let auto_cut = self.auto_cut_on_detect;
            self.start_audio_silence(ctx.clone(), target, self.silence_cfg, auto_cut, lang);
        }

        if trigger_cancel_vocal_download {
            self.vocal_download_cancel_flag
                .store(true, Ordering::Release);
            self.last_status = Some(
                lang.t(
                    "Cancelling MDX-Net model download...",
                    "Отмена загрузки модели MDX-Net...",
                )
                .to_string(),
            );
        }

        if trigger_vocal_download {
            self.start_vocal_model_download(ctx.clone(), lang);
        }

        if trigger_denoise {
            if let Some(media_path) = resolve_source_media_path(project, primary_selected) {
                self.start_audio_denoise(ctx.clone(), media_path, lang);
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

        if trigger_vocal_remove {
            if let Some(media_path) = resolve_source_media_path(project, primary_selected) {
                self.start_vocal_removal(ctx.clone(), media_path, lang);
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

        if trigger_tinyasr {
            match resolve_transcription_target(project, primary_selected, lang) {
                Ok(target) => {
                    self.start_tinyasr(ctx.clone(), target, lang);
                }
                Err(err) => {
                    self.last_status = None;
                    self.last_error = Some(err);
                }
            }
        }

        actions
    }
}

/// Maximum in-memory stereo `f32` buffer allowed for clip audio analysis (512 MiB).
const MAX_AUDIO_ANALYSIS_BYTES: usize = 512 * 1024 * 1024;

/// Streams only `[target.source_in, target.source_end)` from disk instead of buffering the whole
/// source file in RAM, and rejects clip ranges whose PCM buffer would exceed
/// `MAX_AUDIO_ANALYSIS_BYTES`.
fn decode_clip_audio_range(
    target: &ClipAudioTarget,
    cancel: &AtomicBool,
    lang: Language,
) -> Result<Vec<f32>, String> {
    let duration = target
        .source_end
        .saturating_sub(target.source_in)
        .max(Time::ZERO);
    let sample_rate = target.sample_rate.max(1);
    let start_frame =
        ((target.source_in.as_secs_f64() * sample_rate as f64).round() as i64).max(0) as u64;
    let total_frames = ((duration.as_secs_f64() * sample_rate as f64).round() as i64).max(0) as u64;
    if total_frames == 0 {
        return Ok(Vec::new());
    }

    let total_samples = total_frames.saturating_mul(2);
    let est_bytes = total_samples.saturating_mul(std::mem::size_of::<f32>() as u64);
    if est_bytes > MAX_AUDIO_ANALYSIS_BYTES as u64 {
        let est_mb = est_bytes / (1024 * 1024);
        return Err(match lang {
            Language::En => format!(
                "Clip audio is too large for in-memory analysis (~{est_mb} MB, limit 512 MB). Trim the clip first."
            ),
            Language::Ru => format!(
                "Аудио клипа слишком велико для анализа в памяти (~{est_mb} МБ, лимит 512 МБ). Сначала обрежьте клип."
            ),
        });
    }

    let end_frame = start_frame.saturating_add(total_frames);
    let mut out = Vec::new();
    out.try_reserve(total_samples as usize).map_err(|_| {
        lang.t(
            "Not enough memory for clip audio analysis.",
            "Недостаточно памяти для анализа аудио клипа.",
        )
        .to_string()
    })?;
    let mut cur_frame: u64 = 0;

    decode_audio_streaming_cancellable(&target.path, target.stream_index, sample_rate, |chunk| {
        if cancel.load(Ordering::Acquire) || cur_frame >= end_frame {
            return false;
        }
        let chunk_frames = (chunk.len() / 2) as u64;
        if chunk_frames == 0 {
            return true;
        }
        let chunk_end = cur_frame.saturating_add(chunk_frames);
        if chunk_end > start_frame {
            let copy_start = start_frame.saturating_sub(cur_frame) as usize;
            let copy_end = end_frame.min(chunk_end).saturating_sub(cur_frame) as usize;
            if copy_start < copy_end {
                let s0 = copy_start * 2;
                let s1 = (copy_end * 2).min(chunk.len());
                if s0 < s1 {
                    out.extend_from_slice(&chunk[s0..s1]);
                }
            }
        }
        cur_frame = chunk_end;
        cur_frame < end_frame && !cancel.load(Ordering::Acquire)
    })
    .map_err(|e| {
        format!(
            "{}: {e}",
            lang.t("Audio decode failed", "Ошибка декодирования аудио")
        )
    })?;

    if cancel.load(Ordering::Acquire) {
        return Err(lang.t("Cancelled", "Отменено").to_string());
    }
    Ok(out)
}

/// Zero-LLM YouTube auto-chaptering helper.
/// Groups non-empty caption cues by pause gaps `>= min_gap_secs` (while enforcing a minimum
/// chapter duration of `min_chapter_secs`) and returns `(start_secs, draft_title)` pairs.
pub fn draft_chapters_from_captions(
    cues: &[kadr_core::CaptionCue],
    min_gap_secs: f64,
    min_chapter_secs: f64,
) -> Vec<(f64, String)> {
    let mut ordered: Vec<&kadr_core::CaptionCue> = cues
        .iter()
        .filter(|c| c.text.chars().any(|ch| ch.is_alphanumeric()))
        .collect();
    if ordered.is_empty() {
        return Vec::new();
    }
    ordered.sort_by(|a, b| a.start.as_secs_f64().total_cmp(&b.start.as_secs_f64()));

    let min_gap = if min_gap_secs.is_finite() {
        min_gap_secs.max(0.0)
    } else {
        0.0
    };
    let min_chapter = if min_chapter_secs.is_finite() {
        min_chapter_secs.max(0.0)
    } else {
        0.0
    };

    let first = ordered[0];
    let first_start = first.start.as_secs_f64().max(0.0);
    let mut chapter_start = first_start;
    let mut prev_end = first.end.as_secs_f64().max(first_start);
    let mut chapters = vec![(first_start, draft_chapter_title(&first.text))];

    for cue in &ordered[1..] {
        let start = cue.start.as_secs_f64().max(0.0);
        let end = cue.end.as_secs_f64().max(start);
        let gap = start - prev_end;
        let chapter_len = start - chapter_start;
        if gap >= min_gap && chapter_len >= min_chapter {
            chapters.push((start, draft_chapter_title(&cue.text)));
            chapter_start = start;
        }
        prev_end = prev_end.max(end);
    }

    chapters
}

fn draft_chapter_title(text: &str) -> String {
    const MAX_WORDS: usize = 6;
    const MAX_CHARS: usize = 60;
    let mut title = String::new();
    for word in text.split_whitespace().take(MAX_WORDS) {
        let cleaned = word.trim_matches(|c: char| {
            matches!(
                c,
                '"' | '\'' | '(' | ')' | '[' | ']' | ',' | ';' | ':' | '!' | '?' | '.'
            )
        });
        if cleaned.is_empty() {
            continue;
        }
        let sep = usize::from(!title.is_empty());
        if !title.is_empty() && title.chars().count() + sep + cleaned.chars().count() > MAX_CHARS {
            break;
        }
        if !title.is_empty() {
            title.push(' ');
        }
        title.push_str(cleaned);
    }
    if title.is_empty() {
        text.split_whitespace()
            .take(MAX_WORDS)
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        title
    }
}

fn resolve_selected_audio_target(
    project: &Project,
    primary_selected: Option<ClipId>,
) -> Option<ClipAudioTarget> {
    let cid = primary_selected?;
    let (_, clip) = project.timeline.find_clip(cid)?;
    let asset = project.media.get(clip.source)?;
    let audio = asset.audio.as_ref()?;
    Some(ClipAudioTarget {
        clip_id: cid,
        path: asset.path.clone(),
        stream_index: audio.stream_index.0,
        source_in: clip.source_in,
        source_end: clip.source_end(),
        sample_rate: project.settings.sample_rate.max(8_000),
    })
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

fn open_url_in_browser(url: &str) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut c = ProcessCommand::new("cmd");
        c.args(["/C", "start", "", url])
            .creation_flags(CREATE_NO_WINDOW);
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = ProcessCommand::new("open");
        c.arg(url);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut c = ProcessCommand::new("xdg-open");
        c.arg(url);
        c
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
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
    use std::io::{Read, Seek, SeekFrom};
    const MAX_TAIL_BYTES: u64 = 16 * 1024;
    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if len > MAX_TAIL_BYTES {
        let _ = file.seek(SeekFrom::End(-(MAX_TAIL_BYTES as i64)));
    }
    let mut buf = Vec::with_capacity(len.min(MAX_TAIL_BYTES) as usize);
    if file.read_to_end(&mut buf).is_err() {
        return String::new();
    }
    let raw = String::from_utf8_lossy(&buf);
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

struct PartFileGuard {
    path: PathBuf,
    keep: bool,
}

impl PartFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, keep: false }
    }

    fn disarm(&mut self) {
        self.keep = true;
    }
}

impl Drop for PartFileGuard {
    fn drop(&mut self) {
        if !self.keep {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

static DOWNLOAD_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn verify_gzip_header(path: &Path) -> io::Result<bool> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut magic = [0u8; 2];
    let n = f.read(&mut magic)?;
    Ok(n == 2 && magic == [0x1f, 0x8b])
}

fn replace_file_atomically(part_path: &Path, final_path: &Path) -> io::Result<()> {
    let parent = final_path.parent().unwrap_or_else(|| Path::new("."));
    let filename = final_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("model.bin");
    let seq = DOWNLOAD_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let backup_path = parent.join(format!(".{filename}.bak.{}.{seq}", std::process::id()));

    let had_existing = final_path.exists();
    if had_existing {
        let _ = std::fs::remove_file(&backup_path);
        std::fs::rename(final_path, &backup_path)?;
    }

    match std::fs::rename(part_path, final_path) {
        Ok(()) => {
            if had_existing {
                let _ = std::fs::remove_file(&backup_path);
            }
            Ok(())
        }
        Err(err) => {
            if had_existing {
                let _ = std::fs::rename(&backup_path, final_path);
            }
            Err(err)
        }
    }
}

fn download_tinyasr_file(
    url: &str,
    final_path: &Path,
    base_progress: u64,
    cancel: &AtomicBool,
    progress_bytes: &AtomicU64,
    ui_lang: Language,
) -> Result<u64, String> {
    if cancel.load(Ordering::Acquire) {
        return Err(ui_lang
            .t("Model download cancelled", "Загрузка модели отменена")
            .to_string());
    }

    let filename = final_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("model.bin");
    let parent = final_path.parent().unwrap_or_else(|| Path::new("."));
    let seq = DOWNLOAD_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let part_path = parent.join(format!(".{filename}.part.{pid}.{seq}"));
    let stderr_path = parent.join(format!(".{filename}.stderr.{pid}.{seq}.tmp"));
    let _ = std::fs::remove_file(&part_path);
    let mut part_guard = PartFileGuard::new(part_path.clone());
    let _stderr_guard = PartFileGuard::new(stderr_path.clone());

    let stderr_file = std::fs::File::create(&stderr_path)
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());
    let mut cmd = ProcessCommand::new("curl");
    cmd.arg("-fL")
        .arg("--proto")
        .arg("=https")
        .arg("--tlsv1.2")
        .arg("--proto-redir")
        .arg("=https")
        .arg("--connect-timeout")
        .arg("20")
        .arg("--speed-limit")
        .arg("10240")
        .arg("--speed-time")
        .arg("30")
        .arg("-sS")
        .arg("-o")
        .arg(&part_path)
        .arg(url)
        .stdout(Stdio::null())
        .stderr(stderr_file);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let raw_child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(ui_lang
                .t(
                    "System 'curl' binary not found. Download the TinyASR model manually via the Hugging Face link below.",
                    "Системный 'curl' не найден. Скачайте модель TinyASR вручную по ссылке Hugging Face ниже.",
                )
                .to_string());
        }
        Err(e) => {
            return Err(format!(
                "{}: {e}",
                ui_lang.t("Failed to launch curl", "Не удалось запустить curl")
            ));
        }
    };
    let mut child = ChildGuard::new(raw_child);

    loop {
        if cancel.load(Ordering::Acquire) {
            child.kill_and_wait();
            return Err(ui_lang
                .t("Model download cancelled", "Загрузка модели отменена")
                .to_string());
        }
        if let Ok(meta) = std::fs::metadata(&part_path) {
            progress_bytes.store(base_progress.saturating_add(meta.len()), Ordering::Relaxed);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    let tail = read_stderr_tail(&stderr_path);
                    let detail = if tail.is_empty() {
                        format!("{filename}, {status}")
                    } else {
                        format!("{filename}, {status}: {tail}")
                    };
                    return Err(format!(
                        "{} ({detail})",
                        ui_lang.t(
                            "Model download failed (curl exited with error)",
                            "Ошибка загрузки модели (curl завершился с ошибкой)"
                        )
                    ));
                }
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(200)),
            Err(e) => {
                child.kill_and_wait();
                return Err(format!(
                    "{}: {e}",
                    ui_lang.t("Error waiting for curl", "Ошибка ожидания curl")
                ));
            }
        }
    }

    let size = std::fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
    if size == 0 {
        return Err(ui_lang
            .t(
                "Downloaded model file is empty",
                "Скачанный файл модели пуст",
            )
            .to_string());
    }
    if filename.ends_with(".gz") && !verify_gzip_header(&part_path).unwrap_or(false) {
        return Err(format!(
            "{} ({filename})",
            ui_lang.t(
                "Downloaded file is corrupted (invalid gzip header)",
                "Скачанный файл повреждён (неверный заголовок gzip)"
            )
        ));
    }
    progress_bytes.store(base_progress.saturating_add(size), Ordering::Relaxed);

    replace_file_atomically(&part_path, final_path).map_err(|e| {
        format!(
            "{}: {e}",
            ui_lang.t(
                "Failed to finalize downloaded model file",
                "Не удалось сохранить скачанный файл модели"
            )
        )
    })?;
    part_guard.disarm();
    Ok(size)
}

fn run_tinyasr_model_download(
    model: TinyAsrModel,
    cancel: &AtomicBool,
    progress_bytes: &AtomicU64,
    ui_lang: Language,
) -> Result<PathBuf, String> {
    if cancel.load(Ordering::Acquire) {
        return Err(ui_lang
            .t("Model download cancelled", "Загрузка модели отменена")
            .to_string());
    }

    let models_dir = default_tinyasr_models_dir();
    std::fs::create_dir_all(&models_dir).map_err(|e| {
        format!(
            "{}: {e}",
            ui_lang.t(
                "Failed to create TinyASR models directory",
                "Не удалось создать папку для моделей TinyASR"
            )
        )
    })?;

    let mut downloaded_total: u64 = 0;

    // Ensure Silero VAD (required by TinyASR) is available either bundled or in cache.
    if find_silero_vad(Some(&models_dir)).is_none() {
        let vad_dst = models_dir.join(SILERO_VAD_FILENAME);
        let vad_url = tinyasr_asset_download_url(SILERO_VAD_FILENAME);
        downloaded_total = downloaded_total.saturating_add(download_tinyasr_file(
            &vad_url,
            &vad_dst,
            downloaded_total,
            cancel,
            progress_bytes,
            ui_lang,
        )?);
    }

    // Ensure TinyLID (used for Auto language detection) is available either bundled or in cache.
    if find_tinylid(Some(&models_dir)).is_none() {
        let lid_dst = models_dir.join(TINYLID_FILENAME);
        let lid_url = tinyasr_asset_download_url(TINYLID_FILENAME);
        downloaded_total = downloaded_total.saturating_add(download_tinyasr_file(
            &lid_url,
            &lid_dst,
            downloaded_total,
            cancel,
            progress_bytes,
            ui_lang,
        )?);
    }

    let final_path = models_dir.join(model.filename());
    let url = tinyasr_model_download_url(model);
    let _ = download_tinyasr_file(
        &url,
        &final_path,
        downloaded_total,
        cancel,
        progress_bytes,
        ui_lang,
    )?;

    Ok(final_path)
}

pub fn mdx_vocal_model_filename() -> &'static str {
    "UVR-MDX-NET-Inst_HQ_3.onnx"
}

pub fn mdx_vocal_model_download_url() -> &'static str {
    "https://huggingface.co/seanghay/uvr_models/resolve/main/UVR-MDX-NET-Inst_HQ_3.onnx"
}

pub fn default_vocal_models_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    if let Ok(local) = std::env::var("LOCALAPPDATA")
        && !local.trim().is_empty()
    {
        return PathBuf::from(local).join("kadr").join("vocal_models");
    }
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg).join("kadr").join("vocal_models");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home)
            .join(".cache")
            .join("kadr")
            .join("vocal_models");
    }
    std::env::temp_dir().join("kadr").join("vocal_models")
}

fn find_cached_vocal_model() -> Option<PathBuf> {
    let path = default_vocal_models_dir().join(mdx_vocal_model_filename());
    let meta = std::fs::metadata(&path).ok()?;
    (meta.is_file() && meta.len() > 0).then_some(path)
}

fn detect_audio_separator_binary() -> String {
    let names: &[&str] = if cfg!(windows) {
        &["audio-separator.exe", "audio-separator.cmd"]
    } else {
        &["audio-separator"]
    };
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return candidate.to_string_lossy().into_owned();
                }
            }
        }
    }
    "audio-separator".to_string()
}

pub fn command_exists_on_path(bin: &str) -> bool {
    let p = Path::new(bin);
    if p.components().count() > 1 {
        return p.is_file();
    }
    let exts: &[&str] = if cfg!(windows) {
        &["", ".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for ext in exts {
                let candidate = if ext.is_empty()
                    || (bin.len() >= ext.len()
                        && bin[bin.len() - ext.len()..].eq_ignore_ascii_case(ext))
                {
                    dir.join(bin)
                } else {
                    dir.join(format!("{bin}{ext}"))
                };
                if candidate.is_file() {
                    return true;
                }
            }
        }
    }
    false
}

#[allow(dead_code)]
pub fn vocal_output_path_for(media_path: &Path) -> PathBuf {
    vocal_output_path_for_target(media_path, VocalStemTarget::Instrumental)
}

pub fn vocal_output_path_for_target(media_path: &Path, target: VocalStemTarget) -> PathBuf {
    let parent = media_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = media_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("audio");
    let suffix = match target {
        VocalStemTarget::Instrumental => "_no_vocals.wav",
        VocalStemTarget::VocalsOnly => "_vocals.wav",
    };
    parent.join(format!("{stem}{suffix}"))
}

pub fn denoised_output_path_for(media_path: &Path) -> PathBuf {
    let parent = media_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = media_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("audio");
    parent.join(format!("{stem}_denoised.wav"))
}

fn format_chapter_timestamp(secs: f64) -> String {
    let total = secs.max(0.0).floor() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

fn run_vocal_model_download(
    cancel: &AtomicBool,
    progress_bytes: &AtomicU64,
    ui_lang: Language,
) -> Result<PathBuf, String> {
    if cancel.load(Ordering::Acquire) {
        return Err(ui_lang
            .t("MDX-Net download cancelled", "Загрузка MDX-Net отменена")
            .to_string());
    }
    let models_dir = default_vocal_models_dir();
    std::fs::create_dir_all(&models_dir).map_err(|e| {
        format!(
            "{}: {e}",
            ui_lang.t(
                "Failed to create vocal models directory",
                "Не удалось создать папку моделей вокала"
            )
        )
    })?;

    let seq = DOWNLOAD_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let final_path = models_dir.join(mdx_vocal_model_filename());
    let part_path = models_dir.join(format!(".{}.part.{pid}.{seq}", mdx_vocal_model_filename()));
    let stderr_path = models_dir.join(format!(".vocal_download.stderr.{pid}.{seq}.tmp"));
    let _ = std::fs::remove_file(&part_path);
    let mut part_guard = PartFileGuard::new(part_path.clone());
    let _stderr_guard = PartFileGuard::new(stderr_path.clone());

    let stderr_file = std::fs::File::create(&stderr_path)
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());
    let mut curl_cmd = ProcessCommand::new("curl");
    curl_cmd
        .arg("-fL")
        .arg("--proto")
        .arg("=https")
        .arg("--tlsv1.2")
        .arg("--proto-redir")
        .arg("=https")
        .arg("--connect-timeout")
        .arg("20")
        .arg("--speed-limit")
        .arg("10240")
        .arg("--speed-time")
        .arg("30")
        .arg("-sS")
        .arg("-o")
        .arg(&part_path)
        .arg(mdx_vocal_model_download_url())
        .stdout(Stdio::null())
        .stderr(stderr_file);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        curl_cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let raw = curl_cmd.spawn().map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            ui_lang
                .t(
                    "System 'curl' not found. Download UVR-MDX-NET-Inst_HQ_3.onnx manually.",
                    "Системный 'curl' не найден. Скачайте UVR-MDX-NET-Inst_HQ_3.onnx вручную.",
                )
                .to_string()
        } else {
            format!(
                "{}: {e}",
                ui_lang.t("Failed to launch curl", "Не удалось запустить curl")
            )
        }
    })?;
    let mut child = ChildGuard::new(raw);

    loop {
        if cancel.load(Ordering::Acquire) {
            child.kill_and_wait();
            return Err(ui_lang
                .t("MDX-Net download cancelled", "Загрузка MDX-Net отменена")
                .to_string());
        }
        if let Ok(meta) = std::fs::metadata(&part_path) {
            progress_bytes.store(meta.len(), Ordering::Relaxed);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    let tail = read_stderr_tail(&stderr_path);
                    let detail = if tail.is_empty() {
                        format!("{status}")
                    } else {
                        format!("{status}: {tail}")
                    };
                    return Err(format!(
                        "{} ({detail})",
                        ui_lang.t(
                            "MDX-Net model download failed",
                            "Ошибка загрузки модели MDX-Net"
                        )
                    ));
                }
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(200)),
            Err(e) => {
                child.kill_and_wait();
                return Err(format!(
                    "{}: {e}",
                    ui_lang.t("Error waiting for curl", "Ошибка ожидания curl")
                ));
            }
        }
    }

    let size = std::fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
    if size == 0 {
        return Err(ui_lang
            .t(
                "Downloaded MDX-Net model file is empty",
                "Скачанный файл модели MDX-Net пуст",
            )
            .to_string());
    }
    progress_bytes.store(size, Ordering::Relaxed);
    replace_file_atomically(&part_path, &final_path).map_err(|e| {
        format!(
            "{}: {e}",
            ui_lang.t(
                "Failed to save downloaded MDX-Net model",
                "Не удалось сохранить скачанную модель MDX-Net"
            )
        )
    })?;
    part_guard.disarm();
    Ok(final_path)
}

fn wait_child_with_cancel(
    child: &mut ChildGuard,
    cancel: &AtomicBool,
    stderr_path: &Path,
    tool_name: &str,
    ui_lang: Language,
) -> Result<(), String> {
    loop {
        if cancel.load(Ordering::Acquire) {
            child.kill_and_wait();
            return Err(ui_lang
                .t("Audio processing cancelled", "Обработка аудио отменена")
                .to_string());
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    let tail = read_stderr_tail(stderr_path);
                    let detail = if tail.is_empty() {
                        format!("{status}")
                    } else {
                        format!("{status}: {tail}")
                    };
                    return Err(format!("{tool_name} ({detail})"));
                }
                return Ok(());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(150)),
            Err(e) => {
                child.kill_and_wait();
                return Err(format!("{tool_name}: {e}"));
            }
        }
    }
}

fn find_stem_wav(dir: &Path, target: VocalStemTarget) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    let needle = match target {
        VocalStemTarget::Instrumental => "instrumental",
        VocalStemTarget::VocalsOnly => "vocal",
    };
    let mut first_wav: Option<PathBuf> = None;
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let is_wav = p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("wav"));
        if !is_wav {
            continue;
        }
        let name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if name.contains(needle) {
            return Some(p);
        }
        first_wav = if first_wav.is_none() {
            Some(p)
        } else {
            // Multiple unmatched WAVs: refuse to guess the wrong stem.
            return None;
        };
    }
    first_wav
}

fn run_ffmpeg_denoise(
    media_path: &Path,
    cancel: &AtomicBool,
    ui_lang: Language,
) -> Result<PathBuf, String> {
    if cancel.load(Ordering::Acquire) {
        return Err(ui_lang
            .t("Noise reduction cancelled", "Шумоподавление отменено")
            .to_string());
    }
    static DENOISE_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = DENOISE_SEQ.fetch_add(1, Ordering::Relaxed);
    let staging_dir =
        std::env::temp_dir().join(format!("kadr_denoise_{}_{seq}", std::process::id()));
    std::fs::create_dir_all(&staging_dir).map_err(|e| {
        format!(
            "{}: {e}",
            ui_lang.t(
                "Failed to create temp directory",
                "Не удалось создать временную папку"
            )
        )
    })?;
    let _staging_guard = TempDirGuard(staging_dir.clone());
    let stderr_path = staging_dir.join("stderr.log");
    let stderr_file = std::fs::File::create(&stderr_path)
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());
    let staged_out = staging_dir.join("denoised.wav");
    let out_path = denoised_output_path_for(media_path);

    let mut cmd = ProcessCommand::new("ffmpeg");
    cmd.arg("-y")
        .arg("-i")
        .arg(media_path)
        .arg("-vn")
        .arg("-af")
        .arg("highpass=f=80,afftdn=nf=-25")
        .arg("-c:a")
        .arg("pcm_s16le")
        .arg(&staged_out)
        .stdout(Stdio::null())
        .stderr(stderr_file);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let raw = cmd.spawn().map_err(|e| {
        format!(
            "{}: {e}",
            ui_lang.t("Failed to launch ffmpeg", "Не удалось запустить ffmpeg")
        )
    })?;
    let mut child = ChildGuard::new(raw);
    wait_child_with_cancel(&mut child, cancel, &stderr_path, "ffmpeg", ui_lang)?;
    if !staged_out.is_file() {
        return Err(ui_lang
            .t(
                "ffmpeg finished without producing denoised WAV",
                "ffmpeg завершился, но очищенный WAV не создан",
            )
            .to_string());
    }
    std::fs::copy(&staged_out, &out_path).map_err(|e| {
        format!(
            "{}: {e}",
            ui_lang.t(
                "Failed to save denoised audio",
                "Не удалось сохранить очищенное аудио"
            )
        )
    })?;
    Ok(out_path)
}

fn run_vocal_removal(
    media_path: &Path,
    mode: VocalRemovalMode,
    target: VocalStemTarget,
    cli_path: &str,
    model_path: &str,
    cancel: &AtomicBool,
    ui_lang: Language,
) -> Result<PathBuf, String> {
    if cancel.load(Ordering::Acquire) {
        return Err(ui_lang
            .t("Vocal removal cancelled", "Удаление голоса отменено")
            .to_string());
    }
    static VOCAL_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = VOCAL_SEQ.fetch_add(1, Ordering::Relaxed);
    let staging_dir = std::env::temp_dir().join(format!("kadr_vocal_{}_{seq}", std::process::id()));
    std::fs::create_dir_all(&staging_dir).map_err(|e| {
        format!(
            "{}: {e}",
            ui_lang.t(
                "Failed to create temp directory",
                "Не удалось создать временную папку"
            )
        )
    })?;
    let _staging_guard = TempDirGuard(staging_dir.clone());
    let stderr_path = staging_dir.join("stderr.log");
    let stderr_file = std::fs::File::create(&stderr_path)
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());

    let out_path = vocal_output_path_for_target(media_path, target);

    match mode {
        VocalRemovalMode::FfmpegCenterCut => {
            let staged_out = staging_dir.join("no_vocals.wav");
            let mut cmd = ProcessCommand::new("ffmpeg");
            cmd.arg("-y")
                .arg("-i")
                .arg(media_path)
                .arg("-vn")
                .arg("-af")
                .arg(match target {
                    VocalStemTarget::Instrumental => "pan=stereo|c0=c0-c1|c1=c1-c0",
                    VocalStemTarget::VocalsOnly => "pan=stereo|c0=0.5*c0+0.5*c1|c1=0.5*c0+0.5*c1",
                })
                .arg("-c:a")
                .arg("pcm_s16le")
                .arg(&staged_out)
                .stdout(Stdio::null())
                .stderr(stderr_file);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
            let raw = cmd.spawn().map_err(|e| {
                format!(
                    "{}: {e}",
                    ui_lang.t("Failed to launch ffmpeg", "Не удалось запустить ffmpeg")
                )
            })?;
            let mut child = ChildGuard::new(raw);
            wait_child_with_cancel(&mut child, cancel, &stderr_path, "ffmpeg", ui_lang)?;
            if !staged_out.is_file() {
                return Err(ui_lang
                    .t(
                        "ffmpeg finished without producing output WAV",
                        "ffmpeg завершился, но выходной WAV не создан",
                    )
                    .to_string());
            }
            std::fs::copy(&staged_out, &out_path).map_err(|e| {
                format!(
                    "{}: {e}",
                    ui_lang.t(
                        "Failed to save vocal-removed audio",
                        "Не удалось сохранить аудио без голоса"
                    )
                )
            })?;
            Ok(out_path)
        }
        VocalRemovalMode::MdxNetOnnx => {
            let model_file = Path::new(model_path);
            if model_path.is_empty() || !model_file.is_file() {
                return Err(ui_lang
                    .t(
                        "Download UVR-MDX-NET-Inst_HQ_3.onnx first or select a valid .onnx model path.",
                        "Сначала скачайте UVR-MDX-NET-Inst_HQ_3.onnx или укажите путь к .onnx модели.",
                    )
                    .to_string());
            }
            let model_dir = model_file
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let model_filename = model_file
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(mdx_vocal_model_filename());
            let bin = if cli_path.is_empty() {
                "audio-separator"
            } else {
                cli_path
            };
            let mut cmd = ProcessCommand::new(bin);
            cmd.arg(media_path)
                .arg("--model_filename")
                .arg(model_filename)
                .arg("--model_file_dir")
                .arg(model_dir)
                .arg("--output_dir")
                .arg(&staging_dir)
                .arg("--output_format")
                .arg("WAV")
                .arg("--output_single_stem")
                .arg(match target {
                    VocalStemTarget::Instrumental => "Instrumental",
                    VocalStemTarget::VocalsOnly => "Vocals",
                })
                .stdout(Stdio::null())
                .stderr(stderr_file);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
            let raw = cmd.spawn().map_err(|e| {
                if e.kind() == io::ErrorKind::NotFound {
                    ui_lang
                        .t(
                            "audio-separator CLI not found. Install it or switch to FFmpeg Center-Cut fallback.",
                            "audio-separator CLI не найден. Установите его или выберите FFmpeg Center-Cut fallback.",
                        )
                        .to_string()
                } else {
                    format!(
                        "{}: {e}",
                        ui_lang.t(
                            "Failed to launch audio-separator",
                            "Не удалось запустить audio-separator"
                        )
                    )
                }
            })?;
            let mut child = ChildGuard::new(raw);
            wait_child_with_cancel(&mut child, cancel, &stderr_path, "audio-separator", ui_lang)?;
            let produced = find_stem_wav(&staging_dir, target).ok_or_else(|| {
                match target {
                    VocalStemTarget::Instrumental => ui_lang.t(
                        "audio-separator finished but Instrumental WAV was not found",
                        "audio-separator завершился, но файл Instrumental WAV не найден",
                    ),
                    VocalStemTarget::VocalsOnly => ui_lang.t(
                        "audio-separator finished but Vocals WAV was not found",
                        "audio-separator завершился, но файл Vocals WAV не найден",
                    ),
                }
                .to_string()
            })?;
            std::fs::copy(&produced, &out_path).map_err(|e| {
                format!(
                    "{}: {e}",
                    ui_lang.t(
                        "Failed to save vocal-removed audio",
                        "Не удалось сохранить аудио без голоса"
                    )
                )
            })?;
            Ok(out_path)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_tinyasr_model_is_en_ru_uk() {
        assert_eq!(TinyAsrModel::default(), TinyAsrModel::EnRuUk);
        assert_eq!(TinyAsrModel::default().filename(), "en-ru-uk.tzf.gz");
    }

    #[test]
    fn default_vocal_models_dir_is_non_empty() {
        let dir = default_vocal_models_dir();
        assert!(!dir.as_os_str().is_empty());
        assert_eq!(
            dir.file_name().and_then(|n| n.to_str()),
            Some("vocal_models")
        );
    }

    #[test]
    fn draft_chapters_from_captions_empty() {
        assert!(draft_chapters_from_captions(&[], 2.0, 10.0).is_empty());
    }

    #[test]
    fn draft_chapters_from_captions_groups_by_gap_and_min_duration() {
        let cues = vec![
            CaptionCue::new(
                Time::from_secs_f64(0.0),
                Time::from_secs_f64(3.0),
                "Welcome to the video!",
            ),
            CaptionCue::new(
                Time::from_secs_f64(3.5),
                Time::from_secs_f64(6.0),
                "Still in the intro.",
            ),
            CaptionCue::new(
                Time::from_secs_f64(9.0),
                Time::from_secs_f64(12.0),
                "Too early for a split.",
            ),
            CaptionCue::new(
                Time::from_secs_f64(16.0),
                Time::from_secs_f64(20.0),
                "Now let us talk about shaders and lighting details.",
            ),
        ];
        let chapters = draft_chapters_from_captions(&cues, 2.5, 10.0);
        assert_eq!(chapters.len(), 2);
        assert!((chapters[0].0 - 0.0).abs() < 1e-6);
        assert_eq!(chapters[0].1, "Welcome to the video");
        assert!((chapters[1].0 - 16.0).abs() < 1e-6);
        assert_eq!(chapters[1].1, "Now let us talk about shaders");
    }

    #[test]
    fn vocal_output_path_appends_suffix_without_overwrite() {
        let p = vocal_output_path_for(Path::new("/media/interview.mp4"));
        assert_eq!(p, Path::new("/media/interview_no_vocals.wav"));
    }

    #[test]
    fn vocal_and_denoise_output_paths_use_expected_suffixes() {
        assert_eq!(
            vocal_output_path_for_target(Path::new("/m/a.mp4"), VocalStemTarget::VocalsOnly),
            Path::new("/m/a_vocals.wav")
        );
        assert_eq!(
            denoised_output_path_for(Path::new("/m/a.mp4")),
            Path::new("/m/a_denoised.wav")
        );
    }

    #[test]
    fn mdx_vocal_model_url_uses_huggingface() {
        let url = mdx_vocal_model_download_url();
        assert!(url.starts_with("https://huggingface.co/"));
        assert!(url.ends_with(mdx_vocal_model_filename()));
    }
}

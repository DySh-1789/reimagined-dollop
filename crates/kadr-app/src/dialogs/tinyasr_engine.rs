use crate::i18n::Language;
use flate2::read::GzDecoder;
use kadr_core::{CaptionCue, CaptionWord, ClipId, Project, Time};
use kadr_media::decode_audio_streaming_cancellable;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

/// Atomic 3-stage progress reporter for in-process TinyASR transcription:
/// `0 = Idle`, `1 = ExtractAudio`, `2 = Vad`, `3 = Transcribe`, `4 = Done`.
#[derive(Debug, Default)]
pub struct TinyAsrProgress {
    stage: AtomicU8,
    percent: AtomicU8,
}

impl TinyAsrProgress {
    pub const STAGE_IDLE: u8 = 0;
    pub const STAGE_EXTRACT: u8 = 1;
    pub const STAGE_VAD: u8 = 2;
    pub const STAGE_TRANSCRIBE: u8 = 3;
    pub const STAGE_DONE: u8 = 4;

    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&self) {
        self.stage.store(Self::STAGE_IDLE, Ordering::Release);
        self.percent.store(0, Ordering::Release);
    }

    pub fn set(&self, stage: u8, percent: u8) {
        self.stage.store(stage, Ordering::Release);
        self.percent.store(percent.min(100), Ordering::Release);
    }

    pub fn snapshot(&self) -> (u8, u8) {
        (
            self.stage.load(Ordering::Acquire),
            self.percent.load(Ordering::Acquire),
        )
    }
}

pub const TINYASR_REPO_URL: &str = "https://github.com/dkaraush/tinyasr";
pub const TINYASR_HF_URL: &str = "https://huggingface.co/TelegramMessenger/TinyASR";
pub const TINYASR_HF_MODELS_BASE: &str =
    "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models";

pub const SILERO_VAD_FILENAME: &str = "silero_vad.onnx.gz";
pub const TINYLID_FILENAME: &str = "tinylid.bin.gz";

/// Supported quantized INT4 Telegram TinyASR language packs (~30–38 MiB each).
/// `EnRuUk` is bundled directly in the release `.zip` archive alongside `silero_vad` and `tinylid`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum TinyAsrModel {
    #[default]
    EnRuUk,
    EnEsItPt,
    FrDe,
    KkKy,
    Uz,
    TrAz,
    PlCsSk,
    BgSrHrBsSlMk,
    NlSvNoDaIsAf,
    Be,
    KaHy,
    Zh,
    Ja,
    Ko,
    Ar,
    HiMrUr,
    Vi,
    IdMs,
}

impl TinyAsrModel {
    pub const ALL: [Self; 18] = [
        Self::EnRuUk,
        Self::EnEsItPt,
        Self::FrDe,
        Self::KkKy,
        Self::Uz,
        Self::TrAz,
        Self::PlCsSk,
        Self::BgSrHrBsSlMk,
        Self::NlSvNoDaIsAf,
        Self::Be,
        Self::KaHy,
        Self::Zh,
        Self::Ja,
        Self::Ko,
        Self::Ar,
        Self::HiMrUr,
        Self::Vi,
        Self::IdMs,
    ];

    pub const fn filename(self) -> &'static str {
        match self {
            Self::EnRuUk => "en-ru-uk.tzf.gz",
            Self::EnEsItPt => "en-es-it-pt.tzf.gz",
            Self::FrDe => "fr-de.tzf.gz",
            Self::KkKy => "kk-ky.tzf.gz",
            Self::Uz => "uz.tzf.gz",
            Self::TrAz => "tr-az.tzf.gz",
            Self::PlCsSk => "pl-cs-sk.tzf.gz",
            Self::BgSrHrBsSlMk => "bg-sr-hr-bs-sl-mk.tzf.gz",
            Self::NlSvNoDaIsAf => "nl-sv-no-da-is-af.tzf.gz",
            Self::Be => "be.tzf.gz",
            Self::KaHy => "ka-hy.tzf.gz",
            Self::Zh => "zh.tzf.gz",
            Self::Ja => "ja.tzf.gz",
            Self::Ko => "ko.tzf.gz",
            Self::Ar => "ar.tzf.gz",
            Self::HiMrUr => "hi-mr-ur.tzf.gz",
            Self::Vi => "vi.tzf.gz",
            Self::IdMs => "id-ms.tzf.gz",
        }
    }

    pub const fn languages(self) -> &'static [&'static str] {
        match self {
            Self::EnRuUk => &["ru", "en", "uk"],
            Self::EnEsItPt => &["en", "es", "it", "pt"],
            Self::FrDe => &["fr", "de"],
            Self::KkKy => &["kk", "ky"],
            Self::Uz => &["uz-Latn", "uz-Cyrl"],
            Self::TrAz => &["tr", "az"],
            Self::PlCsSk => &["pl", "cs", "sk"],
            Self::BgSrHrBsSlMk => &["bg", "sr", "hr", "bs", "sl", "mk"],
            Self::NlSvNoDaIsAf => &["nl", "sv", "no", "da", "is", "af"],
            Self::Be => &["be"],
            Self::KaHy => &["ka", "hy"],
            Self::Zh => &["zh"],
            Self::Ja => &["ja"],
            Self::Ko => &["ko"],
            Self::Ar => &["ar"],
            Self::HiMrUr => &["hi", "mr", "ur"],
            Self::Vi => &["vi"],
            Self::IdMs => &["id", "ms"],
        }
    }

    pub const fn label(self, lang: Language) -> &'static str {
        match self {
            Self::EnRuUk => lang.t(
                "EN / RU / UK (~32 MB, bundled)",
                "EN / RU / UK (~32 МБ, встроен)",
            ),
            Self::EnEsItPt => lang.t("EN / ES / IT / PT (~31 MB)", "EN / ES / IT / PT (~31 МБ)"),
            Self::FrDe => lang.t("FR / DE (~31 MB)", "FR / DE (~31 МБ)"),
            Self::KkKy => lang.t(
                "Kazakh / Kyrgyz — KK / KY (~36 MB)",
                "Казахский / Кыргызский — KK / KY (~36 МБ)",
            ),
            Self::Uz => lang.t("Uzbek — UZ (~33 MB)", "Узбекский — UZ (~33 МБ)"),
            Self::TrAz => lang.t(
                "Turkish / Azerbaijani (~30 MB)",
                "Турецкий / Азерб. (~30 МБ)",
            ),
            Self::PlCsSk => lang.t("PL / CS / SK (~30 MB)", "PL / CS / SK (~30 МБ)"),
            Self::BgSrHrBsSlMk => lang.t(
                "South Slavic — BG/SR/HR/BS/SL/MK (~35 MB)",
                "Южнославянские — BG/SR/HR/BS/SL/MK (~35 МБ)",
            ),
            Self::NlSvNoDaIsAf => lang.t(
                "NL / SV / NO / DA / IS / AF (~37 MB)",
                "NL / SV / NO / DA / IS / AF (~37 МБ)",
            ),
            Self::Be => lang.t("Belarusian — BE (~35 MB)", "Белорусский — BE (~35 МБ)"),
            Self::KaHy => lang.t(
                "Georgian / Armenian — KA / HY (~35 MB)",
                "Грузинский / Армянский — KA / HY (~35 МБ)",
            ),
            Self::Zh => lang.t("Chinese — ZH (~36 MB)", "Китайский — ZH (~36 МБ)"),
            Self::Ja => lang.t("Japanese — JA (~37 MB)", "Японский — JA (~37 МБ)"),
            Self::Ko => lang.t("Korean — KO (~36 MB)", "Корейский — KO (~36 МБ)"),
            Self::Ar => lang.t("Arabic — AR (~30 MB)", "Арабский — AR (~30 МБ)"),
            Self::HiMrUr => lang.t("HI / MR / UR (~30 MB)", "HI / MR / UR (~30 МБ)"),
            Self::Vi => lang.t("Vietnamese — VI (~35 MB)", "Вьетнамский — VI (~35 МБ)"),
            Self::IdMs => lang.t("ID / MS (~30 MB)", "ID / MS (~30 МБ)"),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum TinyAsrLanguage {
    #[default]
    Auto,
    Code(String),
}

impl TinyAsrLanguage {
    pub fn label(&self, lang: Language) -> String {
        match self {
            Self::Auto => lang.t("Auto (TinyLID)", "Авто (TinyLID)").to_string(),
            Self::Code(code) => language_code_label(code, lang),
        }
    }
}

pub fn language_code_label(code: &str, lang: Language) -> String {
    let name = match code {
        "ru" => lang.t("Russian", "Русский"),
        "en" => lang.t("English", "Английский"),
        "uk" => lang.t("Ukrainian", "Украинский"),
        "kk" => lang.t("Kazakh", "Казахский"),
        "ky" => lang.t("Kyrgyz", "Кыргызский"),
        "uz-Latn" => lang.t("Uzbek (Latin)", "Узбекский (лат.)"),
        "uz-Cyrl" => lang.t("Uzbek (Cyrillic)", "Узбекский (кир.)"),
        "es" => lang.t("Spanish", "Испанский"),
        "it" => lang.t("Italian", "Итальянский"),
        "pt" => lang.t("Portuguese", "Португальский"),
        "fr" => lang.t("French", "Французский"),
        "de" => lang.t("German", "Немецкий"),
        "tr" => lang.t("Turkish", "Турецкий"),
        "az" => lang.t("Azerbaijani", "Азербайджанский"),
        "pl" => lang.t("Polish", "Польский"),
        "cs" => lang.t("Czech", "Чешский"),
        "sk" => lang.t("Slovak", "Словацкий"),
        "bg" => lang.t("Bulgarian", "Болгарский"),
        "sr" => lang.t("Serbian", "Сербский"),
        "hr" => lang.t("Croatian", "Хорватский"),
        "bs" => lang.t("Bosnian", "Боснийский"),
        "sl" => lang.t("Slovenian", "Словенский"),
        "mk" => lang.t("Macedonian", "Македонский"),
        "nl" => lang.t("Dutch", "Нидерландский"),
        "sv" => lang.t("Swedish", "Шведский"),
        "no" => lang.t("Norwegian", "Норвежский"),
        "da" => lang.t("Danish", "Датский"),
        "is" => lang.t("Icelandic", "Исландский"),
        "af" => lang.t("Afrikaans", "Африкаанс"),
        "be" => lang.t("Belarusian", "Белорусский"),
        "ka" => lang.t("Georgian", "Грузинский"),
        "hy" => lang.t("Armenian", "Армянский"),
        "zh" => lang.t("Chinese", "Китайский"),
        "ja" => lang.t("Japanese", "Японский"),
        "ko" => lang.t("Korean", "Корейский"),
        "ar" => lang.t("Arabic", "Арабский"),
        "hi" => lang.t("Hindi", "Хинди"),
        "mr" => lang.t("Marathi", "Маратхи"),
        "ur" => lang.t("Urdu", "Урду"),
        "vi" => lang.t("Vietnamese", "Вьетнамский"),
        "id" => lang.t("Indonesian", "Индонезийский"),
        "ms" => lang.t("Malay", "Малайский"),
        other => other,
    };
    format!("{name} ({code})")
}

pub fn tinyasr_asset_download_url(filename: &str) -> String {
    format!("{TINYASR_HF_MODELS_BASE}/{filename}")
}

pub fn tinyasr_model_download_url(model: TinyAsrModel) -> String {
    tinyasr_asset_download_url(model.filename())
}

/// Directory next to `kadr.exe` where release `.zip` bundles TinyASR models.
pub fn bundled_tinyasr_models_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    Some(dir.join("models").join("tinyasr"))
}

/// User-writable cache directory where downloaded TinyASR language packs are stored.
pub fn default_tinyasr_models_dir() -> PathBuf {
    if cfg!(target_os = "windows") {
        if let Some(local) = std::env::var_os("LOCALAPPDATA")
            && !local.is_empty()
        {
            return PathBuf::from(local)
                .join("kadr")
                .join("models")
                .join("tinyasr");
        }
        if let Some(profile) = std::env::var_os("USERPROFILE")
            && !profile.is_empty()
        {
            return PathBuf::from(profile)
                .join("kadr")
                .join("models")
                .join("tinyasr");
        }
        return std::env::temp_dir().join("kadr_tinyasr_models");
    }
    if cfg!(target_os = "macos") {
        if let Some(home) = std::env::var_os("HOME")
            && !home.is_empty()
        {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("kadr")
                .join("models")
                .join("tinyasr");
        }
        return std::env::temp_dir().join("kadr_tinyasr_models");
    }
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg)
            .join("kadr")
            .join("models")
            .join("tinyasr");
    }
    if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("kadr")
            .join("models")
            .join("tinyasr");
    }
    std::env::temp_dir().join("kadr_tinyasr_models")
}

/// Search directories for TinyASR models in priority order:
/// 1. Optional sibling directory of a user-selected model file
/// 2. Bundled directory next to the running `kadr` executable (`<exe_dir>/models/tinyasr`, `<exe_dir>/tinyasr`)
/// 3. User cache directory (`default_tinyasr_models_dir()`)
/// 4. Local `./models/tinyasr` for development runs
pub fn tinyasr_search_dirs(extra_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(extra) = extra_dir
        && !extra.as_os_str().is_empty()
    {
        dirs.push(extra.to_path_buf());
    }
    if let Some(bundled) = bundled_tinyasr_models_dir() {
        dirs.push(bundled);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        dirs.push(exe_dir.join("tinyasr"));
    }
    dirs.push(default_tinyasr_models_dir());
    dirs.push(PathBuf::from("models").join("tinyasr"));
    dirs
}

fn is_non_empty_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0)
}

/// Finds `filename` (e.g. `"en-ru-uk.tzf.gz"`) or its uncompressed sibling (`"en-ru-uk.tzf"`)
/// across TinyASR search directories.
pub fn find_tinyasr_asset(filename: &str, extra_dir: Option<&Path>) -> Option<PathBuf> {
    let uncompressed = filename.strip_suffix(".gz");
    for dir in tinyasr_search_dirs(extra_dir) {
        if let Some(raw_name) = uncompressed {
            let raw_path = dir.join(raw_name);
            if is_non_empty_file(&raw_path) {
                return Some(raw_path);
            }
        }
        let gz_path = dir.join(filename);
        if is_non_empty_file(&gz_path) {
            return Some(gz_path);
        }
    }
    None
}

pub fn find_tinyasr_model(model: TinyAsrModel) -> Option<PathBuf> {
    find_tinyasr_asset(model.filename(), None)
}

pub fn find_silero_vad(extra_dir: Option<&Path>) -> Option<PathBuf> {
    find_tinyasr_asset(SILERO_VAD_FILENAME, extra_dir)
}

pub fn find_tinylid(extra_dir: Option<&Path>) -> Option<PathBuf> {
    find_tinyasr_asset(TINYLID_FILENAME, extra_dir)
}

pub fn is_bundled_path(path: &Path) -> bool {
    if bundled_tinyasr_models_dir().is_some_and(|dir| path.starts_with(dir)) {
        return true;
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        return path.starts_with(exe_dir.join("tinyasr"));
    }
    false
}

pub fn is_managed_tinyasr_path(path: &Path) -> bool {
    is_bundled_path(path)
        || path.starts_with(default_tinyasr_models_dir())
        || path.starts_with(PathBuf::from("models").join("tinyasr"))
}

pub struct TranscriptionTarget {
    pub media_path: PathBuf,
    pub stream_index: Option<usize>,
    pub source_in: Option<Time>,
    pub source_end: Option<Time>,
    pub timeline_offset: Time,
    pub speed: f64,
}

pub struct TinyAsrOutput {
    pub cues: Vec<CaptionCue>,
    pub detected_lang: String,
}

/// Resolves the best audio source for transcription:
/// 1. Primary selected clip (if explicitly selected: respects track/clip mute, checks linked audio clip if video has none, and errors clearly instead of transcribing an unrelated clip).
/// 2. Earliest non-muted clip on eligible audio tracks (respecting track `solo` and `muted`).
/// 3. Earliest clip with audio on non-muted video tracks.
/// 4. Media pool asset with audio.
pub fn resolve_transcription_target(
    project: &Project,
    primary_selected: Option<ClipId>,
    ui_lang: Language,
) -> Result<TranscriptionTarget, String> {
    if let Some(cid) = primary_selected
        && let Some((trk, clip)) = project.timeline.find_clip(cid)
    {
        if trk.muted {
            return Err(ui_lang
                .t(
                    "Selected clip's track is muted. Unmute it or clear selection before transcribing.",
                    "Дорожка выбранного клипа заглушена. Включите звук или снимите выделение перед распознаванием.",
                )
                .to_string());
        }
        if let Some(asset) = project.media.get(clip.source)
            && let Some(audio) = &asset.audio
        {
            return Ok(TranscriptionTarget {
                media_path: asset.path.clone(),
                stream_index: Some(audio.stream_index.0),
                source_in: Some(clip.source_in),
                source_end: Some(clip.source_end()),
                timeline_offset: clip.timeline_start,
                speed: clip.speed.as_f64().max(0.01),
            });
        }
        // If a video clip has a linked audio clip on an audio track (e.g. after ReplaceClipAudio), use it.
        if let Some(link) = clip.link {
            for (linked_tid, linked_cid) in project.timeline.linked_clip_ids(link) {
                if let Some((ltrk, lclip)) = project.timeline.find_clip(linked_cid)
                    && ltrk.id == linked_tid
                    && ltrk.kind == kadr_core::TrackKind::Audio
                {
                    if ltrk.muted {
                        return Err(ui_lang
                            .t(
                                "Linked audio track is muted. Unmute it before transcribing.",
                                "Связанная аудиодорожка заглушена. Включите звук перед распознаванием.",
                            )
                            .to_string());
                    }
                    if let Some(asset) = project.media.get(lclip.source)
                        && let Some(audio) = &asset.audio
                    {
                        return Ok(TranscriptionTarget {
                            media_path: asset.path.clone(),
                            stream_index: Some(audio.stream_index.0),
                            source_in: Some(lclip.source_in),
                            source_end: Some(lclip.source_end()),
                            timeline_offset: lclip.timeline_start,
                            speed: lclip.speed.as_f64().max(0.01),
                        });
                    }
                }
            }
        }
        return Err(ui_lang
            .t(
                "Selected clip has no audio stream. Select an audio/video clip with sound or clear selection.",
                "Выбранный клип не содержит аудиодорожку. Выберите клип со звуком или снимите выделение.",
            )
            .to_string());
    }

    let any_audio_solo = project.timeline.audio_tracks.iter().any(|t| t.solo);
    let mut best_audio: Option<(Time, TranscriptionTarget)> = None;
    for trk in &project.timeline.audio_tracks {
        if trk.muted || (any_audio_solo && !trk.solo) {
            continue;
        }
        for clip in &trk.clips {
            if let Some(asset) = project.media.get(clip.source)
                && let Some(audio) = &asset.audio
            {
                let replace = best_audio
                    .as_ref()
                    .is_none_or(|(t, _)| clip.timeline_start < *t);
                if replace {
                    best_audio = Some((
                        clip.timeline_start,
                        TranscriptionTarget {
                            media_path: asset.path.clone(),
                            stream_index: Some(audio.stream_index.0),
                            source_in: Some(clip.source_in),
                            source_end: Some(clip.source_end()),
                            timeline_offset: clip.timeline_start,
                            speed: clip.speed.as_f64().max(0.01),
                        },
                    ));
                }
            }
        }
    }
    if let Some((_, target)) = best_audio {
        return Ok(target);
    }

    let mut best_video: Option<(Time, TranscriptionTarget)> = None;
    if !any_audio_solo {
        for trk in &project.timeline.video_tracks {
            if trk.muted {
                continue;
            }
            for clip in &trk.clips {
                if let Some(asset) = project.media.get(clip.source)
                    && let Some(audio) = &asset.audio
                {
                    let replace = best_video
                        .as_ref()
                        .is_none_or(|(t, _)| clip.timeline_start < *t);
                    if replace {
                        best_video = Some((
                            clip.timeline_start,
                            TranscriptionTarget {
                                media_path: asset.path.clone(),
                                stream_index: Some(audio.stream_index.0),
                                source_in: Some(clip.source_in),
                                source_end: Some(clip.source_end()),
                                timeline_offset: clip.timeline_start,
                                speed: clip.speed.as_f64().max(0.01),
                            },
                        ));
                    }
                }
            }
        }
    }
    if let Some((_, target)) = best_video {
        return Ok(target);
    }

    if any_audio_solo {
        return Err(ui_lang
            .t(
                "No audio clip found on soloed audio tracks.",
                "На солированных аудиодорожках нет аудиоклипов.",
            )
            .to_string());
    }

    if let Some(asset) = project.media.assets.values().find(|a| a.audio.is_some()) {
        return Ok(TranscriptionTarget {
            media_path: asset.path.clone(),
            stream_index: asset.audio.as_ref().map(|a| a.stream_index.0),
            source_in: None,
            source_end: None,
            timeline_offset: Time::ZERO,
            speed: 1.0,
        });
    }

    Err(ui_lang
        .t(
            "No audio clips or media with sound found in the project.",
            "В проекте нет аудиоклипов или медиафайлов со звуком.",
        )
        .to_string())
}

fn is_gzip_file(path: &Path) -> io::Result<bool> {
    let mut f = std::fs::File::open(path)?;
    let mut magic = [0u8; 2];
    let n = f.read(&mut magic)?;
    Ok(n == 2 && magic == [0x1f, 0x8b])
}

/// Reads a model file into memory, transparently gunzipping if it begins with the gzip magic header.
fn read_maybe_gzip(path: &Path) -> io::Result<Vec<u8>> {
    if is_gzip_file(path)? {
        let f = std::fs::File::open(path)?;
        let mut decoder = GzDecoder::new(io::BufReader::new(f));
        let mut out = Vec::new();
        decoder.read_to_end(&mut out)?;
        Ok(out)
    } else {
        std::fs::read(path)
    }
}

/// Streams a gzip-compressed file into a destination path without holding the full decompressed file in RAM.
fn gunzip_to_file(src: &Path, dst: &Path) -> io::Result<()> {
    let in_file = std::fs::File::open(src)?;
    let mut decoder = GzDecoder::new(io::BufReader::new(in_file));
    let mut out_file = io::BufWriter::new(std::fs::File::create(dst)?);
    io::copy(&mut decoder, &mut out_file)?;
    Ok(())
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn load_tinyasr_models(
    asr_path: &Path,
    vad_path: &Path,
    threads: usize,
    ui_lang: Language,
) -> Result<(tinyasr::Models, Vec<u8>), String> {
    let vad_bytes = read_maybe_gzip(vad_path).map_err(|e| {
        format!(
            "{} ({}): {e}",
            ui_lang.t(
                "Failed to read Silero VAD model",
                "Не удалось прочитать модель Silero VAD"
            ),
            vad_path.display()
        )
    })?;

    static LOAD_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = LOAD_SEQ.fetch_add(1, Ordering::Relaxed);
    let staging_dir =
        std::env::temp_dir().join(format!("kadr_tinyasr_load_{}_{seq}", std::process::id()));
    std::fs::create_dir_all(&staging_dir).map_err(|e| {
        format!(
            "{}: {e}",
            ui_lang.t(
                "Failed to create temp directory for TinyASR",
                "Не удалось создать временную папку для TinyASR"
            )
        )
    })?;
    let _guard = TempDirGuard(staging_dir.clone());

    let vad_raw_path = staging_dir.join("silero_vad.onnx");
    std::fs::write(&vad_raw_path, &vad_bytes).map_err(|e| {
        format!(
            "{}: {e}",
            ui_lang.t(
                "Failed to stage Silero VAD model",
                "Не удалось подготовить модель Silero VAD"
            )
        )
    })?;

    let asr_is_gz = is_gzip_file(asr_path).map_err(|e| {
        format!(
            "{} ({}): {e}",
            ui_lang.t(
                "Failed to open TinyASR model",
                "Не удалось открыть модель TinyASR"
            ),
            asr_path.display()
        )
    })?;

    let asr_load_path = if asr_is_gz {
        let unpacked = staging_dir.join("model.tzf");
        gunzip_to_file(asr_path, &unpacked).map_err(|e| {
            format!(
                "{} ({}): {e}",
                ui_lang.t(
                    "Failed to decompress TinyASR model (.tzf.gz)",
                    "Не удалось распаковать модель TinyASR (.tzf.gz)"
                ),
                asr_path.display()
            )
        })?;
        unpacked
    } else {
        asr_path.to_path_buf()
    };

    // `Models::load_file` streams `.tzf` tensors one by one without holding the raw file in RAM.
    let mut models = tinyasr::Models::load_file(&asr_load_path, &vad_raw_path).map_err(|e| {
        format!(
            "{}: {e}",
            ui_lang.t(
                "Failed to load TinyASR model",
                "Не удалось загрузить модель TinyASR"
            )
        )
    })?;
    models.set_threads(threads);
    Ok((models, vad_bytes))
}

fn detect_language_with_tinylid(
    audio_16k: &[f32],
    candidate_langs: &[&str],
    tinylid_path: Option<&Path>,
    vad_bytes: &[u8],
    threads: usize,
) -> String {
    let fallback = candidate_langs.first().copied().unwrap_or("en").to_string();
    if candidate_langs.len() <= 1 || audio_16k.is_empty() {
        return fallback;
    }
    let Some(lid_path) = tinylid_path else {
        tracing::warn!(
            fallback = %fallback,
            "TinyLID model not found; falling back to first model language"
        );
        return fallback;
    };
    let lid_bytes = match read_maybe_gzip(lid_path) {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!(path = %lid_path.display(), error = %e, fallback = %fallback, "Failed to read TinyLID model");
            return fallback;
        }
    };
    let mut lid = match tinyasr::lid::Model::from_bytes(&lid_bytes) {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!(path = %lid_path.display(), error = %e, fallback = %fallback, "Failed to initialize TinyLID model");
            return fallback;
        }
    };
    if let Err(e) = lid.set_vad(vad_bytes) {
        tracing::warn!(error = %e, "Failed to attach Silero VAD to TinyLID");
    }
    lid.set_threads(threads);
    match lid.detect(audio_16k, candidate_langs) {
        Some((code, _prob)) => code,
        None => {
            tracing::warn!(fallback = %fallback, "TinyLID returned no confident language prediction");
            fallback
        }
    }
}

/// Runs in-process Telegram TinyASR transcription on the resolved audio target.
#[cfg_attr(not(test), allow(dead_code))]
pub fn run_tinyasr_transcription(
    model_path: &Path,
    target: &TranscriptionTarget,
    requested_lang: &TinyAsrLanguage,
    cancel: &AtomicBool,
    ui_lang: Language,
) -> Result<TinyAsrOutput, String> {
    run_tinyasr_transcription_with_progress(
        model_path,
        target,
        requested_lang,
        cancel,
        ui_lang,
        None,
        || {},
    )
}

/// Runs in-process Telegram TinyASR transcription while updating a 3-stage atomic progress indicator
/// (`ExtractAudio` -> `Vad` -> `Transcribe %`) and invoking `on_progress` on updates.
pub fn run_tinyasr_transcription_with_progress<F>(
    model_path: &Path,
    target: &TranscriptionTarget,
    requested_lang: &TinyAsrLanguage,
    cancel: &AtomicBool,
    ui_lang: Language,
    progress: Option<&TinyAsrProgress>,
    on_progress: F,
) -> Result<TinyAsrOutput, String>
where
    F: Fn(),
{
    let report = |stage: u8, pct: u8| {
        if let Some(p) = progress {
            p.set(stage, pct);
            on_progress();
        }
    };

    if cancel.load(Ordering::Acquire) {
        return Err(ui_lang
            .t("Transcription cancelled", "Распознавание отменено")
            .to_string());
    }

    report(TinyAsrProgress::STAGE_EXTRACT, 5);

    if !model_path.is_file() {
        return Err(format!(
            "{}: {}",
            ui_lang.t(
                "TinyASR model file not found",
                "Файл модели TinyASR не найден"
            ),
            model_path.display()
        ));
    }

    let sample_rate = tinyasr::SAMPLE_RATE;
    let start_frame: u64 = target
        .source_in
        .map(|t| ((t.as_secs_f64() * sample_rate as f64).round() as i64).max(0) as u64)
        .unwrap_or(0);
    let end_frame: Option<u64> = target
        .source_end
        .map(|t| ((t.as_secs_f64() * sample_rate as f64).round() as i64).max(0) as u64);
    if let Some(end_f) = end_frame
        && end_f <= start_frame
    {
        return Err(ui_lang
            .t(
                "Selected clip has empty audio range.",
                "Выбранный клип имеет пустой аудиодиапазон.",
            )
            .to_string());
    }

    let model_dir = model_path.parent();
    let vad_path = find_silero_vad(model_dir).ok_or_else(|| {
        ui_lang
            .t(
                "Silero VAD model (silero_vad.onnx.gz) not found. Click 'Download Model' to fetch TinyASR files.",
                "Модель Silero VAD (silero_vad.onnx.gz) не найдена. Нажмите «Скачать модель» для загрузки файлов TinyASR.",
            )
            .to_string()
    })?;
    let tinylid_path = find_tinylid(model_dir);

    let mut estimated_total_frames: Option<u64> =
        end_frame.map(|end_f| end_f.saturating_sub(start_frame).max(1));

    let stream_index = match target.stream_index {
        Some(idx) => {
            if estimated_total_frames.is_none()
                && let Ok(asset) = kadr_media::probe(&target.media_path)
                && asset.duration.as_secs_f64() > 0.0
            {
                let total = (asset.duration.as_secs_f64() * sample_rate as f64).round() as u64;
                estimated_total_frames = Some(total.saturating_sub(start_frame).max(1));
            }
            idx
        }
        None => {
            let asset = kadr_media::probe(&target.media_path).map_err(|e| {
                format!(
                    "{}: {e}",
                    ui_lang.t(
                        "Failed to inspect media file",
                        "Не удалось открыть медиафайл"
                    )
                )
            })?;
            if estimated_total_frames.is_none() && asset.duration.as_secs_f64() > 0.0 {
                let total = (asset.duration.as_secs_f64() * sample_rate as f64).round() as u64;
                estimated_total_frames = Some(total.saturating_sub(start_frame).max(1));
            }
            asset.audio.map(|a| a.stream_index.0).ok_or_else(|| {
                ui_lang
                    .t(
                        "Selected media file has no audio stream.",
                        "Выбранный медиафайл не содержит аудиодорожку.",
                    )
                    .to_string()
            })?
        }
    };

    report(TinyAsrProgress::STAGE_EXTRACT, 60);

    let threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(1, 4))
        .unwrap_or(2);

    report(TinyAsrProgress::STAGE_VAD, 15);
    let (models, mut vad_bytes) = load_tinyasr_models(model_path, &vad_path, threads, ui_lang)?;
    report(TinyAsrProgress::STAGE_VAD, 85);

    if cancel.load(Ordering::Acquire) {
        return Err(ui_lang
            .t("Transcription cancelled", "Распознавание отменено")
            .to_string());
    }

    // When auto-detecting language, buffer up to the first 60s of speech (~3.8 MB at 16 kHz mono)
    // for TinyLID, then drop the LID model before streaming the rest of the recording.
    const LID_MAX_SAMPLES: usize = 60 * tinyasr::SAMPLE_RATE as usize;
    const PUSH_CHUNK_SAMPLES: usize = 4 * tinyasr::SAMPLE_RATE as usize;

    let mut resolved_lang: Option<String> = match requested_lang {
        TinyAsrLanguage::Auto => None,
        TinyAsrLanguage::Code(code) => {
            let supported = models.langs();
            let matched = supported.iter().find(|l| {
                l.eq_ignore_ascii_case(code)
                    || l.split(['-', '_'])
                        .next()
                        .is_some_and(|base| base.eq_ignore_ascii_case(code))
            });
            if let Some(exact) = matched {
                Some((*exact).to_string())
            } else {
                let list = supported.join(", ");
                return Err(format!(
                    "{} '{code}'. {}: {list}",
                    ui_lang.t(
                        "Selected TinyASR model does not support language",
                        "Выбранная модель TinyASR не поддерживает язык"
                    ),
                    ui_lang.t("Supported languages", "Поддерживаемые языки")
                ));
            }
        }
    };

    if resolved_lang.is_some() || tinylid_path.is_none() {
        vad_bytes.clear();
        vad_bytes.shrink_to_fit();
    }
    let mut transcription: Option<tinyasr::Transcription<'_>> = None;
    if let Some(ref lang_code) = resolved_lang {
        // Explicit language does not need TinyLID, release raw VAD bytes immediately.
        vad_bytes.clear();
        vad_bytes.shrink_to_fit();
        transcription = Some(
            tinyasr::Transcription::new(&models, lang_code, tinyasr::DEFAULT_BEAM).map_err(
                |e| {
                    format!(
                        "{}: {e}",
                        ui_lang.t(
                            "Failed to initialize TinyASR session",
                            "Не удалось инициализировать сессию TinyASR"
                        )
                    )
                },
            )?,
        );
        report(TinyAsrProgress::STAGE_TRANSCRIBE, 2);
    }

    let mut lid_probe_buf: Vec<f32> = Vec::new();
    let mut pending_mono: Vec<f32> = Vec::with_capacity(PUSH_CHUNK_SAMPLES);
    let mut all_words: Vec<tinyasr::Word> = Vec::new();
    let mut cur_frame: u64 = 0;
    let mut last_reported_pct: u8 = 0;
    let mut init_error: Option<String> = None;

    decode_audio_streaming_cancellable(&target.media_path, stream_index, sample_rate, |stereo| {
        if cancel.load(Ordering::Acquire) || init_error.is_some() {
            return false;
        }
        let chunk_frames = (stereo.len() / 2) as u64;
        if chunk_frames == 0 {
            return true;
        }
        let chunk_end = cur_frame.saturating_add(chunk_frames);
        let limit_end = end_frame.unwrap_or(u64::MAX);
        if cur_frame >= limit_end {
            return false;
        }

        if chunk_end > start_frame {
            let copy_start = start_frame.saturating_sub(cur_frame) as usize;
            let copy_end = limit_end.min(chunk_end).saturating_sub(cur_frame) as usize;
            if copy_start < copy_end {
                let s0 = copy_start * 2;
                let s1 = (copy_end * 2).min(stereo.len());
                if s0 < s1 {
                    let mono_dest = if transcription.is_none() {
                        &mut lid_probe_buf
                    } else {
                        &mut pending_mono
                    };
                    for pair in stereo[s0..s1].as_chunks::<2>().0 {
                        let mono = 0.5 * (pair[0] + pair[1]);
                        mono_dest.push(if mono.is_finite() {
                            mono.clamp(-1.0, 1.0)
                        } else {
                            0.0
                        });
                    }
                }
            }
        }
        cur_frame = chunk_end;

        // If waiting for Auto language detection and we have 60s of audio, run TinyLID now.
        if transcription.is_none() && lid_probe_buf.len() >= LID_MAX_SAMPLES {
            report(TinyAsrProgress::STAGE_VAD, 92);
            let langs = models.langs();
            let picked = detect_language_with_tinylid(
                &lid_probe_buf,
                &langs,
                tinylid_path.as_deref(),
                &vad_bytes,
                threads,
            );
            vad_bytes.clear();
            vad_bytes.shrink_to_fit();
            match tinyasr::Transcription::new(&models, &picked, tinyasr::DEFAULT_BEAM) {
                Ok(mut tr) => {
                    report(TinyAsrProgress::STAGE_TRANSCRIBE, 5);
                    let total_chunks = lid_probe_buf.len().div_ceil(PUSH_CHUNK_SAMPLES).max(1);
                    for (idx, chunk) in lid_probe_buf.chunks(PUSH_CHUNK_SAMPLES).enumerate() {
                        if cancel.load(Ordering::Acquire) {
                            return false;
                        }
                        tr.push(chunk);
                        for words in tr.by_ref() {
                            all_words.extend(words);
                            if cancel.load(Ordering::Acquire) {
                                return false;
                            }
                        }
                        let pct = estimated_total_frames.map_or_else(
                            || (5 + (idx + 1) * 35 / total_chunks).min(95) as u8,
                            |tot| {
                                let done = ((idx + 1) * PUSH_CHUNK_SAMPLES) as u64;
                                ((done.saturating_mul(95)) / tot).clamp(5, 95) as u8
                            },
                        );
                        if pct > last_reported_pct {
                            last_reported_pct = pct;
                            report(TinyAsrProgress::STAGE_TRANSCRIBE, pct);
                        }
                    }
                    lid_probe_buf.clear();
                    lid_probe_buf.shrink_to_fit();
                    resolved_lang = Some(picked);
                    transcription = Some(tr);
                }
                Err(e) => {
                    init_error = Some(format!(
                        "{}: {e}",
                        ui_lang.t(
                            "Failed to initialize TinyASR session",
                            "Не удалось инициализировать сессию TinyASR"
                        )
                    ));
                    return false;
                }
            }
        } else if let Some(tr) = transcription.as_mut()
            && pending_mono.len() >= PUSH_CHUNK_SAMPLES
        {
            tr.push(&pending_mono);
            pending_mono.clear();
            for words in tr.by_ref() {
                all_words.extend(words);
                if cancel.load(Ordering::Acquire) {
                    return false;
                }
            }
            let processed = cur_frame.saturating_sub(start_frame);
            let pct = estimated_total_frames.map_or_else(
                || (last_reported_pct.saturating_add(2)).min(95),
                |tot| ((processed.saturating_mul(95)) / tot).clamp(2, 95) as u8,
            );
            if pct > last_reported_pct {
                last_reported_pct = pct;
                report(TinyAsrProgress::STAGE_TRANSCRIBE, pct);
            }
        }

        cur_frame < limit_end && !cancel.load(Ordering::Acquire)
    })
    .map_err(|e| {
        format!(
            "{}: {e}",
            ui_lang.t("Audio decode failed", "Ошибка декодирования аудио")
        )
    })?;

    if let Some(err) = init_error {
        return Err(err);
    }

    if cancel.load(Ordering::Acquire) {
        return Err(ui_lang
            .t("Transcription cancelled", "Распознавание отменено")
            .to_string());
    }

    // Audio shorter than 60s in Auto mode: run TinyLID on what we buffered and transcribe it now.
    if transcription.is_none() {
        report(TinyAsrProgress::STAGE_VAD, 95);
        let langs = models.langs();
        let picked = detect_language_with_tinylid(
            &lid_probe_buf,
            &langs,
            tinylid_path.as_deref(),
            &vad_bytes,
            threads,
        );
        vad_bytes.clear();
        vad_bytes.shrink_to_fit();
        let mut tr =
            tinyasr::Transcription::new(&models, &picked, tinyasr::DEFAULT_BEAM).map_err(|e| {
                format!(
                    "{}: {e}",
                    ui_lang.t(
                        "Failed to initialize TinyASR session",
                        "Не удалось инициализировать сессию TinyASR"
                    )
                )
            })?;
        report(TinyAsrProgress::STAGE_TRANSCRIBE, 5);
        let total_chunks = lid_probe_buf.len().div_ceil(PUSH_CHUNK_SAMPLES).max(1);
        for (idx, chunk) in lid_probe_buf.chunks(PUSH_CHUNK_SAMPLES).enumerate() {
            if cancel.load(Ordering::Acquire) {
                return Err(ui_lang
                    .t("Transcription cancelled", "Распознавание отменено")
                    .to_string());
            }
            tr.push(chunk);
            for words in tr.by_ref() {
                all_words.extend(words);
                if cancel.load(Ordering::Acquire) {
                    return Err(ui_lang
                        .t("Transcription cancelled", "Распознавание отменено")
                        .to_string());
                }
            }
            let pct = (5 + ((idx + 1) * 90) / total_chunks).min(95) as u8;
            report(TinyAsrProgress::STAGE_TRANSCRIBE, pct);
        }
        lid_probe_buf.clear();
        resolved_lang = Some(picked);
        transcription = Some(tr);
    }

    if let Some(mut tr) = transcription {
        report(TinyAsrProgress::STAGE_TRANSCRIBE, 97);
        if !pending_mono.is_empty() {
            tr.push(&pending_mono);
            pending_mono.clear();
        }
        tr.finish();
        for words in tr {
            if cancel.load(Ordering::Acquire) {
                return Err(ui_lang
                    .t("Transcription cancelled", "Распознавание отменено")
                    .to_string());
            }
            all_words.extend(words);
        }
    }

    let offset_secs = target.timeline_offset.as_secs_f64().max(0.0);
    let speed = if target.speed.is_finite() && target.speed > 0.01 {
        target.speed
    } else {
        1.0
    };
    let cues = words_to_caption_cues(&all_words, offset_secs, speed);
    let detected_lang = resolved_lang.unwrap_or_else(|| "auto".to_string());
    report(TinyAsrProgress::STAGE_DONE, 100);
    Ok(TinyAsrOutput {
        cues,
        detected_lang,
    })
}

fn ends_with_sentence_punct(word: &str) -> bool {
    let trimmed = word.trim_end_matches(['"', '\'', '»', '”', '’', ')', ']', '}']);
    matches!(
        trimmed.chars().next_back(),
        Some('.' | '!' | '?' | '…' | '。' | '！' | '？')
    )
}

fn ends_with_clause_punct(word: &str) -> bool {
    let trimmed = word.trim_end_matches(['"', '\'', '»', '”', '’', ')', ']', '}']);
    matches!(
        trimmed.chars().next_back(),
        Some(',' | ';' | ':' | '—' | '–' | '、' | '，')
    )
}

/// Converts TinyASR word-level timestamps into readable subtitle `CaptionCue` blocks,
/// scaling timestamps by `clip_speed`, preserving exact per-word `CaptionWord` spans,
/// and ensuring cues never overlap.
pub fn words_to_caption_cues(
    words: &[tinyasr::Word],
    timeline_offset_secs: f64,
    clip_speed: f64,
) -> Vec<CaptionCue> {
    const MAX_CUE_CHARS: usize = 64;
    const MAX_CUE_WORDS: usize = 12;
    const MAX_CUE_SECS: f64 = 5.5;
    const PAUSE_SPLIT_SECS: f64 = 0.85;
    const CLAUSE_MIN_CHARS: usize = 34;
    const MIN_CUE_DURATION_SECS: f64 = 0.15;

    let offset = if timeline_offset_secs.is_finite() {
        timeline_offset_secs.max(0.0)
    } else {
        0.0
    };
    let speed = if clip_speed.is_finite() && clip_speed > 0.01 {
        clip_speed
    } else {
        1.0
    };

    let mut cues: Vec<CaptionCue> = Vec::new();
    let mut cur_text = String::new();
    let mut cur_chars: usize = 0;
    let mut cur_words_count: usize = 0;
    let mut cur_word_spans: Vec<CaptionWord> = Vec::new();
    let mut cur_start: f64 = 0.0;
    let mut cur_end: f64 = 0.0;

    let flush = |cues: &mut Vec<CaptionCue>,
                 cur_text: &mut String,
                 cur_chars: &mut usize,
                 cur_words_count: &mut usize,
                 cur_word_spans: &mut Vec<CaptionWord>,
                 cur_start: f64,
                 cur_end: f64| {
        let trimmed = cur_text.trim();
        if !trimmed.is_empty() {
            let start_s = (cur_start + offset).max(0.0);
            let end_s = (cur_end + offset).max(start_s + MIN_CUE_DURATION_SECS);
            let mut cue = CaptionCue::with_words(
                Time::from_secs_f64(start_s),
                Time::from_secs_f64(end_s),
                trimmed.to_string(),
                std::mem::take(cur_word_spans),
            );
            cue.clamp_words_to_bounds();
            cues.push(cue);
        } else {
            cur_word_spans.clear();
        }
        cur_text.clear();
        *cur_chars = 0;
        *cur_words_count = 0;
    };

    for w in words {
        let token = w.text.trim();
        if token.is_empty() {
            continue;
        }
        let w_start = if w.start.is_finite() {
            (f64::from(w.start).max(0.0)) / speed
        } else {
            cur_end
        };
        let w_end = if w.end.is_finite() {
            (f64::from(w.end).max(0.0) / speed).max(w_start)
        } else {
            w_start + MIN_CUE_DURATION_SECS
        };

        let token_chars = token.chars().count();
        let needs_space = cur_words_count > 0 && !w.join;
        let projected_chars = cur_chars + usize::from(needs_space) + token_chars;
        let projected_dur = w_end - cur_start;

        if cur_words_count > 0 {
            let pause = w_start - cur_end;
            let split_for_limit = !w.join
                && (pause >= PAUSE_SPLIT_SECS
                    || projected_chars > MAX_CUE_CHARS
                    || cur_words_count >= MAX_CUE_WORDS
                    || projected_dur > MAX_CUE_SECS);
            if split_for_limit || (w.join && pause >= PAUSE_SPLIT_SECS) {
                flush(
                    &mut cues,
                    &mut cur_text,
                    &mut cur_chars,
                    &mut cur_words_count,
                    &mut cur_word_spans,
                    cur_start,
                    cur_end,
                );
            }
        }

        let abs_w_start = Time::from_secs_f64((w_start + offset).max(0.0));
        let abs_w_end = Time::from_secs_f64((w_end + offset).max(w_start + offset));

        if cur_words_count == 0 {
            cur_start = w_start;
            cur_end = w_end;
            cur_word_spans.push(CaptionWord {
                text: token.to_string(),
                start: abs_w_start,
                end: abs_w_end,
            });
            cur_words_count = 1;
        } else {
            if !w.join {
                cur_text.push(' ');
                cur_chars += 1;
                cur_word_spans.push(CaptionWord {
                    text: token.to_string(),
                    start: abs_w_start,
                    end: abs_w_end,
                });
                cur_words_count += 1;
            } else if let Some(last_w) = cur_word_spans.last_mut() {
                last_w.text.push_str(token);
                last_w.end = last_w.end.max(abs_w_end);
            }
            cur_end = cur_end.max(w_end);
        }
        cur_text.push_str(token);
        cur_chars += token_chars;

        if ends_with_sentence_punct(token)
            || (cur_chars >= CLAUSE_MIN_CHARS && ends_with_clause_punct(token))
        {
            flush(
                &mut cues,
                &mut cur_text,
                &mut cur_chars,
                &mut cur_words_count,
                &mut cur_word_spans,
                cur_start,
                cur_end,
            );
        }
    }

    flush(
        &mut cues,
        &mut cur_text,
        &mut cur_chars,
        &mut cur_words_count,
        &mut cur_word_spans,
        cur_start,
        cur_end,
    );

    // Clamp consecutive cues so MIN_CUE_DURATION_SECS never causes cue[i].end > cue[i + 1].start.
    for i in 0..cues.len().saturating_sub(1) {
        let next_start = cues[i + 1].start;
        if cues[i].end > next_start {
            if next_start > cues[i].start {
                cues[i].end = next_start;
            } else {
                cues[i].end = cues[i].start + Time::from_millis(1);
                if cues[i + 1].start < cues[i].end {
                    cues[i + 1].start = cues[i].end;
                    if cues[i + 1].end <= cues[i + 1].start {
                        cues[i + 1].end = cues[i + 1].start + Time::from_millis(1);
                    }
                    cues[i + 1].clamp_words_to_bounds();
                }
            }
            cues[i].clamp_words_to_bounds();
        }
    }

    cues
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, start: f32, end: f32) -> tinyasr::Word {
        tinyasr::Word {
            text: text.to_string(),
            start,
            end,
            join: false,
        }
    }

    #[test]
    fn tinyasr_model_download_urls_match_huggingface() {
        for model in TinyAsrModel::ALL {
            let url = tinyasr_model_download_url(model);
            assert!(url.starts_with(
                "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/"
            ));
            assert!(url.ends_with(".tzf.gz"));
            assert!(!model.languages().is_empty());
        }
        assert_eq!(
            tinyasr_model_download_url(TinyAsrModel::EnRuUk),
            "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/en-ru-uk.tzf.gz"
        );
    }

    #[test]
    fn default_tinyasr_models_dir_is_non_empty() {
        let dir = default_tinyasr_models_dir();
        assert!(!dir.as_os_str().is_empty());
        assert!(dir.components().next().is_some());
    }

    #[test]
    fn words_to_caption_cues_splits_sentences_and_pauses_and_stores_words() {
        let words = vec![
            word("Привет,", 0.0, 0.4),
            word("мир!", 0.45, 0.9),
            word("Это", 1.0, 1.3),
            word("тест", 1.35, 1.8),
            word("после", 3.2, 3.6),
            word("паузы.", 3.65, 4.1),
        ];
        let cues = words_to_caption_cues(&words, 10.0, 1.0);
        assert_eq!(cues.len(), 3);
        assert_eq!(cues[0].text, "Привет, мир!");
        assert_eq!(cues[0].words.len(), 2);
        assert!((cues[0].words[0].start.as_secs_f64() - 10.0).abs() < 1e-3);
        assert!((cues[0].words[1].start.as_secs_f64() - 10.45).abs() < 1e-3);
        assert!((cues[0].start.as_secs_f64() - 10.0).abs() < 1e-3);
        assert!((cues[0].end.as_secs_f64() - 10.9).abs() < 1e-3);
        assert_eq!(cues[1].text, "Это тест");
        assert_eq!(cues[2].text, "после паузы.");
        assert!((cues[2].start.as_secs_f64() - 13.2).abs() < 1e-3);
    }

    #[test]
    fn words_to_caption_cues_scales_by_clip_speed_and_prevents_overlap() {
        let words = vec![
            word("Раз.", 0.0, 0.05),
            word("Два.", 0.08, 0.12),
            word("Три.", 4.0, 6.0),
        ];
        let cues = words_to_caption_cues(&words, 5.0, 2.0);
        assert_eq!(cues.len(), 3);
        // 4.0s / 2.0 + 5.0 = 7.0s, 6.0s / 2.0 + 5.0 = 8.0s
        assert!((cues[2].start.as_secs_f64() - 7.0).abs() < 1e-3);
        assert!((cues[2].end.as_secs_f64() - 8.0).abs() < 1e-3);
        // No overlap between cue 0 and cue 1 despite MIN_CUE_DURATION_SECS
        assert!(cues[0].end <= cues[1].start);
    }

    #[test]
    fn words_to_caption_cues_respects_join_flag() {
        let words = vec![
            tinyasr::Word {
                text: "你".into(),
                start: 0.0,
                end: 0.2,
                join: false,
            },
            tinyasr::Word {
                text: "好".into(),
                start: 0.2,
                end: 0.4,
                join: true,
            },
            tinyasr::Word {
                text: "。".into(),
                start: 0.4,
                end: 0.5,
                join: true,
            },
        ];
        let cues = words_to_caption_cues(&words, 0.0, 1.0);
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].text, "你好。");
        assert_eq!(cues[0].words.len(), 1);
        assert_eq!(cues[0].words[0].text, "你好。");
    }

    #[test]
    fn words_to_caption_cues_wraps_long_utterance() {
        let words: Vec<tinyasr::Word> = (0..18)
            .map(|i| word("пример", i as f32 * 0.25, (i + 1) as f32 * 0.25))
            .collect();
        let cues = words_to_caption_cues(&words, 0.0, 1.0);
        assert!(cues.len() >= 2);
        for cue in &cues {
            assert!(cue.text.chars().count() <= 64);
            assert!(cue.end > cue.start);
            assert_eq!(cue.words.len(), cue.text.split_whitespace().count());
        }
    }

    #[test]
    fn resolve_transcription_target_respects_muted_solo_speed_and_selected_errors() {
        use kadr_core::{
            AudioStreamInfo, Clip, ColorInfo, MediaAsset, Rational, StreamIndex, VideoStreamInfo,
        };

        let mut proj = Project::new("test");
        let audio_asset = MediaAsset {
            id: kadr_core::MediaId::new(),
            name: "a.wav".into(),
            path: PathBuf::from("a.wav"),
            duration: Time::from_secs_f64(10.0),
            is_image: false,
            video: None,
            audio: Some(AudioStreamInfo {
                stream_index: StreamIndex(0),
                sample_rate: 48000,
                channels: 2,
            }),
        };
        let video_only_asset = MediaAsset {
            id: kadr_core::MediaId::new(),
            name: "v.mp4".into(),
            path: PathBuf::from("v.mp4"),
            duration: Time::from_secs_f64(10.0),
            is_image: false,
            video: Some(VideoStreamInfo {
                stream_index: StreamIndex(0),
                width: 1920,
                height: 1080,
                fps: Rational::new(30, 1),
                is_vfr: false,
                color: ColorInfo::default(),
                rotation_deg: 0,
            }),
            audio: None,
        };
        let a_id = audio_asset.id;
        let v_id = video_only_asset.id;
        proj.media.insert(audio_asset);
        proj.media.insert(video_only_asset);

        let mut c_late = Clip::new(
            a_id,
            StreamIndex(0),
            Time::from_secs_f64(5.0),
            Time::ZERO,
            Time::from_secs_f64(2.0),
        );
        c_late.speed = Rational::new(2, 1);
        let c_late_id = c_late.id;
        let c_early = Clip::new(
            a_id,
            StreamIndex(0),
            Time::from_secs_f64(1.0),
            Time::ZERO,
            Time::from_secs_f64(2.0),
        );
        let v_clip = Clip::new(
            v_id,
            StreamIndex(0),
            Time::ZERO,
            Time::ZERO,
            Time::from_secs_f64(3.0),
        );
        let v_clip_id = v_clip.id;

        proj.timeline.audio_tracks[0].clips.push(c_late);
        proj.timeline.audio_tracks[1].clips.push(c_early);
        proj.timeline.video_tracks[0].clips.push(v_clip);

        // Without selection: picks earliest timeline clip (A2 at 1.0s)
        let tgt = resolve_transcription_target(&proj, None, Language::En).unwrap();
        assert!((tgt.timeline_offset.as_secs_f64() - 1.0).abs() < 1e-6);

        // Soloing A1 forces picking A1 (at 5.0s, speed 2.0)
        proj.timeline.audio_tracks[0].solo = true;
        let tgt = resolve_transcription_target(&proj, None, Language::En).unwrap();
        assert!((tgt.timeline_offset.as_secs_f64() - 5.0).abs() < 1e-6);
        assert!((tgt.speed - 2.0).abs() < 1e-6);
        proj.timeline.audio_tracks[0].solo = false;

        // Selecting video-only clip errors explicitly instead of transcribing A1/A2
        assert!(resolve_transcription_target(&proj, Some(v_clip_id), Language::En).is_err());

        // Muting A1 and selecting c_late errors explicitly
        proj.timeline.audio_tracks[0].muted = true;
        assert!(resolve_transcription_target(&proj, Some(c_late_id), Language::En).is_err());
    }

    #[test]
    #[ignore = "requires KADR_TINYASR_TEST_DIR with en-ru-uk.tzf.gz, silero_vad.onnx.gz, tinylid.bin.gz"]
    fn real_tinyasr_end_to_end_smoke_test() {
        let dir = PathBuf::from(
            std::env::var("KADR_TINYASR_TEST_DIR").expect("KADR_TINYASR_TEST_DIR env var"),
        );
        let audio = PathBuf::from(
            std::env::var("KADR_TINYASR_TEST_AUDIO").expect("KADR_TINYASR_TEST_AUDIO env var"),
        );
        let model_path = dir.join("en-ru-uk.tzf.gz");
        let target = TranscriptionTarget {
            media_path: audio,
            stream_index: None,
            source_in: None,
            source_end: None,
            timeline_offset: Time::ZERO,
            speed: 1.0,
        };
        let cancel = AtomicBool::new(false);
        let out = run_tinyasr_transcription(
            &model_path,
            &target,
            &TinyAsrLanguage::Auto,
            &cancel,
            Language::En,
        )
        .expect("real TinyASR transcription should succeed");
        assert!(
            matches!(out.detected_lang.as_str(), "en" | "ru" | "uk"),
            "unexpected detected_lang: {}",
            out.detected_lang
        );
    }
}

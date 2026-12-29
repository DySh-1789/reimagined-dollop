use crate::i18n::Language;
use flate2::read::GzDecoder;
use kadr_core::{CaptionCue, ClipId, Project, Time};
use kadr_media::decode_audio_streaming_cancellable;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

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
}

pub struct TinyAsrOutput {
    pub cues: Vec<CaptionCue>,
    pub detected_lang: String,
}

/// Resolves the best audio source for transcription:
/// 1. Primary selected clip (if its asset has audio) — transcribes the clip range and aligns cues to its timeline start.
/// 2. First audio clip on the timeline.
/// 3. First video clip with an audio stream on the timeline.
/// 4. First media pool asset with audio (or any asset, probed in the worker).
pub fn resolve_transcription_target(
    project: &Project,
    primary_selected: Option<ClipId>,
) -> Option<TranscriptionTarget> {
    if let Some(cid) = primary_selected
        && let Some((_, clip)) = project.timeline.find_clip(cid)
        && let Some(asset) = project.media.get(clip.source)
        && let Some(audio) = &asset.audio
    {
        return Some(TranscriptionTarget {
            media_path: asset.path.clone(),
            stream_index: Some(audio.stream_index.0),
            source_in: Some(clip.source_in),
            source_end: Some(clip.source_end()),
            timeline_offset: clip.timeline_start,
        });
    }

    for trk in &project.timeline.audio_tracks {
        for clip in &trk.clips {
            if let Some(asset) = project.media.get(clip.source)
                && let Some(audio) = &asset.audio
            {
                return Some(TranscriptionTarget {
                    media_path: asset.path.clone(),
                    stream_index: Some(audio.stream_index.0),
                    source_in: Some(clip.source_in),
                    source_end: Some(clip.source_end()),
                    timeline_offset: clip.timeline_start,
                });
            }
        }
    }

    for trk in &project.timeline.video_tracks {
        for clip in &trk.clips {
            if let Some(asset) = project.media.get(clip.source)
                && let Some(audio) = &asset.audio
            {
                return Some(TranscriptionTarget {
                    media_path: asset.path.clone(),
                    stream_index: Some(audio.stream_index.0),
                    source_in: Some(clip.source_in),
                    source_end: Some(clip.source_end()),
                    timeline_offset: clip.timeline_start,
                });
            }
        }
    }

    if let Some(asset) = project.media.assets.values().find(|a| a.audio.is_some()) {
        return Some(TranscriptionTarget {
            media_path: asset.path.clone(),
            stream_index: asset.audio.as_ref().map(|a| a.stream_index.0),
            source_in: None,
            source_end: None,
            timeline_offset: Time::ZERO,
        });
    }

    project
        .media
        .assets
        .values()
        .next()
        .map(|a| TranscriptionTarget {
            media_path: a.path.clone(),
            stream_index: a.audio.as_ref().map(|au| au.stream_index.0),
            source_in: None,
            source_end: None,
            timeline_offset: Time::ZERO,
        })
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
        return fallback;
    };
    let Ok(lid_bytes) = read_maybe_gzip(lid_path) else {
        return fallback;
    };
    let Ok(mut lid) = tinyasr::lid::Model::from_bytes(&lid_bytes) else {
        return fallback;
    };
    let _ = lid.set_vad(vad_bytes);
    lid.set_threads(threads);
    lid.detect(audio_16k, candidate_langs)
        .map(|(code, _prob)| code)
        .unwrap_or(fallback)
}

/// Runs in-process Telegram TinyASR transcription on the resolved audio target.
pub fn run_tinyasr_transcription(
    model_path: &Path,
    target: &TranscriptionTarget,
    requested_lang: &TinyAsrLanguage,
    cancel: &AtomicBool,
    ui_lang: Language,
) -> Result<TinyAsrOutput, String> {
    if cancel.load(Ordering::Acquire) {
        return Err(ui_lang
            .t("Transcription cancelled", "Распознавание отменено")
            .to_string());
    }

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

    let stream_index = match target.stream_index {
        Some(idx) => idx,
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

    let threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(1, 4))
        .unwrap_or(2);

    let (models, vad_bytes) = load_tinyasr_models(model_path, &vad_path, threads, ui_lang)?;

    if cancel.load(Ordering::Acquire) {
        return Err(ui_lang
            .t("Transcription cancelled", "Распознавание отменено")
            .to_string());
    }

    let sample_rate = tinyasr::SAMPLE_RATE;
    let start_frame: u64 = target
        .source_in
        .map(|t| ((t.as_secs_f64() * sample_rate as f64).round() as i64).max(0) as u64)
        .unwrap_or(0);
    let end_frame: Option<u64> = target.source_end.map(|t| {
        (((t.as_secs_f64() * sample_rate as f64).round() as i64).max(0) as u64).max(start_frame)
    });

    // When auto-detecting language, buffer up to the first 60s of speech (~3.8 MB at 16 kHz mono)
    // for TinyLID, then drop the LID model before streaming the rest of the recording.
    const LID_MAX_SAMPLES: usize = 60 * tinyasr::SAMPLE_RATE as usize;
    const PUSH_CHUNK_SAMPLES: usize = 4 * tinyasr::SAMPLE_RATE as usize;

    let mut resolved_lang: Option<String> = match requested_lang {
        TinyAsrLanguage::Auto => None,
        TinyAsrLanguage::Code(code) => {
            // Verify the loaded model supports the explicitly chosen language; if the user picked
            // a custom `.tzf` pack that doesn't include `code`, fall back to Auto detection.
            let candidate_ok = models.langs().iter().any(|l| {
                l.eq_ignore_ascii_case(code)
                    || l.split(['-', '_'])
                        .next()
                        .is_some_and(|base| base.eq_ignore_ascii_case(code))
            });
            if candidate_ok {
                Some(code.clone())
            } else {
                None
            }
        }
    };

    let mut transcription: Option<tinyasr::Transcription<'_>> = None;
    if let Some(ref lang_code) = resolved_lang {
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
    }

    let mut lid_probe_buf: Vec<f32> = Vec::new();
    let mut pending_mono: Vec<f32> = Vec::with_capacity(PUSH_CHUNK_SAMPLES);
    let mut all_words: Vec<tinyasr::Word> = Vec::new();
    let mut cur_frame: u64 = 0;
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
                        mono_dest.push(0.5 * (pair[0] + pair[1]));
                    }
                }
            }
        }
        cur_frame = chunk_end;

        // If waiting for Auto language detection and we have 60s of audio, run TinyLID now.
        if transcription.is_none() && lid_probe_buf.len() >= LID_MAX_SAMPLES {
            let langs = models.langs();
            let picked = detect_language_with_tinylid(
                &lid_probe_buf,
                &langs,
                tinylid_path.as_deref(),
                &vad_bytes,
                threads,
            );
            match tinyasr::Transcription::new(&models, &picked, tinyasr::DEFAULT_BEAM) {
                Ok(mut tr) => {
                    for chunk in lid_probe_buf.chunks(PUSH_CHUNK_SAMPLES) {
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
        let langs = models.langs();
        let picked = detect_language_with_tinylid(
            &lid_probe_buf,
            &langs,
            tinylid_path.as_deref(),
            &vad_bytes,
            threads,
        );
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
        for chunk in lid_probe_buf.chunks(PUSH_CHUNK_SAMPLES) {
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
        }
        lid_probe_buf.clear();
        resolved_lang = Some(picked);
        transcription = Some(tr);
    }

    if let Some(mut tr) = transcription {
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
    let cues = words_to_caption_cues(&all_words, offset_secs);
    let detected_lang = resolved_lang.unwrap_or_else(|| "auto".to_string());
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
/// splitting at sentence endings, natural speech pauses, and caption length/duration limits.
pub fn words_to_caption_cues(
    words: &[tinyasr::Word],
    timeline_offset_secs: f64,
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

    let mut cues: Vec<CaptionCue> = Vec::new();
    let mut cur_text = String::new();
    let mut cur_chars: usize = 0;
    let mut cur_words: usize = 0;
    let mut cur_start: f64 = 0.0;
    let mut cur_end: f64 = 0.0;

    let flush = |cues: &mut Vec<CaptionCue>,
                 cur_text: &mut String,
                 cur_chars: &mut usize,
                 cur_words: &mut usize,
                 cur_start: f64,
                 cur_end: f64| {
        let trimmed = cur_text.trim();
        if !trimmed.is_empty() {
            let start_s = (cur_start + offset).max(0.0);
            let end_s = (cur_end + offset).max(start_s + MIN_CUE_DURATION_SECS);
            cues.push(CaptionCue::new(
                Time::from_secs_f64(start_s),
                Time::from_secs_f64(end_s),
                trimmed.to_string(),
            ));
        }
        cur_text.clear();
        *cur_chars = 0;
        *cur_words = 0;
    };

    for w in words {
        let token = w.text.trim();
        if token.is_empty() {
            continue;
        }
        let w_start = if w.start.is_finite() {
            f64::from(w.start).max(0.0)
        } else {
            cur_end
        };
        let w_end = if w.end.is_finite() {
            f64::from(w.end).max(w_start)
        } else {
            w_start + MIN_CUE_DURATION_SECS
        };

        let token_chars = token.chars().count();
        let needs_space = cur_words > 0 && !w.join;
        let projected_chars = cur_chars + usize::from(needs_space) + token_chars;
        let projected_dur = w_end - cur_start;

        if cur_words > 0 {
            let pause = w_start - cur_end;
            if pause >= PAUSE_SPLIT_SECS
                || projected_chars > MAX_CUE_CHARS
                || cur_words >= MAX_CUE_WORDS
                || projected_dur > MAX_CUE_SECS
            {
                flush(
                    &mut cues,
                    &mut cur_text,
                    &mut cur_chars,
                    &mut cur_words,
                    cur_start,
                    cur_end,
                );
            }
        }

        if cur_words == 0 {
            cur_start = w_start;
            cur_end = w_end;
        } else {
            if !w.join {
                cur_text.push(' ');
                cur_chars += 1;
            }
            cur_end = cur_end.max(w_end);
        }
        cur_text.push_str(token);
        cur_chars += token_chars;
        cur_words += 1;

        if ends_with_sentence_punct(token)
            || (cur_chars >= CLAUSE_MIN_CHARS && ends_with_clause_punct(token))
        {
            flush(
                &mut cues,
                &mut cur_text,
                &mut cur_chars,
                &mut cur_words,
                cur_start,
                cur_end,
            );
        }
    }

    flush(
        &mut cues,
        &mut cur_text,
        &mut cur_chars,
        &mut cur_words,
        cur_start,
        cur_end,
    );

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
    fn words_to_caption_cues_splits_sentences_and_pauses() {
        let words = vec![
            word("Привет,", 0.0, 0.4),
            word("мир!", 0.45, 0.9),
            word("Это", 1.0, 1.3),
            word("тест", 1.35, 1.8),
            word("после", 3.2, 3.6),
            word("паузы.", 3.65, 4.1),
        ];
        let cues = words_to_caption_cues(&words, 10.0);
        assert_eq!(cues.len(), 3);
        assert_eq!(cues[0].text, "Привет, мир!");
        assert!((cues[0].start.as_secs_f64() - 10.0).abs() < 1e-3);
        assert!((cues[0].end.as_secs_f64() - 10.9).abs() < 1e-3);
        assert_eq!(cues[1].text, "Это тест");
        assert_eq!(cues[2].text, "после паузы.");
        assert!((cues[2].start.as_secs_f64() - 13.2).abs() < 1e-3);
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
        let cues = words_to_caption_cues(&words, 0.0);
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].text, "你好。");
    }

    #[test]
    fn words_to_caption_cues_wraps_long_utterance() {
        let words: Vec<tinyasr::Word> = (0..18)
            .map(|i| word("пример", i as f32 * 0.25, (i + 1) as f32 * 0.25))
            .collect();
        let cues = words_to_caption_cues(&words, 0.0);
        assert!(cues.len() >= 2);
        for cue in &cues {
            assert!(cue.text.chars().count() <= 64);
            assert!(cue.end > cue.start);
        }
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

use crate::media::{AudioStreamInfo, MediaId, VideoStreamInfo};
use crate::project::{PROJECT_SCHEMA_VERSION, Project, SequenceSettings};
use crate::time::Time;
use crate::timeline::Timeline;
use serde::Serialize;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum IoError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("ron serialize error: {0}")]
    Serialize(#[from] ron::Error),
    #[error("ron parse error: {0}")]
    Deserialize(#[from] ron::error::SpannedError),
    #[error("unsupported project schema version {0} (current {PROJECT_SCHEMA_VERSION})")]
    UnsupportedVersion(u32),
    #[error("invalid project data: {0}")]
    InvalidProject(String),
}

fn default_autosave_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Ok(dir) = std::env::var("LOCALAPPDATA")
            && !dir.is_empty()
        {
            return PathBuf::from(dir).join("Kadr").join("autosave");
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Ok(dir) = std::env::var("XDG_DATA_HOME")
            && !dir.is_empty()
        {
            return PathBuf::from(dir).join("kadr").join("autosave");
        }
        if let Ok(home) = std::env::var("HOME")
            && !home.is_empty()
        {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("kadr")
                .join("autosave");
        }
    }
    std::env::temp_dir().join("kadr-autosave")
}

pub fn autosave_path(project_path: Option<&Path>) -> PathBuf {
    match project_path {
        Some(p) => {
            let mut s = p.as_os_str().to_os_string();
            s.push(".autosave");
            PathBuf::from(s)
        }
        None => default_autosave_dir().join("untitled.kadr.autosave"),
    }
}

fn effective_base_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

#[derive(Serialize)]
struct StoredProject<'a> {
    version: u32,
    id: Uuid,
    name: &'a str,
    settings: &'a SequenceSettings,
    media: StoredMediaPool<'a>,
    timeline: &'a Timeline,
}

#[derive(Serialize)]
struct StoredMediaPool<'a> {
    assets: BTreeMap<MediaId, StoredMediaAsset<'a>>,
}

#[derive(Serialize)]
struct StoredMediaAsset<'a> {
    id: MediaId,
    name: &'a str,
    path: PathBuf,
    duration: Time,
    is_image: bool,
    video: &'a Option<VideoStreamInfo>,
    audio: &'a Option<AudioStreamInfo>,
}

#[inline]
fn canonicalize_f32_zero(v: &mut f32) {
    if *v == 0.0 {
        *v = 0.0;
    }
}

fn canonicalize_effect_zeros(kind: &mut crate::clip::EffectKind) {
    use crate::clip::EffectKind;
    match kind {
        EffectKind::ColorAdjust {
            brightness,
            contrast,
            saturation,
        } => {
            canonicalize_f32_zero(brightness);
            canonicalize_f32_zero(contrast);
            canonicalize_f32_zero(saturation);
        }
        EffectKind::Vignette { strength } => canonicalize_f32_zero(strength),
        EffectKind::WhiteBalance { temperature, tint } => {
            canonicalize_f32_zero(temperature);
            canonicalize_f32_zero(tint);
        }
        EffectKind::ChromaKey {
            key_rgb,
            similarity,
            smoothness,
        } => {
            for c in key_rgb {
                canonicalize_f32_zero(c);
            }
            canonicalize_f32_zero(similarity);
            canonicalize_f32_zero(smoothness);
        }
        EffectKind::Crop {
            left,
            right,
            top,
            bottom,
        } => {
            canonicalize_f32_zero(left);
            canonicalize_f32_zero(right);
            canonicalize_f32_zero(top);
            canonicalize_f32_zero(bottom);
        }
        EffectKind::HueShift { degrees } => canonicalize_f32_zero(degrees),
        EffectKind::Blur { radius } => canonicalize_f32_zero(radius),
        EffectKind::Sharpen { amount } => canonicalize_f32_zero(amount),
        EffectKind::ColorWheels { lift, gamma, gain } => {
            for c in lift
                .iter_mut()
                .chain(gamma.iter_mut())
                .chain(gain.iter_mut())
            {
                canonicalize_f32_zero(c);
            }
        }
        EffectKind::AudioEq {
            low_db,
            mid_db,
            high_db,
        } => {
            canonicalize_f32_zero(low_db);
            canonicalize_f32_zero(mid_db);
            canonicalize_f32_zero(high_db);
        }
        EffectKind::AudioDynamics {
            gate_threshold_db,
            comp_threshold_db,
            comp_ratio,
        } => {
            canonicalize_f32_zero(gate_threshold_db);
            canonicalize_f32_zero(comp_threshold_db);
            canonicalize_f32_zero(comp_ratio);
        }
        EffectKind::Flip { .. } | EffectKind::BlendMode { .. } | EffectKind::AudioFades { .. } => {}
    }
}

fn canonicalize_keyframes_zeros(kf: &mut crate::keyframes::ClipKeyframes) {
    let tracks = [
        &mut kf.pos_x,
        &mut kf.pos_y,
        &mut kf.scale_x,
        &mut kf.scale_y,
        &mut kf.rotation_deg,
        &mut kf.opacity,
        &mut kf.brightness,
        &mut kf.contrast,
        &mut kf.saturation,
        &mut kf.volume_db,
    ];
    for trk in tracks {
        for key in &mut trk.keys {
            canonicalize_f32_zero(&mut key.value);
        }
    }
}

fn canonicalize_timeline_zeros(timeline: &mut Timeline) {
    for track in timeline
        .video_tracks
        .iter_mut()
        .chain(timeline.audio_tracks.iter_mut())
    {
        for clip in &mut track.clips {
            canonicalize_f32_zero(&mut clip.transform.x);
            canonicalize_f32_zero(&mut clip.transform.y);
            canonicalize_f32_zero(&mut clip.transform.scale_x);
            canonicalize_f32_zero(&mut clip.transform.scale_y);
            canonicalize_f32_zero(&mut clip.transform.rotation_deg);
            canonicalize_f32_zero(&mut clip.opacity);
            canonicalize_f32_zero(&mut clip.audio.gain_db);
            canonicalize_f32_zero(&mut clip.audio.pan);
            for eff in &mut clip.effects {
                canonicalize_effect_zeros(&mut eff.kind);
            }
            canonicalize_keyframes_zeros(&mut clip.keyframes);
        }
    }
    for title in &mut timeline.titles {
        canonicalize_f32_zero(&mut title.pos_x);
        canonicalize_f32_zero(&mut title.pos_y);
        canonicalize_f32_zero(&mut title.font_size);
        canonicalize_f32_zero(&mut title.outline_px);
    }
    canonicalize_f32_zero(&mut timeline.caption_appearance.y_pos_norm);
    canonicalize_f32_zero(&mut timeline.caption_appearance.font_scale);
    canonicalize_f32_zero(&mut timeline.caption_appearance.bg_opacity);
}

fn deterministic_pretty_config() -> ron::ser::PrettyConfig {
    ron::ser::PrettyConfig::new()
        .new_line("\n")
        .indentor("    ")
        .separator(" ")
        .depth_limit(usize::MAX)
        .struct_names(false)
        .enumerate_arrays(false)
        .compact_arrays(false)
        .compact_structs(false)
        .compact_maps(false)
        .escape_strings(true)
        .number_suffixes(false)
}

fn prepare_stored_project_with_timeline<'a>(
    project: &'a Project,
    timeline: &'a Timeline,
    path: &Path,
) -> StoredProject<'a> {
    let abs_base = canonicalize_best_effort(effective_base_dir(path));
    let assets = project
        .media
        .assets
        .iter()
        .map(|(&id, asset)| {
            (
                id,
                StoredMediaAsset {
                    id: asset.id,
                    name: &asset.name,
                    path: make_relative_or_keep_with_base(&asset.path, &abs_base),
                    duration: asset.duration,
                    is_image: asset.is_image,
                    video: &asset.video,
                    audio: &asset.audio,
                },
            )
        })
        .collect();
    StoredProject {
        version: project.version,
        id: project.id,
        name: &project.name,
        settings: &project.settings,
        media: StoredMediaPool { assets },
        timeline,
    }
}

fn prepare_stored_project<'a>(project: &'a Project, path: &Path) -> StoredProject<'a> {
    prepare_stored_project_with_timeline(project, &project.timeline, path)
}

#[inline]
fn is_neg_zero(v: f32) -> bool {
    v.to_bits() == (-0.0_f32).to_bits()
}

fn effect_has_neg_zero(kind: &crate::clip::EffectKind) -> bool {
    use crate::clip::EffectKind;
    match kind {
        EffectKind::ColorAdjust {
            brightness,
            contrast,
            saturation,
        } => is_neg_zero(*brightness) || is_neg_zero(*contrast) || is_neg_zero(*saturation),
        EffectKind::Vignette { strength } => is_neg_zero(*strength),
        EffectKind::WhiteBalance { temperature, tint } => {
            is_neg_zero(*temperature) || is_neg_zero(*tint)
        }
        EffectKind::ChromaKey {
            key_rgb,
            similarity,
            smoothness,
        } => {
            key_rgb.iter().copied().any(is_neg_zero)
                || is_neg_zero(*similarity)
                || is_neg_zero(*smoothness)
        }
        EffectKind::Crop {
            left,
            right,
            top,
            bottom,
        } => is_neg_zero(*left) || is_neg_zero(*right) || is_neg_zero(*top) || is_neg_zero(*bottom),
        EffectKind::HueShift { degrees } => is_neg_zero(*degrees),
        EffectKind::Blur { radius } => is_neg_zero(*radius),
        EffectKind::Sharpen { amount } => is_neg_zero(*amount),
        EffectKind::ColorWheels { lift, gamma, gain } => lift
            .iter()
            .chain(gamma.iter())
            .chain(gain.iter())
            .copied()
            .any(is_neg_zero),
        EffectKind::AudioEq {
            low_db,
            mid_db,
            high_db,
        } => is_neg_zero(*low_db) || is_neg_zero(*mid_db) || is_neg_zero(*high_db),
        EffectKind::AudioDynamics {
            gate_threshold_db,
            comp_threshold_db,
            comp_ratio,
        } => {
            is_neg_zero(*gate_threshold_db)
                || is_neg_zero(*comp_threshold_db)
                || is_neg_zero(*comp_ratio)
        }
        EffectKind::Flip { .. } | EffectKind::BlendMode { .. } | EffectKind::AudioFades { .. } => {
            false
        }
    }
}

fn keyframes_has_neg_zero(kf: &crate::keyframes::ClipKeyframes) -> bool {
    let tracks = [
        &kf.pos_x,
        &kf.pos_y,
        &kf.scale_x,
        &kf.scale_y,
        &kf.rotation_deg,
        &kf.opacity,
        &kf.brightness,
        &kf.contrast,
        &kf.saturation,
        &kf.volume_db,
    ];
    tracks
        .iter()
        .any(|trk| trk.keys.iter().any(|k| is_neg_zero(k.value)))
}

fn timeline_has_neg_zero(timeline: &Timeline) -> bool {
    for track in timeline
        .video_tracks
        .iter()
        .chain(timeline.audio_tracks.iter())
    {
        for clip in &track.clips {
            if is_neg_zero(clip.transform.x)
                || is_neg_zero(clip.transform.y)
                || is_neg_zero(clip.transform.scale_x)
                || is_neg_zero(clip.transform.scale_y)
                || is_neg_zero(clip.transform.rotation_deg)
                || is_neg_zero(clip.opacity)
                || is_neg_zero(clip.audio.gain_db)
                || is_neg_zero(clip.audio.pan)
                || clip.effects.iter().any(|e| effect_has_neg_zero(&e.kind))
                || keyframes_has_neg_zero(&clip.keyframes)
            {
                return true;
            }
        }
    }
    timeline.titles.iter().any(|t| {
        is_neg_zero(t.pos_x)
            || is_neg_zero(t.pos_y)
            || is_neg_zero(t.font_size)
            || is_neg_zero(t.outline_px)
    }) || is_neg_zero(timeline.caption_appearance.y_pos_norm)
        || is_neg_zero(timeline.caption_appearance.font_scale)
        || is_neg_zero(timeline.caption_appearance.bg_opacity)
}

pub fn save_project(project: &Project, path: &Path) -> Result<(), IoError> {
    let ron_str = if timeline_has_neg_zero(&project.timeline) {
        let mut timeline = project.timeline.clone();
        canonicalize_timeline_zeros(&mut timeline);
        let stored = prepare_stored_project_with_timeline(project, &timeline, path);
        ron::ser::to_string_pretty(&stored, deterministic_pretty_config())?
    } else {
        let stored = prepare_stored_project_with_timeline(project, &project.timeline, path);
        ron::ser::to_string_pretty(&stored, deterministic_pretty_config())?
    };
    atomic_write(path, ron_str.as_bytes())?;
    Ok(())
}

pub fn load_project(path: &Path) -> Result<Project, IoError> {
    let text = std::fs::read_to_string(path)?;
    let mut project = migrate_ron(&text)?;
    let base_dir = absolutize(effective_base_dir(path));
    for asset in project.media.assets.values_mut() {
        if asset.path.is_relative() {
            asset.path = normalize_path(&base_dir.join(&asset.path));
        }
    }
    Ok(project)
}

pub fn write_autosave(project: &Project, project_path: Option<&Path>) -> Result<PathBuf, IoError> {
    let dest = autosave_path(project_path);
    let stored = prepare_stored_project(project, &dest);
    atomic_write_fn(&dest, |writer| {
        ron::Options::default()
            .to_io_writer(writer, &stored)
            .map_err(|e| std::io::Error::other(format!("ron serialize: {e}")))
    })?;
    Ok(dest)
}

pub fn remove_autosave(project_path: Option<&Path>) {
    let dest = autosave_path(project_path);
    if let Err(e) = std::fs::remove_file(&dest)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        let _ = e;
    }
}

/// Returns the `.autosave` path when a recoverable autosave exists that is newer than
/// `project_path` (or any untitled autosave when `project_path` is `None`).
pub fn has_newer_autosave(project_path: Option<&Path>) -> Option<PathBuf> {
    let auto = autosave_path(project_path);
    let auto_meta = std::fs::metadata(&auto).ok()?;
    if !auto_meta.is_file() || auto_meta.len() == 0 {
        return None;
    }
    match project_path {
        Some(main_path) => {
            let auto_mtime = auto_meta.modified().ok();
            let main_mtime = std::fs::metadata(main_path)
                .ok()
                .and_then(|m| m.modified().ok());
            match (auto_mtime, main_mtime) {
                (Some(am), Some(mm)) if am > mm => Some(auto),
                (Some(_), None) => Some(auto),
                _ => None,
            }
        }
        None => Some(auto),
    }
}

type MigrationStep = fn(Project) -> Result<Project, IoError>;

/// Ordered schema migrations where index `v` upgrades schema version `v` -> `v + 1`.
const MIGRATIONS: &[MigrationStep] = &[migrate_v0_to_v1];

pub fn migrate_ron(input: &str) -> Result<Project, IoError> {
    // Attempt direct parse first; if legacy v0 omitted `version`, inject `version: 0` and retry.
    let parsed = match ron::from_str::<Project>(input) {
        Ok(proj) => proj,
        Err(err) => {
            if let Some(rest) = strip_leading_ron_trivia(input).strip_prefix('(') {
                let patched = format!("(\n    version: 0,\n{rest}");
                ron::from_str::<Project>(&patched).map_err(|_| IoError::Deserialize(err))?
            } else {
                return Err(IoError::Deserialize(err));
            }
        }
    };
    let mut proj = apply_migrations(parsed)?;
    let has_caption_appearance = input.contains("caption_appearance:");
    if !has_caption_appearance
        && proj.timeline.caption_appearance.style == crate::captions::CaptionStyle::Classic
        && proj.timeline.caption_style != crate::captions::CaptionStyle::Classic
    {
        proj.timeline.caption_appearance.style = proj.timeline.caption_style;
    } else {
        proj.timeline.caption_style = proj.timeline.caption_appearance.style;
    }
    proj.timeline.caption_appearance = proj.timeline.caption_appearance.sanitized();
    proj.timeline
        .captions
        .sort_by_key(|c| (c.start, c.end, c.id));
    proj.validate().map_err(IoError::InvalidProject)?;
    Ok(proj)
}

fn apply_migrations(mut proj: Project) -> Result<Project, IoError> {
    if proj.version > PROJECT_SCHEMA_VERSION {
        return Err(IoError::UnsupportedVersion(proj.version));
    }
    while proj.version < PROJECT_SCHEMA_VERSION {
        let step = MIGRATIONS
            .get(proj.version as usize)
            .ok_or(IoError::UnsupportedVersion(proj.version))?;
        proj = step(proj)?;
    }
    Ok(proj)
}

fn strip_leading_ron_trivia(mut s: &str) -> &str {
    loop {
        let trimmed = s.trim_start();
        if let Some(after_comment) = trimmed.strip_prefix("//") {
            match after_comment.find('\n') {
                Some(pos) => s = &after_comment[pos + 1..],
                None => return "",
            }
        } else if let Some(after_open) = trimmed.strip_prefix("/*") {
            let mut rest = after_open;
            let mut depth = 1usize;
            while depth > 0 {
                let bytes = rest.as_bytes();
                let mut i = 0;
                let mut found = false;
                while i + 1 < bytes.len() {
                    if bytes[i] == b'/' && bytes[i + 1] == b'*' {
                        depth += 1;
                        rest = &rest[i + 2..];
                        found = true;
                        break;
                    }
                    if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                        depth -= 1;
                        rest = &rest[i + 2..];
                        found = true;
                        break;
                    }
                    i += 1;
                }
                if !found {
                    return "";
                }
            }
            s = rest;
        } else {
            return trimmed;
        }
    }
}

fn migrate_v0_to_v1(mut proj: Project) -> Result<Project, IoError> {
    proj.version = 1;
    Ok(proj)
}

fn atomic_write(dest: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    atomic_write_fn(dest, |w| w.write_all(bytes))
}

fn atomic_write_fn<F>(dest: &Path, write_fn: F) -> Result<(), std::io::Error>
where
    F: FnOnce(&mut std::io::BufWriter<std::fs::File>) -> std::io::Result<()>,
{
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let mut tmp_os = dest.as_os_str().to_os_string();
    tmp_os.push(format!(".{}.tmp", Uuid::new_v4()));
    let tmp = PathBuf::from(tmp_os);
    let write_res = std::fs::File::create(&tmp).and_then(|f| {
        let mut bw = std::io::BufWriter::with_capacity(64 * 1024, f);
        write_fn(&mut bw)?;
        bw.flush()?;
        bw.into_inner()
            .map_err(std::io::IntoInnerError::into_error)?
            .sync_all()
    });
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }

    let mut last_err = None;
    for attempt in 0..5 {
        match std::fs::rename(&tmp, dest) {
            Ok(()) => {
                #[cfg(unix)]
                sync_parent_dir(dest);
                return Ok(());
            }
            Err(e) => {
                let retryable = e.kind() == std::io::ErrorKind::PermissionDenied;
                last_err = Some(e);
                if !retryable || attempt == 4 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20 * (attempt as u64 + 1)));
            }
        }
    }
    let _ = std::fs::remove_file(&tmp);
    Err(last_err.unwrap_or_else(|| std::io::Error::other("atomic rename failed")))
}

#[cfg(unix)]
fn sync_parent_dir(dest: &Path) {
    let parent = effective_base_dir(dest);
    if let Ok(dir) = std::fs::File::open(parent) {
        let _ = dir.sync_all();
    }
}

fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path
    }
}

fn absolutize(path: &Path) -> PathBuf {
    if path.is_absolute() {
        normalize_path(path)
    } else if let Ok(cwd) = std::env::current_dir() {
        normalize_path(&cwd.join(path))
    } else {
        normalize_path(path)
    }
}

fn canonicalize_best_effort(path: &Path) -> PathBuf {
    let abs = absolutize(path);
    if let Ok(canon) = std::fs::canonicalize(&abs) {
        return strip_verbatim_prefix(canon);
    }
    if let (Some(parent), Some(name)) = (abs.parent(), abs.file_name())
        && !parent.as_os_str().is_empty()
        && let Ok(canon_parent) = std::fs::canonicalize(parent)
    {
        return strip_verbatim_prefix(canon_parent).join(name);
    }
    strip_verbatim_prefix(abs)
}

fn make_relative_or_keep_with_base(target: &Path, abs_base: &Path) -> PathBuf {
    let abs_target = canonicalize_best_effort(target);

    match diff_paths(&abs_target, abs_base) {
        Some(rel) => PathBuf::from(rel.to_string_lossy().replace('\\', "/")),
        None => abs_target,
    }
}

fn diff_paths(path: &Path, base: &Path) -> Option<PathBuf> {
    let mut ita = path.components();
    let mut itb = base.components();
    let mut comps: Vec<Component<'_>> = Vec::new();
    loop {
        match (ita.next(), itb.next()) {
            (None, None) => break,
            (Some(a), None) => {
                comps.push(a);
                comps.extend(ita);
                break;
            }
            (None, Some(_)) => {
                comps.push(Component::ParentDir);
                for _ in itb {
                    comps.push(Component::ParentDir);
                }
                break;
            }
            (Some(a), Some(b)) if comps.is_empty() && a == b => continue,
            (Some(Component::Prefix(a)), Some(Component::Prefix(b)))
                if comps.is_empty() && a != b =>
            {
                return None;
            }
            (Some(a), Some(Component::CurDir)) => {
                comps.push(a);
            }
            (Some(_), Some(Component::ParentDir)) => return None,
            (Some(a), Some(_)) => {
                comps.push(Component::ParentDir);
                for _ in itb {
                    comps.push(Component::ParentDir);
                }
                comps.push(a);
                comps.extend(ita);
                break;
            }
        }
    }
    if comps.is_empty() {
        Some(PathBuf::from("."))
    } else {
        Some(comps.into_iter().collect())
    }
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut stack: Vec<Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(stack.last(), Some(Component::Normal(_))) {
                    stack.pop();
                } else {
                    stack.push(comp);
                }
            }
            other => stack.push(other),
        }
    }
    stack.into_iter().collect()
}

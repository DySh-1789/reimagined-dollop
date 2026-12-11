use crate::project::{PROJECT_SCHEMA_VERSION, Project};
use std::path::{Component, Path, PathBuf};
use thiserror::Error;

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
}

pub fn autosave_path(project_path: Option<&Path>) -> PathBuf {
    match project_path {
        Some(p) => {
            let mut s = p.as_os_str().to_os_string();
            s.push(".autosave");
            PathBuf::from(s)
        }
        None => std::env::temp_dir().join("untitled.kadr.autosave"),
    }
}

pub fn save_project(project: &Project, path: &Path) -> Result<(), IoError> {
    let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut stored = project.clone();
    for asset in stored.media.assets.values_mut() {
        asset.path = make_relative_or_keep(&asset.path, base_dir);
    }
    let ron_str = ron::ser::to_string_pretty(&stored, ron::ser::PrettyConfig::default())?;
    atomic_write(path, ron_str.as_bytes())?;
    Ok(())
}

pub fn load_project(path: &Path) -> Result<Project, IoError> {
    let text = std::fs::read_to_string(path)?;
    let mut project = migrate_ron(&text)?;
    let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
    for asset in project.media.assets.values_mut() {
        if asset.path.is_relative() {
            asset.path = normalize_path(&base_dir.join(&asset.path));
        }
    }
    Ok(project)
}

pub fn write_autosave(project: &Project, project_path: Option<&Path>) -> Result<PathBuf, IoError> {
    let dest = autosave_path(project_path);
    save_project(project, &dest)?;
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

pub fn migrate_ron(input: &str) -> Result<Project, IoError> {
    // Attempt v1 direct parse first; if schema v0 existed without `version`, migrate it.
    match ron::from_str::<Project>(input) {
        Ok(proj) => {
            if proj.version == 0 {
                return migrate_v0_to_v1(proj);
            }
            if proj.version > PROJECT_SCHEMA_VERSION {
                return Err(IoError::UnsupportedVersion(proj.version));
            }
            Ok(proj)
        }
        Err(err) => {
            // Try adding `version: 0` if a legacy v0 snippet omitted the version field.
            if let Some(rest) = input.trim_start().strip_prefix('(') {
                let patched = format!("(\n    version: 0,\n{rest}");
                if let Ok(proj) = ron::from_str::<Project>(&patched) {
                    return migrate_v0_to_v1(proj);
                }
            }
            Err(IoError::Deserialize(err))
        }
    }
}

fn migrate_v0_to_v1(mut proj: Project) -> Result<Project, IoError> {
    proj.version = PROJECT_SCHEMA_VERSION;
    Ok(proj)
}

fn atomic_write(dest: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let mut tmp_os = dest.as_os_str().to_os_string();
    tmp_os.push(".tmp");
    let tmp = PathBuf::from(tmp_os);
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, dest)?;
    Ok(())
}

fn canonicalize_best_effort(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        && !parent.as_os_str().is_empty()
        && let Ok(canon_parent) = std::fs::canonicalize(parent)
    {
        return canon_parent.join(name);
    }
    normalize_path(path)
}

fn make_relative_or_keep(target: &Path, base: &Path) -> PathBuf {
    if target.is_relative() {
        return PathBuf::from(target.to_string_lossy().replace('\\', "/"));
    }
    let abs_target = canonicalize_best_effort(target);
    let abs_base = canonicalize_best_effort(base);

    match diff_paths(&abs_target, &abs_base) {
        Some(rel) => PathBuf::from(rel.to_string_lossy().replace('\\', "/")),
        None => target.to_path_buf(),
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

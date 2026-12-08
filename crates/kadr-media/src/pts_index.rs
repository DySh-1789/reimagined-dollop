use crate::probe::MediaError;
use crate::ts::ff_ts_to_time;
use ffmpeg_next::format;
use kadr_core::Time;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtsEntry {
    pub pts: Time,
    pub dts: i64,
    pub is_keyframe: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PtsIndex {
    pub stream_index: usize,
    pub entries: Vec<PtsEntry>,
    pub is_vfr: bool,
}

impl PtsIndex {
    pub fn build_or_load(path: &Path, stream_index: usize) -> Result<Self, MediaError> {
        if let Some(cache_path) = cache_file_for(path, &format!("pts_{stream_index}.ron"))
            && let Ok(raw) = std::fs::read_to_string(&cache_path)
            && let Ok(idx) = ron::from_str::<PtsIndex>(&raw)
        {
            return Ok(idx);
        }

        let idx = Self::build(path, stream_index)?;
        if let Some(cache_path) = cache_file_for(path, &format!("pts_{stream_index}.ron")) {
            if let Some(parent) = cache_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(text) = ron::to_string(&idx) {
                let _ = std::fs::write(&cache_path, text);
            }
        }
        Ok(idx)
    }

    pub fn build(path: &Path, stream_index: usize) -> Result<Self, MediaError> {
        crate::init();
        let mut ictx = format::input(path)?;
        let tb = ictx
            .stream(stream_index)
            .ok_or(MediaError::InvalidStream(stream_index))?
            .time_base();

        let mut entries = Vec::new();
        for (stream, packet) in ictx.packets() {
            if stream.index() != stream_index {
                continue;
            }
            let raw_pts = packet.pts().or_else(|| packet.dts()).unwrap_or(0);
            let pts = ff_ts_to_time(raw_pts, tb);
            let dts = packet.dts().unwrap_or(raw_pts);
            entries.push(PtsEntry {
                pts,
                dts,
                is_keyframe: packet.is_key(),
            });
        }
        entries.sort_by_key(|e| e.pts);

        let is_vfr = if entries.len() >= 3 {
            let mut min_delta = i64::MAX;
            let mut max_delta = i64::MIN;
            for w in entries.windows(2) {
                let d = (w[1].pts.0 - w[0].pts.0).max(0);
                if d > 0 {
                    min_delta = min_delta.min(d);
                    max_delta = max_delta.max(d);
                }
            }
            min_delta < i64::MAX && (max_delta - min_delta) > (min_delta / 10).max(1_000)
        } else {
            false
        };

        Ok(Self {
            stream_index,
            entries,
            is_vfr,
        })
    }

    /// Returns the last frame entry with `pts <= t` (or the first frame if `t` precedes it).
    pub fn frame_at(&self, t: Time) -> Option<&PtsEntry> {
        if self.entries.is_empty() {
            return None;
        }
        let pos = self.entries.partition_point(|e| e.pts <= t);
        if pos == 0 {
            Some(&self.entries[0])
        } else {
            Some(&self.entries[pos - 1])
        }
    }

    /// Returns the last keyframe entry at or before `pts`.
    pub fn keyframe_before(&self, pts: Time) -> Option<&PtsEntry> {
        let pos = self.entries.partition_point(|e| e.pts <= pts);
        self.entries[..pos].iter().rev().find(|e| e.is_keyframe)
    }
}

pub fn cache_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("kadr");
    }
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA")
        && !local_app_data.is_empty()
    {
        return PathBuf::from(local_app_data).join("kadr").join("cache");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home).join(".cache").join("kadr");
    }
    std::env::temp_dir().join("kadr_cache")
}

#[inline]
fn fnv1a_update(hash: &mut u64, bytes: &[u8]) {
    const FNV_PRIME: u64 = 0x0000_0100_0000_01B3;
    for &b in bytes {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(FNV_PRIME);
    }
}

pub fn media_cache_key(path: &Path) -> Option<String> {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    let meta = std::fs::metadata(path).ok()?;
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut h = FNV_OFFSET;
    fnv1a_update(&mut h, abs.to_string_lossy().as_bytes());
    fnv1a_update(&mut h, &[0xff]);
    fnv1a_update(&mut h, &meta.len().to_le_bytes());
    if let Ok(modified) = meta.modified()
        && let Ok(dur) = modified.duration_since(std::time::UNIX_EPOCH)
    {
        fnv1a_update(&mut h, &dur.as_nanos().to_le_bytes());
    }
    Some(format!("{h:016x}"))
}

pub fn cache_file_for(path: &Path, filename: &str) -> Option<PathBuf> {
    let key = media_cache_key(path)?;
    Some(cache_dir().join(key).join(filename))
}

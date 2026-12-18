use crate::probe::MediaError;
use crate::ts::ff_ts_to_time;
use ffmpeg_next::format;
use kadr_core::Time;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

static CACHE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn atomic_write_bytes(dest: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let seq = CACHE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let mut tmp_os = dest.as_os_str().to_os_string();
    tmp_os.push(format!(".{pid}.{seq}.tmp"));
    let tmp = PathBuf::from(tmp_os);
    if let Err(e) = std::fs::File::create(&tmp).and_then(|mut f| {
        f.write_all(bytes)?;
        f.sync_all()
    }) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let mut last_err = None;
    for attempt in 0..5 {
        match std::fs::rename(&tmp, dest) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && attempt < 4 => {
                last_err = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(15 * (attempt as u64 + 1)));
            }
            Err(e) => {
                last_err = Some(e);
                break;
            }
        }
    }
    let _ = std::fs::remove_file(&tmp);
    Err(last_err.unwrap_or_else(|| std::io::Error::other("atomic cache write failed")))
}

/// Instructs the FFmpeg demuxer to drop packets from all streams except `keep_stream` so
/// video/audio streams that aren't being decoded are skipped inside `av_read_frame`.
pub(crate) fn discard_other_streams(ictx: &mut format::context::Input, keep_stream: usize) {
    for mut st in ictx.streams_mut() {
        if st.index() != keep_stream {
            unsafe {
                (*st.as_mut_ptr()).discard = ffmpeg_next::ffi::AVDiscard::AVDISCARD_ALL;
            }
        }
    }
}

const PTS_CACHE_MAGIC: &[u8; 4] = b"KPTS";
const PTS_CACHE_VERSION: u32 = 2;
const PTS_HEADER_LEN: usize = 28;
const PTS_ENTRY_LEN: usize = 9;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtsEntry {
    pub pts: Time,
    pub is_keyframe: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PtsIndex {
    pub stream_index: usize,
    pub entries: Vec<PtsEntry>,
    pub is_vfr: bool,
    /// Original container/stream PTS origin subtracted from `entries` so all normalized timestamps
    /// start near `Time::ZERO`, matching proxy files and 0-based `Clip::source_in`.
    #[serde(default)]
    pub pts_offset: Time,
}

impl PtsIndex {
    pub fn to_binary(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(PTS_HEADER_LEN + self.entries.len() * PTS_ENTRY_LEN);
        out.extend_from_slice(PTS_CACHE_MAGIC);
        out.extend_from_slice(&PTS_CACHE_VERSION.to_le_bytes());
        let stream_index = u32::try_from(self.stream_index).expect("stream_index exceeds u32::MAX");
        let entry_count =
            u32::try_from(self.entries.len()).expect("pts entry count exceeds u32::MAX");
        out.extend_from_slice(&stream_index.to_le_bytes());
        out.push(u8::from(self.is_vfr));
        out.extend_from_slice(&[0u8; 3]);
        out.extend_from_slice(&entry_count.to_le_bytes());
        out.extend_from_slice(&self.pts_offset.0.to_le_bytes());
        for e in &self.entries {
            out.extend_from_slice(&e.pts.0.to_le_bytes());
            out.push(u8::from(e.is_keyframe));
        }
        out
    }

    pub fn from_binary(bytes: &[u8], expected_stream: usize) -> Option<Self> {
        if bytes.len() < PTS_HEADER_LEN || &bytes[0..4] != PTS_CACHE_MAGIC {
            return None;
        }
        let version = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
        if version != PTS_CACHE_VERSION {
            return None;
        }
        let stream_index = u32::from_le_bytes(bytes[8..12].try_into().ok()?) as usize;
        if stream_index != expected_stream {
            return None;
        }
        let is_vfr = bytes[12] != 0;
        let count = u32::from_le_bytes(bytes[16..20].try_into().ok()?) as usize;
        let pts_offset = Time(i64::from_le_bytes(bytes[20..28].try_into().ok()?));
        let expected_len = PTS_HEADER_LEN.checked_add(count.checked_mul(PTS_ENTRY_LEN)?)?;
        if bytes.len() != expected_len {
            return None;
        }
        let mut entries = Vec::with_capacity(count);
        let mut pos = PTS_HEADER_LEN;
        let mut prev_pts: Option<i64> = None;
        for _ in 0..count {
            let pts = i64::from_le_bytes(bytes[pos..pos + 8].try_into().ok()?);
            if let Some(prev) = prev_pts
                && pts < prev
            {
                return None;
            }
            prev_pts = Some(pts);
            let is_keyframe = bytes[pos + 8] != 0;
            entries.push(PtsEntry {
                pts: Time(pts),
                is_keyframe,
            });
            pos += PTS_ENTRY_LEN;
        }
        Some(Self {
            stream_index,
            entries,
            is_vfr,
            pts_offset,
        })
    }

    pub fn build_or_load(path: &Path, stream_index: usize) -> Result<Self, MediaError> {
        let never = AtomicBool::new(false);
        Self::build_or_load_cancellable(path, stream_index, &never)
    }

    pub fn build_or_load_cancellable(
        path: &Path,
        stream_index: usize,
        cancel: &AtomicBool,
    ) -> Result<Self, MediaError> {
        if cancel.load(Ordering::Acquire) {
            return Err(MediaError::Cancelled);
        }
        let cache_name = format!("pts_v4_{stream_index}.bin");
        if let Some(cache_path) = cache_file_for(path, &cache_name)
            && let Ok(raw) = std::fs::read(&cache_path)
            && let Some(idx) = Self::from_binary(&raw, stream_index)
        {
            return Ok(idx);
        }

        let idx = Self::build_cancellable(path, stream_index, cancel)?;
        if let Some(cache_path) = cache_file_for(path, &cache_name) {
            let _ = atomic_write_bytes(&cache_path, &idx.to_binary());
        }
        Ok(idx)
    }

    pub fn build(path: &Path, stream_index: usize) -> Result<Self, MediaError> {
        let never = AtomicBool::new(false);
        Self::build_cancellable(path, stream_index, &never)
    }

    pub fn build_cancellable(
        path: &Path,
        stream_index: usize,
        cancel: &AtomicBool,
    ) -> Result<Self, MediaError> {
        if cancel.load(Ordering::Acquire) {
            return Err(MediaError::Cancelled);
        }
        crate::init();
        let mut ictx = format::input(path)?;
        let already_normalized = ictx.metadata().get("kadr_pts_normalized") == Some("1");
        let container_origin = crate::ts::resolve_container_origin(path, &ictx, stream_index);
        let tb = ictx
            .stream(stream_index)
            .ok_or(MediaError::InvalidStream(stream_index))?
            .time_base();
        discard_other_streams(&mut ictx, stream_index);

        let mut entries = Vec::new();
        let mut seen: u64 = 0;
        let mut pkt = ffmpeg_next::Packet::empty();
        while crate::read_packet(&mut ictx, &mut pkt).is_ok() {
            seen = seen.wrapping_add(1);
            if seen.is_multiple_of(256) && cancel.load(Ordering::Acquire) {
                return Err(MediaError::Cancelled);
            }
            if pkt.stream() != stream_index {
                continue;
            }
            let Some(raw_pts) = pkt.pts().or_else(|| pkt.dts()) else {
                continue;
            };
            let pts = ff_ts_to_time(raw_pts, tb);
            entries.push(PtsEntry {
                pts,
                is_keyframe: pkt.is_key(),
            });
        }
        entries.sort_by_key(|e| e.pts);

        let first_pts = entries.first().map(|e| e.pts).unwrap_or(Time::ZERO);
        let pts_offset = if already_normalized {
            Time::ZERO
        } else {
            container_origin.min(first_pts)
        };
        if pts_offset != Time::ZERO {
            for e in &mut entries {
                e.pts = Time(e.pts.0.saturating_sub(pts_offset.0).max(0));
            }
        }

        let is_vfr = if entries.len() >= 3 {
            let mut min_delta = i64::MAX;
            let mut max_delta = i64::MIN;
            for w in entries.windows(2) {
                let d = w[1].pts.0.saturating_sub(w[0].pts.0).max(0);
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
            pts_offset,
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

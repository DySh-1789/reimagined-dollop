use crate::probe::MediaError;
use crate::ts::ff_ts_to_time;
use ffmpeg_next::format;
use kadr_core::Time;
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom, Write};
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

fn build_keyframe_index(entries: &[PtsEntry]) -> Vec<usize> {
    entries
        .iter()
        .enumerate()
        .filter_map(|(idx, e)| e.is_keyframe.then_some(idx))
        .collect()
}

fn detect_vfr(entries: &[PtsEntry]) -> bool {
    if entries.len() < 3 {
        return false;
    }
    const MAX_SAMPLES: usize = 4096;
    let pair_count = entries.len() - 1;
    let step = pair_count.div_ceil(MAX_SAMPLES).max(1);
    let mut deltas = Vec::with_capacity(pair_count.min(MAX_SAMPLES));
    for i in (0..pair_count).step_by(step) {
        let d = entries[i + 1].pts.0.saturating_sub(entries[i].pts.0).max(0);
        if d > 0 {
            deltas.push(d);
        }
    }
    if deltas.is_empty() {
        return false;
    }
    deltas.sort_unstable();
    let median = deltas[deltas.len() / 2];
    let tol = (median / 10).max(1_000) as i128;
    let median_128 = median as i128;

    let mut dropped_outliers = 0usize;
    let mut non_multiple_outliers = 0usize;
    for &d in &deltas {
        let d_128 = d as i128;
        if (d_128 - median_128).abs() <= tol {
            continue;
        }
        let multiple = (d_128 + median_128 / 2) / median_128;
        if multiple >= 2 && (d_128 - multiple * median_128).abs() <= tol {
            dropped_outliers += 1;
        } else {
            non_multiple_outliers += 1;
        }
    }

    // Allow up to 2% isolated dropped-frame outliers (integer multiples of nominal frame step)
    // before flagging the stream as VFR.
    non_multiple_outliers > 0 || dropped_outliers * 50 > deltas.len()
}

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
    /// Derived indices into `entries` where `is_keyframe == true`. Not serialized into the binary
    /// cache format so existing `KPTS` v2 files remain compatible.
    #[serde(skip)]
    keyframes: Vec<usize>,
}

impl PtsIndex {
    pub fn try_to_binary(&self) -> Option<Vec<u8>> {
        let stream_index = u32::try_from(self.stream_index).ok()?;
        let entry_count = u32::try_from(self.entries.len()).ok()?;
        let payload_len = self.entries.len().checked_mul(PTS_ENTRY_LEN)?;
        let total_len = PTS_HEADER_LEN.checked_add(payload_len)?;
        let mut out = Vec::with_capacity(total_len);
        out.extend_from_slice(PTS_CACHE_MAGIC);
        out.extend_from_slice(&PTS_CACHE_VERSION.to_le_bytes());
        out.extend_from_slice(&stream_index.to_le_bytes());
        out.push(u8::from(self.is_vfr));
        out.extend_from_slice(&[0u8; 3]);
        out.extend_from_slice(&entry_count.to_le_bytes());
        out.extend_from_slice(&self.pts_offset.0.to_le_bytes());
        for e in &self.entries {
            out.extend_from_slice(&e.pts.0.to_le_bytes());
            out.push(u8::from(e.is_keyframe));
        }
        Some(out)
    }

    pub fn to_binary(&self) -> Vec<u8> {
        self.try_to_binary().unwrap_or_default()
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
        let mut keyframes = Vec::new();
        let mut pos = PTS_HEADER_LEN;
        let mut prev_pts: Option<i64> = None;
        for idx in 0..count {
            let pts = i64::from_le_bytes(bytes[pos..pos + 8].try_into().ok()?);
            if let Some(prev) = prev_pts
                && pts < prev
            {
                return None;
            }
            prev_pts = Some(pts);
            let is_keyframe = bytes[pos + 8] != 0;
            if is_keyframe {
                keyframes.push(idx);
            }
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
            keyframes,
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
        if let Some(cache_path) = cache_file_for(path, &cache_name)
            && let Some(bytes) = idx.try_to_binary()
        {
            let _ = atomic_write_bytes(&cache_path, &bytes);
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

        let is_vfr = detect_vfr(&entries);
        let keyframes = build_keyframe_index(&entries);

        Ok(Self {
            stream_index,
            entries,
            is_vfr,
            pts_offset,
            keyframes,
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

    /// Returns the last keyframe entry at or before `pts` via `O(log K)` binary search.
    pub fn keyframe_before(&self, pts: Time) -> Option<&PtsEntry> {
        let kf_pos = self
            .keyframes
            .partition_point(|&entry_idx| self.entries[entry_idx].pts <= pts);
        if kf_pos == 0 {
            None
        } else {
            Some(&self.entries[self.keyframes[kf_pos - 1]])
        }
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

fn hash_content_fingerprint(path: &Path) -> std::io::Result<u64> {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FINGERPRINT_CHUNK: usize = 64 * 1024;
    let mut file = std::fs::File::open(path)?;
    let file_len = file.metadata()?.len();
    let mut h = FNV_OFFSET;
    fnv1a_update(&mut h, b"kfp1");
    fnv1a_update(&mut h, &file_len.to_le_bytes());

    let head_len = file_len.min(FINGERPRINT_CHUNK as u64) as usize;
    let mut buf = vec![0u8; head_len];
    if head_len > 0 {
        file.read_exact(&mut buf)?;
        fnv1a_update(&mut h, &[0x01]);
        fnv1a_update(&mut h, &buf);
    }
    if file_len > (FINGERPRINT_CHUNK as u64) * 2 {
        let mid_offset = (file_len / 2).saturating_sub(FINGERPRINT_CHUNK as u64 / 2);
        file.seek(SeekFrom::Start(mid_offset))?;
        file.read_exact(&mut buf)?;
        fnv1a_update(&mut h, &[0x03]);
        fnv1a_update(&mut h, &buf);
    }
    if file_len > FINGERPRINT_CHUNK as u64 {
        let tail_offset = file_len - FINGERPRINT_CHUNK as u64;
        file.seek(SeekFrom::Start(tail_offset))?;
        file.read_exact(&mut buf)?;
        fnv1a_update(&mut h, &[0x02]);
        fnv1a_update(&mut h, &buf);
    }
    Ok(h)
}

pub fn media_cache_key(path: &Path) -> Option<String> {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    let meta = std::fs::metadata(path).ok()?;
    let file_len = meta.len();
    if meta.is_file()
        && let Ok(h) = hash_content_fingerprint(path)
    {
        return Some(format!("{h:016x}"));
    }
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut h = FNV_OFFSET;
    fnv1a_update(&mut h, abs.to_string_lossy().as_bytes());
    fnv1a_update(&mut h, &[0xff]);
    fnv1a_update(&mut h, &file_len.to_le_bytes());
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

#[cfg(test)]
mod tests {
    use super::*;

    fn make_index(entries: Vec<PtsEntry>) -> PtsIndex {
        let is_vfr = detect_vfr(&entries);
        let keyframes = build_keyframe_index(&entries);
        PtsIndex {
            stream_index: 0,
            entries,
            is_vfr,
            pts_offset: Time::ZERO,
            keyframes,
        }
    }

    #[test]
    fn keyframe_before_binary_search_edge_cases() {
        let empty = make_index(Vec::new());
        assert_eq!(empty.keyframe_before(Time(0)), None);

        let entries = vec![
            PtsEntry {
                pts: Time(100),
                is_keyframe: false,
            },
            PtsEntry {
                pts: Time(200),
                is_keyframe: true,
            },
            PtsEntry {
                pts: Time(300),
                is_keyframe: false,
            },
            PtsEntry {
                pts: Time(400),
                is_keyframe: false,
            },
            PtsEntry {
                pts: Time(500),
                is_keyframe: true,
            },
            PtsEntry {
                pts: Time(600),
                is_keyframe: false,
            },
        ];
        let idx = make_index(entries);

        // Before first keyframe
        assert_eq!(idx.keyframe_before(Time(0)), None);
        assert_eq!(idx.keyframe_before(Time(150)), None);
        // Exact matches
        assert_eq!(
            idx.keyframe_before(Time(200)).map(|e| e.pts),
            Some(Time(200))
        );
        assert_eq!(
            idx.keyframe_before(Time(500)).map(|e| e.pts),
            Some(Time(500))
        );
        // Between keyframes
        assert_eq!(
            idx.keyframe_before(Time(350)).map(|e| e.pts),
            Some(Time(200))
        );
        assert_eq!(
            idx.keyframe_before(Time(499)).map(|e| e.pts),
            Some(Time(200))
        );
        // After last keyframe
        assert_eq!(
            idx.keyframe_before(Time(900)).map(|e| e.pts),
            Some(Time(500))
        );

        // Binary round-trip preserves derived keyframes index
        let decoded = PtsIndex::from_binary(&idx.to_binary(), 0).expect("valid binary");
        assert_eq!(decoded.keyframes, vec![1, 4]);
        assert_eq!(
            decoded.keyframe_before(Time(450)).map(|e| e.pts),
            Some(Time(200))
        );
    }

    #[test]
    fn detect_vfr_tolerates_single_dropped_frame_in_cfr() {
        let step = 23_520_000_i64; // 30 fps in kadr Time ticks
        let mut pts = 0_i64;
        let mut entries = Vec::with_capacity(100);
        for i in 0..100 {
            entries.push(PtsEntry {
                pts: Time(pts),
                is_keyframe: i % 30 == 0,
            });
            // Single isolated dropped frame (2x nominal step) = ~1% outlier
            pts += if i == 42 { step * 2 } else { step };
        }
        assert!(
            !detect_vfr(&entries),
            "single dropped frame must remain CFR"
        );

        // Many irregular frame steps must still be flagged as VFR
        let mut vfr_pts = 0_i64;
        let mut vfr_entries = Vec::with_capacity(100);
        for i in 0..100 {
            vfr_entries.push(PtsEntry {
                pts: Time(vfr_pts),
                is_keyframe: i % 30 == 0,
            });
            vfr_pts += if i % 2 == 0 { step } else { step * 3 / 2 };
        }
        assert!(
            detect_vfr(&vfr_entries),
            "irregular deltas must be flagged VFR"
        );
    }
}

use kadr_core::{MediaId, Time, VideoFrame};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;

pub const DEFAULT_CACHE_MAX_BYTES: usize = 1024 * 1024 * 1024; // 1 GiB

pub struct FrameCache {
    by_media: HashMap<MediaId, BTreeMap<i64, Arc<VideoFrame>>>,
    lru: VecDeque<(MediaId, i64, usize)>,
    total_bytes: usize,
    max_bytes: usize,
}

impl Default for FrameCache {
    fn default() -> Self {
        Self::new(DEFAULT_CACHE_MAX_BYTES)
    }
}

impl FrameCache {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            by_media: HashMap::new(),
            lru: VecDeque::new(),
            total_bytes: 0,
            max_bytes: max_bytes.max(1024 * 1024),
        }
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn insert(&mut self, media_id: MediaId, frame: Arc<VideoFrame>) {
        let pts_ticks = frame.pts.0;
        let bytes = frame.byte_len();
        let map = self.by_media.entry(media_id).or_default();
        if let Some(old) = map.insert(pts_ticks, Arc::clone(&frame)) {
            self.total_bytes = self.total_bytes.saturating_sub(old.byte_len());
        }
        self.total_bytes += bytes;
        self.lru.push_back((media_id, pts_ticks, bytes));

        while self.total_bytes > self.max_bytes {
            let Some((ev_id, ev_pts, _)) = self.lru.pop_front() else {
                break;
            };
            if let Some(m) = self.by_media.get_mut(&ev_id)
                && let Some(removed) = m.remove(&ev_pts)
            {
                self.total_bytes = self.total_bytes.saturating_sub(removed.byte_len());
            }
        }
    }

    /// Returns the cached frame with the largest `pts <= t` for `media_id`.
    pub fn get_at(&self, media_id: MediaId, t: Time) -> Option<Arc<VideoFrame>> {
        let map = self.by_media.get(&media_id)?;
        map.range(..=t.0).next_back().map(|(_, f)| Arc::clone(f))
    }

    /// Returns an exact or near-exact cached frame matching `target_pts` within `tol`.
    pub fn get_matching(
        &self,
        media_id: MediaId,
        target_pts: Time,
        tol: Time,
    ) -> Option<Arc<VideoFrame>> {
        let f = self.get_at(media_id, target_pts)?;
        if (target_pts.0 - f.pts.0).abs() <= tol.0 {
            Some(f)
        } else {
            None
        }
    }

    pub fn clear(&mut self) {
        self.by_media.clear();
        self.lru.clear();
        self.total_bytes = 0;
    }
}

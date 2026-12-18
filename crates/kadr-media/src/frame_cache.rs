use kadr_core::{MediaId, Time, VideoFrame};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

pub const DEFAULT_CACHE_MAX_BYTES: usize = 256 * 1024 * 1024; // 256 MiB

pub struct FrameCache {
    by_media: HashMap<MediaId, BTreeMap<i64, (Arc<VideoFrame>, u64)>>,
    lru: VecDeque<(MediaId, i64, u64)>,
    next_gen: u64,
    epoch: u64,
    write_gen: Arc<AtomicU64>,
    entry_count: usize,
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
            next_gen: 0,
            epoch: 0,
            write_gen: Arc::new(AtomicU64::new(0)),
            entry_count: 0,
            total_bytes: 0,
            max_bytes: max_bytes.max(1024 * 1024),
        }
    }

    /// Current cache epoch. Workers capture this on spawn and call [`Self::insert_if_epoch`]
    /// so stale workers in flight cannot pollute the cache after a proxy/HW switch or export flush.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Bumps the cache epoch without clearing existing entries.
    pub fn bump_epoch(&mut self) -> u64 {
        self.epoch = self.epoch.wrapping_add(1);
        self.epoch
    }

    /// Lock-free generation counter bumped whenever frames are inserted, evicted by media, or cleared.
    pub fn write_gen(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.write_gen)
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub fn set_max_bytes(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes.max(1024 * 1024);
        self.evict_to_budget();
        self.compact_lru_if_needed();
    }

    /// Returns current cache memory usage as `(used_bytes, max_bytes)`.
    pub fn utilization(&self) -> (usize, usize) {
        (self.total_bytes, self.max_bytes)
    }

    /// Evicts entries over budget, compacts stale LRU records, and releases excess
    /// container capacity in `by_media` and `lru` when empty or over-allocated.
    pub fn shrink_idle(&mut self) {
        self.evict_to_budget();
        self.lru.retain(|(id, pts, g)| {
            self.by_media
                .get(id)
                .and_then(|m| m.get(pts))
                .is_some_and(|(_, cur_g)| *cur_g == *g)
        });
        if self.by_media.is_empty()
            || self.by_media.capacity() > self.by_media.len().saturating_mul(2).max(8)
        {
            self.by_media.shrink_to_fit();
        }
        if self.lru.is_empty() || self.lru.capacity() > self.lru.len().saturating_mul(2).max(64) {
            self.lru.shrink_to_fit();
        }
    }

    fn evict_to_budget(&mut self) {
        while self.total_bytes > self.max_bytes && self.entry_count > 0 {
            let Some((ev_id, ev_pts, ev_gen)) = self.lru.pop_front() else {
                break;
            };
            let mut empty = false;
            if let Some(m) = self.by_media.get_mut(&ev_id)
                && m.get(&ev_pts).is_some_and(|(_, g)| *g == ev_gen)
                && let Some((removed, _)) = m.remove(&ev_pts)
            {
                self.total_bytes = self.total_bytes.saturating_sub(removed.byte_len());
                self.entry_count = self.entry_count.saturating_sub(1);
                empty = m.is_empty();
            }
            if empty {
                self.by_media.remove(&ev_id);
            }
        }
    }

    pub fn insert(&mut self, media_id: MediaId, frame: Arc<VideoFrame>) {
        let pts_ticks = frame.pts.0;
        let bytes = frame.byte_len();
        self.next_gen = self.next_gen.wrapping_add(1);
        let entry_gen = self.next_gen;

        let map = self.by_media.entry(media_id).or_default();
        if let Some((old, _)) = map.insert(pts_ticks, (Arc::clone(&frame), entry_gen)) {
            self.total_bytes = self.total_bytes.saturating_sub(old.byte_len());
        } else {
            self.entry_count += 1;
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.lru.push_back((media_id, pts_ticks, entry_gen));
        self.write_gen.fetch_add(1, Ordering::Release);

        self.evict_to_budget();
        self.compact_lru_if_needed();
    }

    /// Inserts `frame` only if the cache is still on `expected_epoch`. Returns `true` if inserted.
    pub fn insert_if_epoch(
        &mut self,
        expected_epoch: u64,
        media_id: MediaId,
        frame: Arc<VideoFrame>,
    ) -> bool {
        if self.epoch != expected_epoch {
            return false;
        }
        self.insert(media_id, frame);
        true
    }

    /// Returns the cached frame with the largest `pts <= t` for `media_id` and refreshes LRU order.
    pub fn get_at(&mut self, media_id: MediaId, t: Time) -> Option<Arc<VideoFrame>> {
        let (pts_key, frame, already_mru) = {
            let map = self.by_media.get_mut(&media_id)?;
            let (&pts_key, entry) = map.range_mut(..=t.0).next_back()?;
            let is_mru = self
                .lru
                .back()
                .is_some_and(|&(id, p, g)| id == media_id && p == pts_key && g == entry.1);
            if !is_mru {
                self.next_gen = self.next_gen.wrapping_add(1);
                entry.1 = self.next_gen;
            }
            (pts_key, Arc::clone(&entry.0), is_mru)
        };
        if !already_mru {
            self.lru.push_back((media_id, pts_key, self.next_gen));
            self.compact_lru_if_needed();
        }
        Some(frame)
    }

    /// Returns an exact or near-exact cached frame matching `target_pts` within `tol`
    /// (checking both left and right neighbors to handle +/-1 tick rounding differences).
    pub fn get_matching(
        &mut self,
        media_id: MediaId,
        target_pts: Time,
        tol: Time,
    ) -> Option<Arc<VideoFrame>> {
        let match_pts = {
            let map = self.by_media.get(&media_id)?;
            let left = map
                .range(..=target_pts.0)
                .next_back()
                .map(|(&k, _)| (k, target_pts.0.abs_diff(k)));
            let right = map
                .range(target_pts.0..)
                .next()
                .map(|(&k, _)| (k, k.abs_diff(target_pts.0)));
            let best = match (left, right) {
                (Some(l), Some(r)) => Some(if l.1 <= r.1 { l } else { r }),
                (Some(l), None) => Some(l),
                (None, Some(r)) => Some(r),
                (None, None) => None,
            }?;
            if best.1 <= tol.0.unsigned_abs() {
                best.0
            } else {
                return None;
            }
        };
        self.get_at(media_id, Time(match_pts))
    }

    /// Evicts all cached frames for a single `media_id` without disturbing other cached assets.
    pub fn evict_media(&mut self, media_id: MediaId) {
        if let Some(map) = self.by_media.remove(&media_id) {
            for (frame, _) in map.values() {
                self.total_bytes = self.total_bytes.saturating_sub(frame.byte_len());
            }
            self.entry_count = self.entry_count.saturating_sub(map.len());
            self.lru.retain(|(id, _, _)| *id != media_id);
            self.write_gen.fetch_add(1, Ordering::Release);
        }
    }

    pub fn retain_media(&mut self, active: &HashSet<MediaId>) {
        let before = self.entry_count;
        self.by_media.retain(|id, map| {
            if active.contains(id) {
                true
            } else {
                for (frame, _) in map.values() {
                    self.total_bytes = self.total_bytes.saturating_sub(frame.byte_len());
                }
                self.entry_count = self.entry_count.saturating_sub(map.len());
                false
            }
        });
        self.lru.retain(|(id, _, _)| active.contains(id));
        if self.entry_count != before {
            self.write_gen.fetch_add(1, Ordering::Release);
        }
    }

    pub fn clear(&mut self) {
        self.by_media.clear();
        self.by_media.shrink_to_fit();
        self.lru.clear();
        self.lru.shrink_to_fit();
        self.entry_count = 0;
        self.total_bytes = 0;
        self.next_gen = 0;
        self.write_gen.fetch_add(1, Ordering::Release);
    }

    /// Clears all frames and advances the cache epoch so in-flight evicted workers cannot insert
    /// stale frames.
    pub fn clear_and_bump_epoch(&mut self) -> u64 {
        self.clear();
        self.bump_epoch()
    }

    fn compact_lru_if_needed(&mut self) {
        if self.lru.len() > self.entry_count.saturating_mul(4) + 64 {
            self.lru.retain(|(id, pts, g)| {
                self.by_media
                    .get(id)
                    .and_then(|m| m.get(pts))
                    .is_some_and(|(_, cur_g)| *cur_g == *g)
            });
        }
    }
}

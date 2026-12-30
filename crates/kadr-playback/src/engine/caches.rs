use kadr_core::{MediaId, Project, VideoFrame};
use parking_lot::{Condvar, Mutex, RwLock};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

fn video_frame_bytes(vf: &VideoFrame) -> usize {
    vf.planes.iter().map(|p| p.data.len()).sum()
}

pub(crate) struct ImageCache {
    entries: HashMap<MediaId, (Arc<VideoFrame>, usize, u64)>,
    total_bytes: usize,
    max_bytes: usize,
    tick: u64,
    write_gen: Arc<AtomicU64>,
}

impl ImageCache {
    pub(super) fn new(max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            total_bytes: 0,
            max_bytes: max_bytes.max(1024 * 1024),
            tick: 0,
            write_gen: Arc::new(AtomicU64::new(0)),
        }
    }

    pub(super) fn write_gen(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.write_gen)
    }

    pub(super) fn set_max_bytes(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes.max(1024 * 1024);
        self.evict_to_budget();
    }

    fn evict_to_budget(&mut self) {
        while self.total_bytes > self.max_bytes && !self.entries.is_empty() {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, (_, _, last))| *last)
                .map(|(k, _)| *k);
            let Some(k) = oldest else {
                break;
            };
            if let Some((_, b, _)) = self.entries.remove(&k) {
                self.total_bytes = self.total_bytes.saturating_sub(b);
            }
        }
    }

    pub(super) fn contains_key(&self, id: &MediaId) -> bool {
        self.entries.contains_key(id)
    }

    pub(super) fn get(&mut self, id: &MediaId) -> Option<Arc<VideoFrame>> {
        self.tick = self.tick.wrapping_add(1);
        let t = self.tick;
        let entry = self.entries.get_mut(id)?;
        entry.2 = t;
        Some(Arc::clone(&entry.0))
    }

    pub(crate) fn insert(&mut self, id: MediaId, frame: Arc<VideoFrame>) {
        let bytes = video_frame_bytes(&frame);
        if let Some((_, old_bytes, _)) = self.entries.remove(&id) {
            self.total_bytes = self.total_bytes.saturating_sub(old_bytes);
        }
        self.tick = self.tick.wrapping_add(1);
        self.entries.insert(id, (frame, bytes, self.tick));
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.write_gen.fetch_add(1, Ordering::Release);
        self.evict_to_budget();
    }

    pub(super) fn retain<F>(&mut self, mut keep: F)
    where
        F: FnMut(&MediaId) -> bool,
    {
        let before = self.entries.len();
        self.entries.retain(|id, (_, b, _)| {
            let k = keep(id);
            if !k {
                self.total_bytes = self.total_bytes.saturating_sub(*b);
            }
            k
        });
        if self.entries.len() != before {
            self.write_gen.fetch_add(1, Ordering::Release);
        }
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
        self.write_gen.fetch_add(1, Ordering::Release);
    }

    pub(super) fn total_bytes(&self) -> usize {
        self.total_bytes
    }
}

struct AudioChunkEntry {
    pcm: Arc<Vec<i16>>,
    bytes: usize,
    last_used: u64,
}

pub(crate) struct AudioChunkCache {
    entries: HashMap<(MediaId, u64), AudioChunkEntry>,
    total_bytes: usize,
    max_bytes: usize,
    tick: u64,
}

impl AudioChunkCache {
    pub(super) fn new(max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            total_bytes: 0,
            max_bytes: max_bytes.max(1024 * 1024),
            tick: 0,
        }
    }

    pub(super) fn set_max_bytes(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes.max(1024 * 1024);
        self.evict_to_budget();
    }

    fn evict_to_budget(&mut self) {
        while self.total_bytes > self.max_bytes && !self.entries.is_empty() {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| *k);
            let Some(k) = oldest else {
                break;
            };
            if let Some(removed) = self.entries.remove(&k) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            }
        }
    }

    pub(crate) fn contains(&self, key: (MediaId, u64)) -> bool {
        self.entries.contains_key(&key)
    }

    pub(crate) fn get(&mut self, key: (MediaId, u64)) -> Option<Arc<Vec<i16>>> {
        self.tick = self.tick.wrapping_add(1);
        let t = self.tick;
        let entry = self.entries.get_mut(&key)?;
        entry.last_used = t;
        Some(Arc::clone(&entry.pcm))
    }

    pub(crate) fn insert(&mut self, key: (MediaId, u64), pcm: Arc<Vec<i16>>) {
        let bytes = pcm.len() * std::mem::size_of::<i16>();
        if let Some(old) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
        }
        self.tick = self.tick.wrapping_add(1);
        self.entries.insert(
            key,
            AudioChunkEntry {
                pcm,
                bytes,
                last_used: self.tick,
            },
        );
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.evict_to_budget();
    }

    pub(super) fn retain_media(&mut self, keep: &HashSet<MediaId>) {
        self.entries.retain(|(id, _), e| {
            let k = keep.contains(id);
            if !k {
                self.total_bytes = self.total_bytes.saturating_sub(e.bytes);
            }
            k
        });
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
    }

    pub(super) fn total_bytes(&self) -> usize {
        self.total_bytes
    }
}

pub(crate) struct AudioChunkReq {
    pub(crate) media_id: MediaId,
    pub(crate) path: PathBuf,
    pub(crate) stream_index: usize,
    pub(crate) chunk_idx: u64,
    pub(crate) epoch: u64,
}

const MAX_AUDIO_DEC_PENDING: usize = 32;

#[derive(Default)]
pub(crate) struct AudioDecQueueState {
    /// Kept sorted nearest-first relative to `target_chunk` so `pop_front()` always
    /// decodes the chunk closest to the latest playhead first.
    pub(crate) pending: VecDeque<AudioChunkReq>,
    pub(crate) in_flight: HashMap<(MediaId, u64), u64>,
    pub(crate) retain_media: Option<HashSet<MediaId>>,
    pub(crate) clear_all: bool,
    pub(crate) quit: bool,
    target_chunk: Option<u64>,
    latest_epoch: u64,
}

pub(crate) struct AudioDecQueue {
    pub(crate) state: Mutex<AudioDecQueueState>,
    pub(crate) cv: Condvar,
}

impl AudioDecQueue {
    pub(super) fn new() -> Self {
        Self {
            state: Mutex::new(AudioDecQueueState::default()),
            cv: Condvar::new(),
        }
    }

    pub(crate) fn enqueue_many(&self, reqs: Vec<AudioChunkReq>) {
        if reqs.is_empty() {
            return;
        }
        let mut st = self.state.lock();
        let max_epoch = reqs.iter().map(|r| r.epoch).max().unwrap_or(0);
        if max_epoch > st.latest_epoch {
            st.latest_epoch = max_epoch;
            st.pending.retain(|r| r.epoch >= max_epoch);
            st.in_flight.retain(|_, e| *e >= max_epoch);
        }

        let target = reqs
            .iter()
            .filter(|r| r.epoch == st.latest_epoch)
            .map(|r| r.chunk_idx)
            .min();

        let mut added = false;
        for req in reqs {
            if req.epoch < st.latest_epoch {
                continue;
            }
            let key = (req.media_id, req.chunk_idx);
            if st.in_flight.get(&key).copied() == Some(req.epoch) {
                continue;
            }
            st.in_flight.insert(key, req.epoch);
            st.pending.push_back(req);
            added = true;
        }

        let target_changed = target.is_some() && target != st.target_chunk;
        if let Some(t) = target {
            st.target_chunk = Some(t);
        }

        if added || target_changed {
            if let Some(t) = st.target_chunk {
                st.pending
                    .make_contiguous()
                    .sort_by_key(|r| (r.chunk_idx.abs_diff(t), r.chunk_idx));
            }
            // Evict farthest chunks from the back so newly requested near-playhead chunks stay queued.
            while st.pending.len() > MAX_AUDIO_DEC_PENDING {
                let Some(evicted) = st.pending.pop_back() else {
                    break;
                };
                let ev_key = (evicted.media_id, evicted.chunk_idx);
                if st.in_flight.get(&ev_key).copied() == Some(evicted.epoch) {
                    st.in_flight.remove(&ev_key);
                }
            }
        }

        if added {
            self.cv.notify_one();
        }
    }

    pub(super) fn retain_media(&self, keep: HashSet<MediaId>) {
        let mut st = self.state.lock();
        st.pending.retain(|r| keep.contains(&r.media_id));
        st.in_flight.retain(|(id, _), _| keep.contains(id));
        st.retain_media = Some(keep);
        self.cv.notify_one();
    }

    pub(super) fn clear_all(&self) {
        let mut st = self.state.lock();
        st.pending.clear();
        st.in_flight.clear();
        st.target_chunk = None;
        st.clear_all = true;
        self.cv.notify_one();
    }

    pub(super) fn quit(&self) {
        let mut st = self.state.lock();
        st.quit = true;
        self.cv.notify_all();
    }
}

pub(crate) struct ImageLoadReq {
    pub(crate) media_id: MediaId,
    pub(crate) path: PathBuf,
    pub(crate) max_w: u32,
    pub(crate) max_h: u32,
    pub(crate) epoch: u64,
}

#[repr(align(64))]
pub(crate) struct CachePadded<T>(pub(crate) T);

impl<T> CachePadded<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self(value)
    }
}

impl<T> std::ops::Deref for CachePadded<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

pub(crate) struct AudioSharedState {
    pub(crate) project: Arc<RwLock<Arc<Project>>>,
    /// Bounded LRU of 2-second stereo `i16` chunks decoded lazily on demand.
    pub(crate) audio_chunks: Arc<Mutex<AudioChunkCache>>,
    pub(crate) audio_dec_queue: Arc<AudioDecQueue>,
    /// Active audio media IDs around the playhead that must not be evicted by `kadr-audio-dec`.
    pub(crate) protected_audio: RwLock<HashSet<MediaId>>,
    /// Media IDs whose audio failed to open/decode, preventing per-tick re-enqueueing.
    pub(crate) failed_audio: RwLock<HashSet<MediaId>>,
    /// Epoch bumped by `release_caches_for_export` so in-flight background decodes do not
    /// repopulate cleared caches during export.
    pub(crate) cache_epoch: Arc<AtomicU64>,
    /// Lock-free flush barrier `(seek_gen, ack_gen)` shared with `CpalSink` so `kadr-audio-feed`
    /// never pushes new audio into the ring buffer while the RT callback is still draining old samples.
    pub(crate) flush_gate: Option<(Arc<AtomicU64>, Arc<AtomicU64>)>,
    /// Optional flag shared with `CpalSink` so a flush-gate timeout in `kadr-audio-feed`
    /// marks the stream failed and switches `played_samples()` to the fallback clock.
    pub(crate) stream_failed: Option<Arc<AtomicBool>>,
    pub(crate) feed_sample: CachePadded<AtomicU64>,
    pub(crate) playing_unity: AtomicBool,
    pub(crate) preview_muted: AtomicBool,
    pub(crate) quit: AtomicBool,
    /// Condvar pair so `kadr-audio-feed` sleeps with 0% CPU while paused instead of polling.
    pub(crate) feed_lock: Mutex<()>,
    pub(crate) feed_cv: Condvar,
    pub(crate) sample_rate: u32,
    pub(crate) chunk_frames: usize,
    pub(crate) max_audio_decoders: AtomicUsize,
    /// Bumped whenever seek/scrub/shuttle resets audio position.
    pub(crate) reset_generation: CachePadded<AtomicU32>,
}

impl AudioSharedState {
    pub(super) fn notify_feed(&self) {
        let _g = self.feed_lock.lock();
        self.feed_cv.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(media_id: MediaId, chunk_idx: u64, epoch: u64) -> AudioChunkReq {
        AudioChunkReq {
            media_id,
            path: PathBuf::new(),
            stream_index: 0,
            chunk_idx,
            epoch,
        }
    }

    #[test]
    fn audio_dec_queue_orders_nearest_first() {
        let q = AudioDecQueue::new();
        let id = MediaId::new();
        q.enqueue_many(vec![
            req(id, 0, 1),
            req(id, 1, 1),
            req(id, 2, 1),
            req(id, 3, 1),
        ]);
        // Jump to chunk 10; chunks 10 and 11 must move ahead of old chunks 0..=3.
        q.enqueue_many(vec![req(id, 10, 1), req(id, 11, 1)]);

        let st = q.state.lock();
        let order: Vec<u64> = st.pending.iter().map(|r| r.chunk_idx).collect();
        assert_eq!(order, vec![10, 11, 3, 2, 1, 0]);
    }

    #[test]
    fn audio_dec_queue_purges_stale_epoch_on_bump() {
        let q = AudioDecQueue::new();
        let id = MediaId::new();
        q.enqueue_many(vec![req(id, 5, 1), req(id, 6, 1)]);
        q.enqueue_many(vec![req(id, 20, 2)]);
        // Late stale-epoch push must be ignored.
        q.enqueue_many(vec![req(id, 21, 1)]);

        let st = q.state.lock();
        assert_eq!(st.pending.len(), 1);
        assert_eq!(st.pending[0].chunk_idx, 20);
        assert_eq!(st.pending[0].epoch, 2);
        assert_eq!(st.in_flight.len(), 1);
    }

    #[test]
    fn audio_dec_queue_evicts_farthest_chunks_when_full() {
        let q = AudioDecQueue::new();
        let id = MediaId::new();
        let batch: Vec<AudioChunkReq> = (0..(MAX_AUDIO_DEC_PENDING as u64))
            .map(|i| req(id, i, 1))
            .collect();
        q.enqueue_many(batch);
        q.enqueue_many(vec![req(id, 500, 1)]);

        let st = q.state.lock();
        assert_eq!(st.pending.len(), MAX_AUDIO_DEC_PENDING);
        assert_eq!(st.pending.front().map(|r| r.chunk_idx), Some(500));
        // Chunk 0 is farthest from 500 and must have been evicted.
        assert!(!st.in_flight.contains_key(&(id, 0)));
    }
}

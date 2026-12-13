use kadr_audio::{AudioSink, CpalSink, NullSink, render_timeline_audio_block_streaming};
use kadr_core::{
    ActiveVideoSource, MediaId, MemoryBudget, Project, Time, Transform, TransitionKind, VideoFrame,
};
use kadr_media::{
    FrameCache, PtsIndex, RepaintCallback, StreamingAudioDecoder, VideoDecoderWorker,
    load_image_frame_capped,
};
use kadr_render::{LayerClipInput, RenderLayer};
use parking_lot::{Condvar, Mutex, RwLock};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const IDLE_WORKER_EVICT_SECS: u64 = 15;
const AUDIO_CHUNK_SECS: u64 = 2;

fn video_frame_bytes(vf: &VideoFrame) -> usize {
    vf.planes.iter().map(|p| p.data.len()).sum()
}

struct ImageCache {
    entries: HashMap<MediaId, (Arc<VideoFrame>, usize, u64)>,
    total_bytes: usize,
    max_bytes: usize,
    tick: u64,
}

impl ImageCache {
    fn new(max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            total_bytes: 0,
            max_bytes: max_bytes.max(1024 * 1024),
            tick: 0,
        }
    }

    fn set_max_bytes(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes.max(1024 * 1024);
        self.evict_to_budget();
    }

    fn evict_to_budget(&mut self) {
        while self.total_bytes > self.max_bytes && self.entries.len() > 1 {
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

    fn contains_key(&self, id: &MediaId) -> bool {
        self.entries.contains_key(id)
    }

    fn get(&mut self, id: &MediaId) -> Option<Arc<VideoFrame>> {
        self.tick = self.tick.wrapping_add(1);
        let t = self.tick;
        let entry = self.entries.get_mut(id)?;
        entry.2 = t;
        Some(Arc::clone(&entry.0))
    }

    fn insert(&mut self, id: MediaId, frame: Arc<VideoFrame>) {
        let bytes = video_frame_bytes(&frame);
        if let Some((_, old_bytes, _)) = self.entries.remove(&id) {
            self.total_bytes = self.total_bytes.saturating_sub(old_bytes);
        }
        self.tick = self.tick.wrapping_add(1);
        self.entries.insert(id, (frame, bytes, self.tick));
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.evict_to_budget();
    }

    fn retain<F>(&mut self, mut keep: F)
    where
        F: FnMut(&MediaId) -> bool,
    {
        self.entries.retain(|id, (_, b, _)| {
            let k = keep(id);
            if !k {
                self.total_bytes = self.total_bytes.saturating_sub(*b);
            }
            k
        });
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
    }

    fn total_bytes(&self) -> usize {
        self.total_bytes
    }
}

struct AudioChunkEntry {
    pcm: Arc<Vec<i16>>,
    bytes: usize,
    last_used: u64,
}

struct AudioChunkCache {
    entries: HashMap<(MediaId, u64), AudioChunkEntry>,
    total_bytes: usize,
    max_bytes: usize,
    tick: u64,
}

impl AudioChunkCache {
    fn new(max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            total_bytes: 0,
            max_bytes: max_bytes.max(1024 * 1024),
            tick: 0,
        }
    }

    fn set_max_bytes(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes.max(1024 * 1024);
        self.evict_to_budget();
    }

    fn evict_to_budget(&mut self) {
        while self.total_bytes > self.max_bytes && self.entries.len() > 1 {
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

    fn contains(&self, key: (MediaId, u64)) -> bool {
        self.entries.contains_key(&key)
    }

    fn get(&mut self, key: (MediaId, u64)) -> Option<Arc<Vec<i16>>> {
        self.tick = self.tick.wrapping_add(1);
        let t = self.tick;
        let entry = self.entries.get_mut(&key)?;
        entry.last_used = t;
        Some(Arc::clone(&entry.pcm))
    }

    fn insert(&mut self, key: (MediaId, u64), pcm: Arc<Vec<i16>>) {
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

    fn retain_media(&mut self, keep: &HashSet<MediaId>) {
        self.entries.retain(|(id, _), e| {
            let k = keep.contains(id);
            if !k {
                self.total_bytes = self.total_bytes.saturating_sub(e.bytes);
            }
            k
        });
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
    }

    fn total_bytes(&self) -> usize {
        self.total_bytes
    }
}

struct AudioChunkReq {
    media_id: MediaId,
    path: PathBuf,
    stream_index: usize,
    chunk_idx: u64,
}

#[derive(Default)]
struct AudioDecQueueState {
    pending: VecDeque<AudioChunkReq>,
    in_flight: HashSet<(MediaId, u64)>,
    retain_media: Option<HashSet<MediaId>>,
    clear_all: bool,
    quit: bool,
}

struct AudioDecQueue {
    state: Mutex<AudioDecQueueState>,
    cv: Condvar,
}

impl AudioDecQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new(AudioDecQueueState::default()),
            cv: Condvar::new(),
        }
    }

    fn enqueue_many(&self, reqs: Vec<AudioChunkReq>) {
        if reqs.is_empty() {
            return;
        }
        let mut st = self.state.lock();
        let mut added = false;
        for req in reqs {
            if st.in_flight.insert((req.media_id, req.chunk_idx)) {
                st.pending.push_back(req);
                added = true;
            }
        }
        if added {
            self.cv.notify_one();
        }
    }

    fn retain_media(&self, keep: HashSet<MediaId>) {
        let mut st = self.state.lock();
        st.pending.retain(|r| keep.contains(&r.media_id));
        st.in_flight.retain(|(id, _)| keep.contains(id));
        st.retain_media = Some(keep);
        self.cv.notify_one();
    }

    fn clear_all(&self) {
        let mut st = self.state.lock();
        st.pending.clear();
        st.in_flight.clear();
        st.clear_all = true;
        self.cv.notify_one();
    }

    fn quit(&self) {
        let mut st = self.state.lock();
        st.quit = true;
        self.cv.notify_all();
    }
}

#[derive(Copy, Clone, Debug, PartialEq)]
pub enum PlaybackState {
    Paused,
    Playing { rate: f32 },
    Scrubbing,
}

#[derive(Clone)]
pub struct ResolvedClip {
    pub frame: Arc<VideoFrame>,
    pub transform: Transform,
    pub base_rotation_deg: i32,
    pub opacity: f32,
    pub color_adjust: (f32, f32, f32),
}

#[derive(Clone)]
pub enum ResolvedLayer {
    Single(ResolvedClip),
    Transition {
        left: ResolvedClip,
        right: ResolvedClip,
        progress: f32,
        kind: TransitionKind,
    },
}

#[derive(Clone, Default)]
pub struct ResolvedFrameSet {
    pub layers: Vec<ResolvedLayer>,
    /// Fingerprints `(pts_ticks, ptr, progress)` used to detect when newly decoded frames or transition steps arrive.
    pub content_hash: u64,
}

impl ResolvedFrameSet {
    pub fn as_render_layers(&self) -> Vec<RenderLayer<'_>> {
        self.layers
            .iter()
            .map(|l| match l {
                ResolvedLayer::Single(c) => RenderLayer::Single(LayerClipInput {
                    frame: &c.frame,
                    transform: c.transform,
                    base_rotation_deg: c.base_rotation_deg,
                    opacity: c.opacity,
                    color_adjust: c.color_adjust,
                }),
                ResolvedLayer::Transition {
                    left,
                    right,
                    progress,
                    kind,
                } => RenderLayer::Transition {
                    left: LayerClipInput {
                        frame: &left.frame,
                        transform: left.transform,
                        base_rotation_deg: left.base_rotation_deg,
                        opacity: left.opacity,
                        color_adjust: left.color_adjust,
                    },
                    right: LayerClipInput {
                        frame: &right.frame,
                        transform: right.transform,
                        base_rotation_deg: right.base_rotation_deg,
                        opacity: right.opacity,
                        color_adjust: right.color_adjust,
                    },
                    progress: *progress,
                    kind: *kind,
                },
            })
            .collect()
    }
}

fn is_opaque_fullscreen_geometry(
    clip: &kadr_core::Clip,
    asset: &kadr_core::MediaAsset,
    settings: &kadr_core::SequenceSettings,
) -> bool {
    if clip.opacity < 1.0 - 1e-4 || asset.is_image {
        return false;
    }
    if clip.transform.rotation_deg.abs() > 1e-3 {
        return false;
    }
    let Some(v) = &asset.video else {
        return false;
    };
    let sw = v.width.max(1) as f32;
    let sh = v.height.max(1) as f32;
    let cw = settings.width.max(1) as f32;
    let ch = settings.height.max(1) as f32;

    let base_rad = (v.rotation_deg as f32).to_radians();
    let cos_b = base_rad.cos().abs();
    let sin_b = base_rad.sin().abs();
    let base_w = sw * cos_b + sh * sin_b;
    let base_h = sw * sin_b + sh * cos_b;
    let fit = (cw / base_w.max(1.0)).min(ch / base_h.max(1.0));

    let half_ndc_x = (base_w * fit * clip.transform.scale_x.abs()) / cw;
    let half_ndc_y = (base_h * fit * clip.transform.scale_y.abs()) / ch;
    half_ndc_x - clip.transform.x.abs() >= 1.0 - 1e-4
        && half_ndc_y - clip.transform.y.abs() >= 1.0 - 1e-4
}

fn is_opaque_fullscreen_clip(
    clip: &kadr_core::Clip,
    asset: &kadr_core::MediaAsset,
    settings: &kadr_core::SequenceSettings,
) -> bool {
    // Offline / missing media on an upper track cannot occlude lower tracks.
    asset.path.is_file() && is_opaque_fullscreen_geometry(clip, asset, settings)
}

struct AudioSharedState {
    project: Arc<RwLock<Arc<Project>>>,
    /// Bounded LRU of 2-second stereo `i16` chunks decoded lazily on demand.
    audio_chunks: Arc<Mutex<AudioChunkCache>>,
    audio_dec_queue: Arc<AudioDecQueue>,
    /// Active audio media IDs around the playhead that must not be evicted by `kadr-audio-dec`.
    protected_audio: RwLock<HashSet<MediaId>>,
    /// Epoch bumped by `release_caches_for_export` so in-flight background decodes do not
    /// repopulate cleared caches during export.
    cache_epoch: Arc<AtomicU64>,
    /// Lock-free flush barrier `(seek_gen, ack_gen)` shared with `CpalSink` so `kadr-audio-feed`
    /// never pushes new audio into the ring buffer while the RT callback is still draining old samples.
    flush_gate: Option<(Arc<AtomicU64>, Arc<AtomicU64>)>,
    feed_sample: AtomicU64,
    playing_unity: AtomicBool,
    quit: AtomicBool,
    sample_rate: u32,
    chunk_frames: usize,
    max_audio_decoders: AtomicUsize,
    /// Bumped whenever seek/scrub/shuttle resets audio position.
    reset_generation: AtomicU32,
}

pub struct PlaybackEngine {
    state: PlaybackState,
    playhead: Time,
    play_origin_time: Time,
    play_origin_sample: u64,
    play_origin_instant: Option<Instant>,
    last_resolved_hash: u64,
    last_idle_check: Instant,
    caches_released: bool,
    cache_epoch: Arc<AtomicU64>,
    budget: MemoryBudget,

    project: Arc<RwLock<Arc<Project>>>,
    frame_cache: Arc<Mutex<FrameCache>>,
    image_cache: Arc<Mutex<ImageCache>>,
    loading_images: Arc<Mutex<HashSet<MediaId>>>,
    /// Bounded LRU of active video decoder workers (`budget.max_active_video_workers`).
    workers: HashMap<MediaId, (VideoDecoderWorker, Instant)>,
    /// Lightweight PTS indexes retained for timeline video assets even after an idle worker is evicted.
    pts_indexes: HashMap<MediaId, Arc<PtsIndex>>,
    repaint: RepaintCallback,

    sink: Box<dyn AudioSink>,
    audio_shared: Arc<AudioSharedState>,
    audio_thread: Option<JoinHandle<()>>,
    audio_dec_thread: Option<JoinHandle<()>>,
}

impl PlaybackEngine {
    pub fn with_default_audio_or_null(project: Project, repaint: RepaintCallback) -> Self {
        Self::with_default_audio_or_null_budget(project, repaint, MemoryBudget::default())
    }

    pub fn with_default_audio_or_null_budget(
        project: Project,
        repaint: RepaintCallback,
        budget: MemoryBudget,
    ) -> Self {
        let sr = project.settings.sample_rate;
        let sink: Box<dyn AudioSink> = match CpalSink::new(sr) {
            Ok(s) => Box::new(s),
            Err(e) => {
                tracing::info!("using NullSink audio fallback ({e})");
                Box::new(NullSink::new(sr))
            }
        };
        Self::new_with_budget(project, sink, repaint, budget)
    }

    pub fn new(project: Project, sink: Box<dyn AudioSink>, repaint: RepaintCallback) -> Self {
        Self::new_with_budget(project, sink, repaint, MemoryBudget::default())
    }

    pub fn new_with_budget(
        project: Project,
        mut sink: Box<dyn AudioSink>,
        repaint: RepaintCallback,
        budget: MemoryBudget,
    ) -> Self {
        let sample_rate = sink.sample_rate().max(1);
        let chunk_frames = (sample_rate as usize) * (AUDIO_CHUNK_SECS as usize);
        let producer = sink.take_producer();
        let flush_gate = sink.flush_gate();
        let project_arc = Arc::new(RwLock::new(Arc::new(project)));
        let audio_chunks = Arc::new(Mutex::new(AudioChunkCache::new(
            budget.audio_chunk_cache_bytes,
        )));
        let audio_dec_queue = Arc::new(AudioDecQueue::new());
        let cache_epoch = Arc::new(AtomicU64::new(0));

        let audio_shared = Arc::new(AudioSharedState {
            project: Arc::clone(&project_arc),
            audio_chunks: Arc::clone(&audio_chunks),
            audio_dec_queue: Arc::clone(&audio_dec_queue),
            protected_audio: RwLock::new(HashSet::new()),
            cache_epoch: Arc::clone(&cache_epoch),
            flush_gate,
            feed_sample: AtomicU64::new(0),
            playing_unity: AtomicBool::new(false),
            quit: AtomicBool::new(false),
            sample_rate,
            chunk_frames,
            max_audio_decoders: AtomicUsize::new(budget.max_audio_decoders.max(1)),
            reset_generation: AtomicU32::new(0),
        });

        let audio_dec_thread = {
            let shared = Arc::clone(&audio_shared);
            let dec_repaint = Arc::clone(&repaint);
            Some(
                thread::Builder::new()
                    .name("kadr-audio-dec".into())
                    .spawn(move || {
                        let mut decoders: HashMap<MediaId, (StreamingAudioDecoder, u64)> =
                            HashMap::new();
                        let mut failed_media: HashSet<MediaId> = HashSet::new();
                        let mut dec_tick: u64 = 0;

                        loop {
                            let req = {
                                let mut st = shared.audio_dec_queue.state.lock();
                                loop {
                                    if st.quit {
                                        return;
                                    }
                                    if st.clear_all {
                                        st.clear_all = false;
                                        decoders.clear();
                                        failed_media.clear();
                                    }
                                    if let Some(keep) = st.retain_media.take() {
                                        decoders.retain(|id, _| keep.contains(id));
                                        // Reset failed cache on project sync so relocated media retries cleanly.
                                        failed_media.clear();
                                    }
                                    if let Some(r) = st.pending.pop_front() {
                                        break r;
                                    }
                                    shared.audio_dec_queue.cv.wait(&mut st);
                                }
                            };

                            let epoch = shared.cache_epoch.load(Ordering::Acquire);
                            let key = (req.media_id, req.chunk_idx);
                            let already_cached = shared.audio_chunks.lock().contains(key);
                            if !already_cached && !failed_media.contains(&req.media_id) {
                                if !req.path.exists() {
                                    failed_media.insert(req.media_id);
                                } else {
                                    let still_used = {
                                        let p = shared.project.read();
                                        p.media.get(req.media_id).is_some()
                                            && p.timeline.audio_tracks.iter().any(|t| {
                                                t.clips.iter().any(|c| c.source == req.media_id)
                                            })
                                    };
                                    if still_used {
                                        dec_tick = dec_tick.wrapping_add(1);
                                        let cap = shared
                                            .max_audio_decoders
                                            .load(Ordering::Relaxed)
                                            .max(1);
                                        {
                                            let protected = shared.protected_audio.read();
                                            while decoders.len() > cap {
                                                let oldest = decoders
                                                    .iter()
                                                    .filter(|(id, _)| {
                                                        **id != req.media_id
                                                            && !protected.contains(id)
                                                    })
                                                    .min_by_key(|(_, (_, last))| *last)
                                                    .map(|(k, _)| *k);
                                                if let Some(oldest) = oldest {
                                                    decoders.remove(&oldest);
                                                } else {
                                                    break;
                                                }
                                            }
                                        }
                                        if !decoders.contains_key(&req.media_id) {
                                            if decoders.len() >= cap {
                                                let protected = shared.protected_audio.read();
                                                if let Some(oldest) = decoders
                                                    .iter()
                                                    .filter(|(id, _)| !protected.contains(id))
                                                    .min_by_key(|(_, (_, last))| *last)
                                                    .map(|(k, _)| *k)
                                                {
                                                    decoders.remove(&oldest);
                                                }
                                            }
                                            match StreamingAudioDecoder::open(
                                                &req.path,
                                                req.stream_index,
                                                shared.sample_rate,
                                            ) {
                                                Ok(d) => {
                                                    decoders.insert(req.media_id, (d, dec_tick));
                                                }
                                                Err(e) => {
                                                    tracing::warn!(
                                                        "audio decode open failed for {}: {e}",
                                                        req.path.display()
                                                    );
                                                    failed_media.insert(req.media_id);
                                                }
                                            }
                                        }
                                        if let Some((dec, last)) = decoders.get_mut(&req.media_id) {
                                            *last = dec_tick;
                                            let pcm = dec.decode_chunk_i16(
                                                req.chunk_idx,
                                                shared.chunk_frames,
                                            );
                                            let still_valid = shared
                                                .cache_epoch
                                                .load(Ordering::Acquire)
                                                == epoch
                                                && {
                                                    let p = shared.project.read();
                                                    p.media.get(req.media_id).is_some()
                                                        && p.timeline.audio_tracks.iter().any(|t| {
                                                            t.clips
                                                                .iter()
                                                                .any(|c| c.source == req.media_id)
                                                        })
                                                };
                                            if still_valid {
                                                shared
                                                    .audio_chunks
                                                    .lock()
                                                    .insert(key, Arc::new(pcm));
                                                (dec_repaint)();
                                            }
                                        }
                                    }
                                }
                            }

                            shared.audio_dec_queue.state.lock().in_flight.remove(&key);
                        }
                    })
                    .expect("spawn audio decoder thread"),
            )
        };

        let audio_thread = producer.map(|mut prod| {
            let shared = Arc::clone(&audio_shared);
            thread::Builder::new()
                .name("kadr-audio-feed".into())
                .spawn(move || {
                    const BLOCK_FRAMES: usize = 512;
                    let mut mix_buf = vec![0.0_f32; BLOCK_FRAMES * 2];
                    let mut clip_scratch: Vec<f32> = Vec::new();
                    let mut missing_keys: Vec<(MediaId, u64)> = Vec::new();
                    let mut to_enqueue: Vec<AudioChunkReq> = Vec::new();
                    let chunk_frames = shared.chunk_frames;

                    while !shared.quit.load(Ordering::Acquire) {
                        if !shared.playing_unity.load(Ordering::Acquire) {
                            thread::sleep(Duration::from_millis(8));
                            continue;
                        }
                        if let Some((seek_gen, ack_gen)) = &shared.flush_gate
                            && seek_gen.load(Ordering::Acquire) != ack_gen.load(Ordering::Acquire)
                        {
                            thread::sleep(Duration::from_millis(2));
                            continue;
                        }
                        if prod.slots() < BLOCK_FRAMES * 2 {
                            thread::sleep(Duration::from_millis(4));
                            continue;
                        }
                        let gen_before = shared.reset_generation.load(Ordering::Acquire);
                        let start_sample = shared.feed_sample.load(Ordering::Acquire);
                        missing_keys.clear();
                        to_enqueue.clear();
                        {
                            let proj = Arc::clone(&shared.project.read());
                            {
                                let mut chunks = shared.audio_chunks.lock();
                                render_timeline_audio_block_streaming(
                                    &proj.timeline,
                                    shared.sample_rate,
                                    start_sample,
                                    BLOCK_FRAMES,
                                    &mut clip_scratch,
                                    |_clip_id, media_id, s_min, win_frames, dst| {
                                        if win_frames == 0 {
                                            return false;
                                        }
                                        let first_c = s_min / chunk_frames as u64;
                                        let last_c =
                                            (s_min + win_frames as u64 - 1) / chunk_frames as u64;
                                        let mut any_hit = false;
                                        for c_idx in first_c..=last_c {
                                            if let Some(pcm) = chunks.get((media_id, c_idx)) {
                                                any_hit = true;
                                                let c_start = c_idx * chunk_frames as u64;
                                                let c_end = c_start + (pcm.len() / 2) as u64;
                                                let copy_lo = s_min.max(c_start);
                                                let copy_hi =
                                                    (s_min + win_frames as u64).min(c_end);
                                                if copy_hi > copy_lo {
                                                    let src_f = (copy_lo - c_start) as usize;
                                                    let dst_f = (copy_lo - s_min) as usize;
                                                    let count = (copy_hi - copy_lo) as usize;
                                                    for k in 0..count {
                                                        dst[(dst_f + k) * 2] = pcm[(src_f + k) * 2]
                                                            as f32
                                                            * (1.0 / 32768.0);
                                                        dst[(dst_f + k) * 2 + 1] =
                                                            pcm[(src_f + k) * 2 + 1] as f32
                                                                * (1.0 / 32768.0);
                                                    }
                                                }
                                            } else {
                                                missing_keys.push((media_id, c_idx));
                                            }
                                        }
                                        let max_chunk = proj
                                            .media
                                            .get(media_id)
                                            .map(|a| {
                                                ((a.duration.as_secs_f64()
                                                    * shared.sample_rate as f64)
                                                    .ceil()
                                                    as u64)
                                                    / chunk_frames as u64
                                            })
                                            .unwrap_or(last_c);
                                        for ahead in 1..=2_u64 {
                                            let nc = last_c + ahead;
                                            if nc <= max_chunk && !chunks.contains((media_id, nc)) {
                                                missing_keys.push((media_id, nc));
                                            }
                                        }
                                        any_hit
                                    },
                                    &mut mix_buf,
                                );
                            }
                            for &(media_id, chunk_idx) in &missing_keys {
                                if let Some(asset) = proj.media.get(media_id)
                                    && let Some(a) = &asset.audio
                                {
                                    to_enqueue.push(AudioChunkReq {
                                        media_id,
                                        path: asset.path.clone(),
                                        stream_index: a.stream_index.0,
                                        chunk_idx,
                                    });
                                }
                            }
                        }
                        if !to_enqueue.is_empty() {
                            shared
                                .audio_dec_queue
                                .enqueue_many(std::mem::take(&mut to_enqueue));
                        }
                        // Discard block if seek/shuttle bumped reset_generation or flush is pending.
                        if shared.reset_generation.load(Ordering::Acquire) != gen_before
                            || !shared.playing_unity.load(Ordering::Acquire)
                        {
                            continue;
                        }
                        if let Some((seek_gen, ack_gen)) = &shared.flush_gate
                            && seek_gen.load(Ordering::Acquire) != ack_gen.load(Ordering::Acquire)
                        {
                            continue;
                        }
                        if shared
                            .feed_sample
                            .compare_exchange(
                                start_sample,
                                start_sample + BLOCK_FRAMES as u64,
                                Ordering::AcqRel,
                                Ordering::Acquire,
                            )
                            .is_err()
                        {
                            continue;
                        }
                        if let Ok(mut chunk) = prod.write_chunk(BLOCK_FRAMES * 2) {
                            let (s1, s2) = chunk.as_mut_slices();
                            let n1 = s1.len();
                            s1.copy_from_slice(&mix_buf[..n1]);
                            if !s2.is_empty() {
                                s2.copy_from_slice(&mix_buf[n1..]);
                            }
                            chunk.commit_all();
                        }
                    }
                })
                .expect("spawn audio feeder thread")
        });

        let mut engine = Self {
            state: PlaybackState::Paused,
            playhead: Time::ZERO,
            play_origin_time: Time::ZERO,
            play_origin_sample: 0,
            play_origin_instant: None,
            last_resolved_hash: 0,
            last_idle_check: Instant::now(),
            caches_released: false,
            cache_epoch,
            budget,
            project: project_arc,
            frame_cache: Arc::new(Mutex::new(FrameCache::new(budget.frame_cache_bytes))),
            image_cache: Arc::new(Mutex::new(ImageCache::new(budget.image_cache_bytes))),
            loading_images: Arc::new(Mutex::new(HashSet::new())),
            workers: HashMap::new(),
            pts_indexes: HashMap::new(),
            repaint,
            sink,
            audio_shared,
            audio_thread,
            audio_dec_thread,
        };
        let initial_proj = Arc::clone(&engine.project.read());
        engine.sync_workers_with_project(&initial_proj);
        engine.schedule_decodes(Time::ZERO, false);
        engine
    }

    pub fn memory_budget(&self) -> MemoryBudget {
        self.budget
    }

    pub fn set_memory_budget(&mut self, budget: MemoryBudget) {
        let gop_changed = self.budget.max_gop_frames != budget.max_gop_frames
            || self.budget.max_gop_bytes != budget.max_gop_bytes;
        self.budget = budget;
        self.frame_cache
            .lock()
            .set_max_bytes(budget.frame_cache_bytes);
        self.image_cache
            .lock()
            .set_max_bytes(budget.image_cache_bytes);
        self.audio_shared
            .audio_chunks
            .lock()
            .set_max_bytes(budget.audio_chunk_cache_bytes);
        self.audio_shared
            .max_audio_decoders
            .store(budget.max_audio_decoders.max(1), Ordering::Release);

        if gop_changed {
            self.workers.clear();
        } else {
            let active: HashSet<MediaId> = {
                let proj = self.project.read();
                let mut set = HashSet::new();
                for layer in proj
                    .timeline
                    .active_video_layers_at(self.playhead)
                    .into_iter()
                    .rev()
                {
                    match layer.source {
                        ActiveVideoSource::Single { clip, .. } => {
                            set.insert(clip.source);
                            if let Some(asset) = proj.media.get(clip.source)
                                && is_opaque_fullscreen_clip(clip, asset, &proj.settings)
                            {
                                break;
                            }
                        }
                        ActiveVideoSource::Transition {
                            left_clip,
                            right_clip,
                            ..
                        } => {
                            set.insert(left_clip.source);
                            set.insert(right_clip.source);
                        }
                    }
                }
                set
            };
            let cap = budget.max_active_video_workers.max(1);
            while self.workers.len() > cap {
                let oldest = self
                    .workers
                    .iter()
                    .filter(|(id, _)| !active.contains(id))
                    .min_by_key(|(_, (_, last))| *last)
                    .map(|(id, _)| *id);
                if let Some(id) = oldest {
                    if let Some((w, _)) = self.workers.remove(&id)
                        && let Some(idx) = w.pts_index()
                    {
                        self.pts_indexes.insert(id, idx);
                    }
                } else {
                    break;
                }
            }
        }
    }

    pub fn state(&self) -> PlaybackState {
        self.state
    }

    pub fn playhead(&self) -> Time {
        self.playhead
    }

    pub fn frame_cache(&self) -> &Arc<Mutex<FrameCache>> {
        &self.frame_cache
    }

    pub fn active_worker_count(&self) -> usize {
        self.workers.len()
    }

    pub fn image_cache_bytes(&self) -> usize {
        self.image_cache.lock().total_bytes()
    }

    pub fn audio_cache_bytes(&self) -> usize {
        self.audio_shared.audio_chunks.lock().total_bytes()
    }

    /// Pauses playback and releases decoded frame/image/audio caches and decoder workers
    /// before starting an export, avoiding double RAM usage during rendering.
    pub fn release_caches_for_export(&mut self) {
        self.pause();
        self.cache_epoch.fetch_add(1, Ordering::AcqRel);
        self.workers.clear();
        self.pts_indexes.clear();
        self.frame_cache.lock().clear();
        self.image_cache.lock().clear();
        self.audio_shared.audio_chunks.lock().clear();
        self.audio_shared.audio_dec_queue.clear_all();
        self.caches_released = true;
    }

    fn ensure_active(&mut self) {
        if self.caches_released {
            self.caches_released = false;
            let proj = Arc::clone(&self.project.read());
            self.sync_workers_with_project(&proj);
        }
    }

    pub fn sync_project(&mut self, project: &Project) {
        self.caches_released = false;
        {
            let mut guard = self.project.write();
            *guard = Arc::new(project.clone());
        }
        self.sync_workers_with_project(project);
        self.schedule_decodes(
            self.playhead,
            matches!(self.state, PlaybackState::Playing { .. }),
        );
    }

    fn sync_workers_with_project(&mut self, proj: &Project) {
        // Prune caches and workers for assets no longer placed on the timeline.
        // Actual video workers, downscaled images, and audio chunks are opened lazily near
        // the playhead inside `schedule_decodes`, bounding RAM & thread count for large timelines.
        let mut used_video: HashSet<MediaId> = HashSet::new();
        let mut used_images: HashSet<MediaId> = HashSet::new();
        let mut used_audio: HashSet<MediaId> = HashSet::new();

        for trk in &proj.timeline.video_tracks {
            for clip in &trk.clips {
                if let Some(asset) = proj.media.get(clip.source) {
                    if asset.is_image {
                        used_images.insert(asset.id);
                    } else if asset.video.is_some() {
                        used_video.insert(asset.id);
                    }
                }
            }
        }
        for trk in &proj.timeline.audio_tracks {
            for clip in &trk.clips {
                if let Some(asset) = proj.media.get(clip.source)
                    && asset.audio.is_some()
                {
                    used_audio.insert(asset.id);
                }
            }
        }

        self.workers.retain(|id, _| used_video.contains(id));
        self.pts_indexes.retain(|id, _| used_video.contains(id));
        self.image_cache
            .lock()
            .retain(|id| used_images.contains(id));
        self.frame_cache.lock().retain_media(&used_video);
        self.audio_shared
            .audio_chunks
            .lock()
            .retain_media(&used_audio);
        self.audio_shared.audio_dec_queue.retain_media(used_audio);
    }

    fn ensure_video_worker(
        &mut self,
        proj: &Project,
        media_id: MediaId,
        protected: &HashSet<MediaId>,
    ) -> bool {
        let now = Instant::now();
        if let Some((worker, last_used)) = self.workers.get_mut(&media_id) {
            *last_used = now;
            if let Some(idx) = worker.pts_index() {
                self.pts_indexes.entry(media_id).or_insert(idx);
            }
            return true;
        }
        let Some(asset) = proj.media.get(media_id) else {
            return false;
        };
        let Some(v) = &asset.video else {
            return false;
        };
        if !asset.path.exists() {
            return false;
        }

        // Enforce LRU worker pool cap by evicting the least recently used non-active worker.
        let worker_cap = self.budget.max_active_video_workers.max(1);
        while self.workers.len() >= worker_cap {
            let victim = self
                .workers
                .iter()
                .filter(|(id, _)| !protected.contains(id))
                .min_by_key(|(_, (_, last))| *last)
                .map(|(id, _)| *id);
            let Some(victim_id) = victim else {
                break;
            };
            if let Some((w, _)) = self.workers.remove(&victim_id)
                && let Some(idx) = w.pts_index()
            {
                self.pts_indexes.insert(victim_id, idx);
            }
        }

        let worker = VideoDecoderWorker::spawn_with_limits(
            asset.id,
            asset.path.clone(),
            v.stream_index.0,
            Arc::clone(&self.frame_cache),
            Arc::clone(&self.repaint),
            self.budget.max_gop_frames,
            self.budget.max_gop_bytes,
        );
        self.workers.insert(media_id, (worker, now));
        true
    }

    fn evict_idle_workers(&mut self) {
        if self.last_idle_check.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.last_idle_check = Instant::now();
        if self.workers.is_empty() {
            return;
        }
        let active: HashSet<MediaId> = {
            let proj = self.project.read();
            let mut set = HashSet::new();
            for layer in proj
                .timeline
                .active_video_layers_at(self.playhead)
                .into_iter()
                .rev()
            {
                match layer.source {
                    ActiveVideoSource::Single { clip, .. } => {
                        set.insert(clip.source);
                        if let Some(asset) = proj.media.get(clip.source)
                            && is_opaque_fullscreen_clip(clip, asset, &proj.settings)
                        {
                            break;
                        }
                    }
                    ActiveVideoSource::Transition {
                        left_clip,
                        right_clip,
                        ..
                    } => {
                        set.insert(left_clip.source);
                        set.insert(right_clip.source);
                    }
                }
            }
            set
        };

        let idle_limit = Duration::from_secs(IDLE_WORKER_EVICT_SECS);
        let to_evict: Vec<MediaId> = self
            .workers
            .iter()
            .filter(|(id, (_, last))| !active.contains(id) && last.elapsed() >= idle_limit)
            .map(|(id, _)| *id)
            .collect();
        for id in to_evict {
            if let Some((w, _)) = self.workers.remove(&id)
                && let Some(idx) = w.pts_index()
            {
                self.pts_indexes.insert(id, idx);
            }
        }
    }

    fn request_lazy_image(&self, proj: &Project, media_id: MediaId) {
        let Some(asset) = proj.media.get(media_id) else {
            return;
        };
        if !asset.is_image
            || !asset.path.exists()
            || self.image_cache.lock().contains_key(&media_id)
        {
            return;
        }
        {
            let mut loading = self.loading_images.lock();
            if !loading.insert(media_id) {
                return;
            }
        }
        let image_cache = Arc::clone(&self.image_cache);
        let loading_images = Arc::clone(&self.loading_images);
        let proj_arc = Arc::clone(&self.project);
        let cache_epoch = Arc::clone(&self.cache_epoch);
        let epoch = cache_epoch.load(Ordering::Acquire);
        let path = asset.path.clone();
        let max_w = proj.settings.width.max(64);
        let max_h = proj.settings.height.max(64);
        let repaint = Arc::clone(&self.repaint);
        rayon::spawn(move || {
            if let Ok(vf) = load_image_frame_capped(&path, max_w, max_h) {
                let still_used = cache_epoch.load(Ordering::Acquire) == epoch && {
                    let p = proj_arc.read();
                    p.media.get(media_id).is_some()
                        && p.timeline
                            .video_tracks
                            .iter()
                            .any(|t| t.clips.iter().any(|c| c.source == media_id))
                };
                if still_used {
                    image_cache.lock().insert(media_id, vf);
                    (repaint)();
                }
            }
            loading_images.lock().remove(&media_id);
        });
    }

    fn prefetch_audio_around(&self, proj: &Project, t: Time) {
        let sr = self.audio_shared.sample_rate as f64;
        let chunk_frames = self.audio_shared.chunk_frames as u64;
        let win_end = t + Time::from_secs_f64(AUDIO_CHUNK_SECS as f64 * 2.0);
        let mut reqs = Vec::new();
        let mut active_audio = HashSet::new();
        let chunks = self.audio_shared.audio_chunks.lock();

        for trk in proj.timeline.audible_audio_tracks() {
            for (idx, clip) in trk.clips.iter().enumerate() {
                let left_tr = if idx > 0 {
                    let prev = &trk.clips[idx - 1];
                    trk.transitions
                        .iter()
                        .find(|tr| tr.left == prev.id && tr.right == clip.id)
                        .map(|tr| tr.span_at_junction(prev.timeline_end()))
                } else {
                    None
                };
                let right_tr = trk.clips.get(idx + 1).and_then(|next| {
                    trk.transitions
                        .iter()
                        .find(|tr| tr.left == clip.id && tr.right == next.id)
                        .map(|tr| tr.span_at_junction(clip.timeline_end()))
                });
                let eff_start = left_tr.map(|(s, _)| s).unwrap_or(clip.timeline_start);
                let eff_end = right_tr.map(|(_, e)| e).unwrap_or(clip.timeline_end());
                if eff_end <= t || eff_start >= win_end {
                    continue;
                }
                let Some(asset) = proj.media.get(clip.source) else {
                    continue;
                };
                let Some(a) = &asset.audio else {
                    continue;
                };
                if !asset.path.exists() {
                    continue;
                }
                active_audio.insert(asset.id);
                let probe_t = t.max(eff_start);
                let src_t = clip.timeline_to_source(probe_t).max(Time::ZERO);
                let src_frame = (src_t.as_secs_f64() * sr).floor().max(0.0) as u64;
                let base_chunk = src_frame / chunk_frames;
                let max_chunk = ((asset.duration.as_secs_f64() * sr).ceil() as u64) / chunk_frames;
                for c_idx in base_chunk..=(base_chunk + 1).min(max_chunk) {
                    if !chunks.contains((asset.id, c_idx)) {
                        reqs.push(AudioChunkReq {
                            media_id: asset.id,
                            path: asset.path.clone(),
                            stream_index: a.stream_index.0,
                            chunk_idx: c_idx,
                        });
                    }
                }
            }
        }
        drop(chunks);
        *self.audio_shared.protected_audio.write() = active_audio;
        if !reqs.is_empty() {
            self.audio_shared.audio_dec_queue.enqueue_many(reqs);
        }
    }

    pub fn play(&mut self) {
        self.shuttle(1.0);
    }

    pub fn pause(&mut self) {
        self.state = PlaybackState::Paused;
        self.play_origin_instant = None;
        self.audio_shared
            .playing_unity
            .store(false, Ordering::Release);
        self.sink.set_playing(false);
    }

    pub fn toggle_play(&mut self) {
        match self.state {
            PlaybackState::Playing { .. } => self.pause(),
            PlaybackState::Paused | PlaybackState::Scrubbing => self.play(),
        }
    }

    pub fn shuttle(&mut self, rate: f32) {
        if rate == 0.0 {
            self.pause();
            return;
        }
        self.ensure_active();
        let dur = self.project.read().timeline.duration();
        if rate > 0.0 && self.playhead >= dur && dur > Time::ZERO {
            self.playhead = Time::ZERO;
        }
        let unity = (rate - 1.0).abs() < 0.01;
        self.state = PlaybackState::Playing { rate };
        let start_sample = (self.playhead.as_secs_f64() * self.sink.sample_rate() as f64)
            .round()
            .max(0.0) as u64;

        self.audio_shared
            .playing_unity
            .store(false, Ordering::Release);
        self.audio_shared
            .reset_generation
            .fetch_add(1, Ordering::AcqRel);
        self.sink.reset_clock(0);
        self.play_origin_time = self.playhead;
        self.play_origin_sample = 0;
        self.play_origin_instant = Some(Instant::now());
        self.audio_shared
            .feed_sample
            .store(start_sample, Ordering::Release);
        self.audio_shared
            .reset_generation
            .fetch_add(1, Ordering::AcqRel);
        self.audio_shared
            .playing_unity
            .store(unity, Ordering::Release);
        self.sink.set_playing(unity);
        self.schedule_decodes(self.playhead, true);
        (self.repaint)();
    }

    pub fn seek(&mut self, t: Time) {
        self.ensure_active();
        let dur = self.project.read().timeline.duration();
        let clamped = Time(t.0.clamp(0, dur.0.max(0)));
        self.playhead = clamped;
        self.play_origin_time = clamped;
        let sample = (clamped.as_secs_f64() * self.sink.sample_rate() as f64)
            .round()
            .max(0.0) as u64;

        self.audio_shared
            .reset_generation
            .fetch_add(1, Ordering::AcqRel);
        self.sink.reset_clock(0);
        self.play_origin_sample = 0;
        self.play_origin_instant =
            matches!(self.state, PlaybackState::Playing { .. }).then(Instant::now);
        self.audio_shared
            .feed_sample
            .store(sample, Ordering::Release);
        self.audio_shared
            .reset_generation
            .fetch_add(1, Ordering::AcqRel);
        self.schedule_decodes(clamped, false);
        (self.repaint)();
    }

    pub fn step_frames(&mut self, delta: i64) {
        self.pause();
        let fps = self.project.read().settings.fps;
        let step = Time::from_frames(delta, fps);
        self.seek(self.playhead + step);
    }

    pub fn begin_scrub(&mut self) {
        self.pause();
        self.state = PlaybackState::Scrubbing;
    }

    pub fn scrub_to(&mut self, t: Time) {
        self.state = PlaybackState::Scrubbing;
        self.seek(t);
    }

    pub fn end_scrub(&mut self) {
        self.state = PlaybackState::Paused;
    }

    /// Advances the playback clock and returns `true` if the visual frame or playhead changed.
    pub fn tick(&mut self) -> bool {
        self.tick_and_snapshot().0
    }

    /// Advances the playback clock and returns `(changed, resolved_frame_set)` in a single
    /// `snapshot_layers()` pass, avoiding redundant lock acquisitions and hash recomputation.
    pub fn tick_and_snapshot(&mut self) -> (bool, ResolvedFrameSet) {
        self.sink.advance();
        self.evict_idle_workers();
        let mut changed = false;

        if let PlaybackState::Playing { rate } = self.state {
            let unity = (rate - 1.0).abs() < 0.01;
            let delta_secs = if unity {
                let played = self
                    .sink
                    .played_samples()
                    .saturating_sub(self.play_origin_sample);
                played as f64 / self.sink.sample_rate() as f64
            } else {
                self.play_origin_instant
                    .map(|t0| t0.elapsed().as_secs_f64() * rate as f64)
                    .unwrap_or(0.0)
            };
            let next_t = self.play_origin_time + Time::from_secs_f64(delta_secs);
            let dur = self.project.read().timeline.duration();

            if rate > 0.0 && next_t >= dur && dur > Time::ZERO {
                self.playhead = dur;
                self.pause();
                changed = true;
            } else if rate < 0.0 && next_t <= Time::ZERO {
                self.playhead = Time::ZERO;
                self.pause();
                changed = true;
            } else if next_t != self.playhead {
                self.playhead = next_t;
                self.schedule_decodes(next_t, true);
                changed = true;
            }
        }

        let resolved = self.snapshot_layers();
        if resolved.content_hash != self.last_resolved_hash {
            self.last_resolved_hash = resolved.content_hash;
            changed = true;
        }
        (changed, resolved)
    }

    fn schedule_decodes(&mut self, t: Time, prefetch: bool) {
        let proj = Arc::clone(&self.project.read());
        let fps = proj.settings.fps;
        let step = Time::frame_duration(fps);
        let rate = match self.state {
            PlaybackState::Playing { rate } => rate,
            _ => 1.0,
        };
        let prefetch_depth: i64 = if self.budget.frame_cache_bytes <= 128 * 1024 * 1024 {
            1
        } else if self.budget.frame_cache_bytes <= 256 * 1024 * 1024 {
            2
        } else {
            4
        };

        let mut urgent_by_media: HashMap<MediaId, Vec<Time>> = HashMap::new();
        let mut prefetch_by_media: HashMap<MediaId, Vec<Time>> = HashMap::new();

        for layer in proj.timeline.active_video_layers_at(t).into_iter().rev() {
            match layer.source {
                ActiveVideoSource::Single { clip, source_time } => {
                    urgent_by_media
                        .entry(clip.source)
                        .or_default()
                        .push(source_time);
                    if prefetch {
                        let pref_list = prefetch_by_media.entry(clip.source).or_default();
                        for k in 1..=prefetch_depth {
                            let dt = Time((step.0 as f64 * k as f64 * rate as f64) as i64);
                            pref_list.push(clip.timeline_to_source(t + dt).max(Time::ZERO));
                        }
                    }
                    if let Some(asset) = proj.media.get(clip.source)
                        && is_opaque_fullscreen_clip(clip, asset, &proj.settings)
                    {
                        break;
                    }
                }
                ActiveVideoSource::Transition {
                    left_clip,
                    left_source_time,
                    right_clip,
                    right_source_time,
                    ..
                } => {
                    urgent_by_media
                        .entry(left_clip.source)
                        .or_default()
                        .push(left_source_time);
                    urgent_by_media
                        .entry(right_clip.source)
                        .or_default()
                        .push(right_source_time);
                }
            }
        }

        let protected_video: HashSet<MediaId> = urgent_by_media.keys().copied().collect();

        for (media_id, times) in urgent_by_media {
            let Some(asset) = proj.media.get(media_id) else {
                continue;
            };
            if asset.is_image {
                self.request_lazy_image(&proj, media_id);
                continue;
            }
            if self.ensure_video_worker(&proj, media_id, &protected_video)
                && let Some((worker, _)) = self.workers.get(&media_id)
            {
                worker.request_frames(&times);
                if let Some(pref) = prefetch_by_media.get(&media_id) {
                    worker.request_prefetch(pref);
                }
            }
        }

        self.prefetch_audio_around(&proj, t);
    }

    /// Snapshots `Arc<VideoFrame>`s for the current playhead without holding locks during GPU passes.
    pub fn snapshot_layers(&self) -> ResolvedFrameSet {
        let proj = self.project.read();
        let mut fc = self.frame_cache.lock();
        let mut img_cache = self.image_cache.lock();
        let mut layers = Vec::new();
        let mut hash: u64 = self.playhead.0 as u64;

        let mut resolve_clip = |clip: &kadr_core::Clip, src_t: Time| -> Option<ResolvedClip> {
            let asset = proj.media.get(clip.source)?;
            let base_rot = asset.video.as_ref().map(|v| v.rotation_deg).unwrap_or(0);
            let frame = if asset.is_image {
                img_cache.get(&clip.source)?
            } else {
                let target_pts = self
                    .workers
                    .get(&clip.source)
                    .and_then(|(w, _)| w.pts_index())
                    .or_else(|| self.pts_indexes.get(&clip.source).cloned())
                    .and_then(|idx| idx.frame_at(src_t).map(|e| e.pts))
                    .unwrap_or(src_t);
                fc.get_at(clip.source, target_pts)
                    .or_else(|| fc.get_at(clip.source, src_t))?
            };
            Some(ResolvedClip {
                frame,
                transform: clip.transform,
                base_rotation_deg: base_rot,
                opacity: clip.opacity,
                color_adjust: clip.color_adjust(),
            })
        };

        // Iterate top-to-bottom so an already-resolved opaque fullscreen clip culls all lower layers.
        for layer in proj
            .timeline
            .active_video_layers_at(self.playhead)
            .into_iter()
            .rev()
        {
            match layer.source {
                ActiveVideoSource::Single { clip, source_time } => {
                    if let Some(rc) = resolve_clip(clip, source_time) {
                        hash = hash.wrapping_mul(1315423911) ^ (rc.frame.pts.0 as u64);
                        hash = hash.rotate_left(7) ^ (Arc::as_ptr(&rc.frame) as usize as u64);
                        layers.push(ResolvedLayer::Single(rc));
                        if let Some(asset) = proj.media.get(clip.source)
                            && is_opaque_fullscreen_geometry(clip, asset, &proj.settings)
                        {
                            break;
                        }
                    }
                }
                ActiveVideoSource::Transition {
                    left_clip,
                    left_source_time,
                    right_clip,
                    right_source_time,
                    progress,
                    kind,
                } => {
                    match (
                        resolve_clip(left_clip, left_source_time),
                        resolve_clip(right_clip, right_source_time),
                    ) {
                        (Some(l), Some(r)) => {
                            hash = hash.wrapping_mul(1315423911)
                                ^ (l.frame.pts.0 as u64)
                                ^ (r.frame.pts.0 as u64).rotate_left(13)
                                ^ (progress.to_bits() as u64);
                            hash = hash.rotate_left(7)
                                ^ (Arc::as_ptr(&l.frame) as usize as u64)
                                ^ (Arc::as_ptr(&r.frame) as usize as u64).rotate_left(3);
                            layers.push(ResolvedLayer::Transition {
                                left: l,
                                right: r,
                                progress,
                                kind,
                            });
                        }
                        (Some(l), None) => {
                            hash =
                                hash.wrapping_mul(1315423911) ^ (l.frame.pts.0 as u64) ^ 0x1111_u64;
                            hash = hash.rotate_left(7) ^ (Arc::as_ptr(&l.frame) as usize as u64);
                            layers.push(ResolvedLayer::Single(l));
                        }
                        (None, Some(r)) => {
                            hash =
                                hash.wrapping_mul(1315423911) ^ (r.frame.pts.0 as u64) ^ 0x2222_u64;
                            hash = hash.rotate_left(7) ^ (Arc::as_ptr(&r.frame) as usize as u64);
                            layers.push(ResolvedLayer::Single(r));
                        }
                        (None, None) => {}
                    }
                }
            }
        }
        // Restore bottom-to-top compositing order for the GPU renderer.
        layers.reverse();

        ResolvedFrameSet {
            layers,
            content_hash: hash,
        }
    }
}

impl Drop for PlaybackEngine {
    fn drop(&mut self) {
        self.audio_shared.quit.store(true, Ordering::Release);
        self.audio_shared.audio_dec_queue.quit();
        self.sink.set_playing(false);
        if let Some(h) = self.audio_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.audio_dec_thread.take() {
            let _ = h.join();
        }
    }
}

mod caches;
mod resolve;

use caches::{AudioChunkCache, AudioDecQueue, CachePadded};
pub(crate) use caches::{AudioChunkReq, AudioSharedState, ImageCache, ImageLoadReq};

use crate::workers;
use kadr_audio::{AudioMeterState, AudioSink, CpalSink, NullSink};
use kadr_core::{
    ActiveVideoSource, ClipEffectsParams, MediaId, MemoryBudget, Project, Time, Transform,
    TransitionKind, VideoFrame,
};
use kadr_media::{
    FrameCache, HwDecodeBackend, PtsIndex, RepaintCallback, VideoDecoderWorker,
    probe_preferred_hw_backend,
};
use kadr_render::{LayerClipInput, RenderLayer};
use parking_lot::{Condvar, Mutex, RwLock};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::Instant;

pub(super) const AUDIO_CHUNK_SECS: u64 = 2;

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
    pub effects: ClipEffectsParams,
}

#[inline]
pub(super) fn f32_canonical_bits(v: f32) -> u64 {
    if v == 0.0 {
        0
    } else if v.is_nan() {
        f32::NAN.to_bits() as u64
    } else {
        v.to_bits() as u64
    }
}

/// Fast 64-bit SplitMix/WyHash-style non-linear avalanche mixer eliminating
/// bit-cancellation collisions across consecutive fields.
#[inline]
pub(super) fn mix64(h: u64, v: u64) -> u64 {
    let mut z = h.wrapping_add(v).wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

#[inline]
pub(super) fn hash_clip_visuals(mut hash: u64, c: &ResolvedClip) -> u64 {
    hash = mix64(hash, f32_canonical_bits(c.opacity));
    hash = mix64(hash, c.base_rotation_deg as u32 as u64);
    hash = mix64(hash, f32_canonical_bits(c.transform.x));
    hash = mix64(hash, f32_canonical_bits(c.transform.y));
    hash = mix64(hash, f32_canonical_bits(c.transform.scale_x));
    hash = mix64(hash, f32_canonical_bits(c.transform.scale_y));
    hash = mix64(hash, f32_canonical_bits(c.transform.rotation_deg));
    hash = mix64(hash, f32_canonical_bits(c.color_adjust.0));
    hash = mix64(hash, f32_canonical_bits(c.color_adjust.1));
    hash = mix64(hash, f32_canonical_bits(c.color_adjust.2));
    let ClipEffectsParams {
        vignette,
        temperature,
        tint,
        chroma_key_enabled,
        chroma_key_rgb,
        chroma_key_similarity,
        chroma_key_smoothness,
        crop_left,
        crop_right,
        crop_top,
        crop_bottom,
        flip_h,
        flip_v,
        hue_shift_deg,
        blur_radius,
        sharpen_amount,
        lift,
        gamma,
        gain,
        blend_mode,
    } = c.effects;
    hash = mix64(hash, f32_canonical_bits(vignette));
    hash = mix64(hash, f32_canonical_bits(temperature));
    hash = mix64(hash, f32_canonical_bits(tint));
    hash = mix64(hash, u8::from(chroma_key_enabled) as u64);
    hash = mix64(hash, f32_canonical_bits(chroma_key_rgb[0]));
    hash = mix64(hash, f32_canonical_bits(chroma_key_rgb[1]));
    hash = mix64(hash, f32_canonical_bits(chroma_key_rgb[2]));
    hash = mix64(hash, f32_canonical_bits(chroma_key_similarity));
    hash = mix64(hash, f32_canonical_bits(chroma_key_smoothness));
    hash = mix64(hash, f32_canonical_bits(crop_left));
    hash = mix64(hash, f32_canonical_bits(crop_right));
    hash = mix64(hash, f32_canonical_bits(crop_top));
    hash = mix64(hash, f32_canonical_bits(crop_bottom));
    hash = mix64(hash, u8::from(flip_h) as u64);
    hash = mix64(hash, u8::from(flip_v) as u64);
    hash = mix64(hash, f32_canonical_bits(hue_shift_deg));
    hash = mix64(hash, f32_canonical_bits(blur_radius));
    hash = mix64(hash, f32_canonical_bits(sharpen_amount));
    hash = mix64(hash, f32_canonical_bits(lift[0]));
    hash = mix64(hash, f32_canonical_bits(lift[1]));
    hash = mix64(hash, f32_canonical_bits(lift[2]));
    hash = mix64(hash, f32_canonical_bits(gamma[0]));
    hash = mix64(hash, f32_canonical_bits(gamma[1]));
    hash = mix64(hash, f32_canonical_bits(gamma[2]));
    hash = mix64(hash, f32_canonical_bits(gain[0]));
    hash = mix64(hash, f32_canonical_bits(gain[1]));
    hash = mix64(hash, f32_canonical_bits(gain[2]));
    hash = mix64(hash, blend_mode.to_u32() as u64);
    hash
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
                    effects: c.effects,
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
                        effects: left.effects,
                    },
                    right: LayerClipInput {
                        frame: &right.frame,
                        transform: right.transform,
                        base_rotation_deg: right.base_rotation_deg,
                        opacity: right.opacity,
                        color_adjust: right.color_adjust,
                        effects: right.effects,
                    },
                    progress: *progress,
                    kind: *kind,
                },
            })
            .collect()
    }
}

pub struct PlaybackEngine {
    state: PlaybackState,
    playhead: Time,
    play_origin_time: Time,
    play_origin_sample: u64,
    play_origin_instant: Option<Instant>,
    last_resolved_hash: u64,
    /// Last `(project_gen, frame_idx, rate_bits)` tuple for which playback decode scheduling ran.
    last_decode_schedule: Option<(u64, i64, u32)>,
    /// Last `(target_time, timestamp)` observed during scrubbing for EMA velocity tracking.
    last_scrub_target: Option<(Time, Instant)>,
    /// Smoothed scrub velocity as a playback-rate equivalent (1.0 = realtime, negative = reverse).
    scrub_velocity_ema: f64,
    last_idle_check: Instant,
    caches_released: bool,
    cache_epoch: Arc<AtomicU64>,
    budget: MemoryBudget,
    decode_scale_div: u32,
    hw_decode_enabled: bool,
    preferred_hw_backend: HwDecodeBackend,
    use_proxies: bool,
    proxy_paths: HashMap<MediaId, PathBuf>,
    effects_bypass: Arc<AtomicBool>,
    project_gen: u64,

    project: Arc<RwLock<Arc<Project>>>,
    /// Cached missing/offline media IDs refreshed on `sync_project`, avoiding per-tick `stat()`.
    missing_media: HashSet<MediaId>,
    frame_cache: Arc<Mutex<FrameCache>>,
    video_cache_gen: Arc<AtomicU64>,
    image_cache: Arc<Mutex<ImageCache>>,
    image_cache_gen: Arc<AtomicU64>,
    loading_images: Arc<Mutex<HashMap<MediaId, u64>>>,
    failed_images: Arc<Mutex<HashSet<MediaId>>>,
    cached_snapshot: Option<(Time, u64, u64, u64, bool, ResolvedFrameSet)>,
    /// Bounded LRU of active video decoder workers (`budget.max_active_video_workers`).
    workers: HashMap<MediaId, (VideoDecoderWorker, Instant)>,
    /// Lightweight PTS indexes retained for timeline video assets even after an idle worker is evicted.
    pts_indexes: HashMap<MediaId, Arc<PtsIndex>>,
    repaint: RepaintCallback,

    /// Background reaper dropping evicted `VideoDecoderWorker`s off the UI thread.
    reaper_tx: Option<mpsc::SyncSender<VideoDecoderWorker>>,
    reaper_thread: Option<JoinHandle<()>>,
    /// Dedicated background thread for lazy image loading (replaces rayon).
    img_loader_tx: Option<mpsc::Sender<ImageLoadReq>>,
    img_loader_thread: Option<JoinHandle<()>>,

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
        let stream_failed = sink.stream_failed_flag();
        let project_arc = Arc::new(RwLock::new(Arc::new(project)));
        let audio_chunks = Arc::new(Mutex::new(AudioChunkCache::new(
            budget.audio_chunk_cache_bytes,
        )));
        let audio_dec_queue = Arc::new(AudioDecQueue::new());
        let cache_epoch = Arc::new(AtomicU64::new(0));

        let frame_cache_inner = FrameCache::new(budget.frame_cache_bytes);
        let video_cache_gen = frame_cache_inner.write_gen();
        let frame_cache = Arc::new(Mutex::new(frame_cache_inner));

        let image_cache_inner = ImageCache::new(budget.image_cache_bytes);
        let image_cache_gen = image_cache_inner.write_gen();
        let image_cache = Arc::new(Mutex::new(image_cache_inner));
        let loading_images = Arc::new(Mutex::new(HashMap::new()));
        let failed_images = Arc::new(Mutex::new(HashSet::new()));

        let audio_shared = Arc::new(AudioSharedState {
            project: Arc::clone(&project_arc),
            audio_chunks: Arc::clone(&audio_chunks),
            audio_dec_queue: Arc::clone(&audio_dec_queue),
            protected_audio: RwLock::new(HashSet::new()),
            failed_audio: RwLock::new(HashSet::new()),
            cache_epoch: Arc::clone(&cache_epoch),
            flush_gate,
            stream_failed,
            feed_sample: CachePadded::new(AtomicU64::new(0)),
            playing_unity: AtomicBool::new(false),
            preview_muted: AtomicBool::new(false),
            quit: AtomicBool::new(false),
            feed_lock: Mutex::new(()),
            feed_cv: Condvar::new(),
            sample_rate,
            chunk_frames,
            max_audio_decoders: AtomicUsize::new(budget.max_audio_decoders.max(1)),
            reset_generation: CachePadded::new(AtomicU32::new(0)),
        });

        let (reaper_tx, reaper_thread) = workers::spawn_reaper_thread();
        let (img_loader_tx, img_loader_thread) = workers::spawn_image_loader_thread(
            Arc::clone(&image_cache),
            Arc::clone(&loading_images),
            Arc::clone(&failed_images),
            Arc::clone(&project_arc),
            Arc::clone(&cache_epoch),
            Arc::clone(&repaint),
        );
        let audio_dec_thread = workers::spawn_audio_decode_thread(Arc::clone(&audio_shared));
        let audio_thread = producer
            .and_then(|prod| workers::spawn_audio_feed_thread(Arc::clone(&audio_shared), prod));

        let mut engine = Self {
            state: PlaybackState::Paused,
            playhead: Time::ZERO,
            play_origin_time: Time::ZERO,
            play_origin_sample: 0,
            play_origin_instant: None,
            last_resolved_hash: 0,
            last_decode_schedule: None,
            last_scrub_target: None,
            scrub_velocity_ema: 0.0,
            last_idle_check: Instant::now(),
            caches_released: false,
            cache_epoch,
            budget,
            decode_scale_div: 1,
            hw_decode_enabled: true,
            preferred_hw_backend: probe_preferred_hw_backend(),
            use_proxies: false,
            proxy_paths: HashMap::new(),
            effects_bypass: Arc::new(AtomicBool::new(false)),
            project_gen: 0,
            project: project_arc,
            missing_media: HashSet::new(),
            frame_cache,
            video_cache_gen,
            image_cache,
            image_cache_gen,
            loading_images,
            failed_images,
            cached_snapshot: None,
            workers: HashMap::new(),
            pts_indexes: HashMap::new(),
            repaint,
            reaper_tx: Some(reaper_tx),
            reaper_thread,
            img_loader_tx: Some(img_loader_tx),
            img_loader_thread,
            sink,
            audio_shared,
            audio_thread,
            audio_dec_thread,
        };
        let initial_proj = Arc::clone(&engine.project.read());
        engine.sync_workers_with_project(&initial_proj);
        engine.schedule_decodes_forced(Time::ZERO, false);
        engine
    }

    pub fn memory_budget(&self) -> MemoryBudget {
        self.budget
    }

    /// Sets preview decode downscale divisor (`1` = Full, `2` = Half, `4` = Quarter).
    /// Changing the divisor flushes cached preview video frames and respawns decoders lazily.
    pub fn set_decode_scale_div(&mut self, scale_div: u32) {
        let normalized = match scale_div {
            4 => 4,
            2 => 2,
            _ => 1,
        };
        if self.decode_scale_div == normalized {
            return;
        }
        self.decode_scale_div = normalized;
        self.clear_workers_async();
        self.frame_cache.lock().clear_and_bump_epoch();
        self.cached_snapshot = None;
        if !self.caches_released {
            self.schedule_decodes_forced(
                self.playhead,
                matches!(self.state, PlaybackState::Playing { .. }),
            );
        }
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
            self.clear_workers_async();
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
                                && self.is_opaque_fullscreen_clip(
                                    clip,
                                    asset,
                                    &proj.settings,
                                    self.playhead,
                                )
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
                    if let Some((w, _)) = self.workers.remove(&id) {
                        self.retire_worker(id, w);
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

    /// Current smoothed scrub velocity as a playback-rate equivalent (`1.0` = realtime, `>4.0` = fast scrub).
    pub fn scrub_velocity(&self) -> f64 {
        self.scrub_velocity_ema
    }

    /// Returns `true` when the smoothed scrub speed exceeds `4.0x` realtime in either direction.
    pub fn is_fast_scrubbing(&self) -> bool {
        self.scrub_velocity_ema.abs() > 4.0
    }

    /// Recommends a decode downscale divisor (`1`, `2`, or `4`) from recent frame time vs. target.
    ///
    /// Returns `1` when paused; otherwise steps `1 -> 2 -> 4` when `avg_frame_ms > target_frame_ms * 1.15`
    /// and steps `4 -> 2 -> 1` when `avg_frame_ms < target_frame_ms * 0.70`.
    pub fn recommend_auto_decode_scale(&self, avg_frame_ms: f64, target_frame_ms: f64) -> u32 {
        if matches!(self.state, PlaybackState::Paused) {
            return 1;
        }
        let current = match self.decode_scale_div {
            4 => 4,
            2 => 2,
            _ => 1,
        };
        if target_frame_ms <= 0.0
            || avg_frame_ms < 0.0
            || !avg_frame_ms.is_finite()
            || !target_frame_ms.is_finite()
        {
            return current;
        }
        if avg_frame_ms > target_frame_ms * 1.15 {
            match current {
                1 => 2,
                _ => 4,
            }
        } else if avg_frame_ms < target_frame_ms * 0.70 {
            match current {
                4 => 2,
                _ => 1,
            }
        } else {
            current
        }
    }

    pub fn audio_meter(&self) -> Arc<AudioMeterState> {
        self.sink.meter()
    }

    pub fn set_preview_muted(&self, muted: bool) {
        self.audio_shared
            .preview_muted
            .store(muted, Ordering::Release);
    }

    pub fn preview_muted(&self) -> bool {
        self.audio_shared.preview_muted.load(Ordering::Acquire)
    }

    pub fn set_effects_bypass(&self, bypass: bool) {
        if self.effects_bypass.swap(bypass, Ordering::AcqRel) != bypass {
            (self.repaint)();
        }
    }

    pub fn effects_bypass(&self) -> bool {
        self.effects_bypass.load(Ordering::Acquire)
    }

    pub fn hw_decode_enabled(&self) -> bool {
        self.hw_decode_enabled
    }

    pub fn set_hw_decode_enabled(&mut self, enabled: bool) {
        if self.hw_decode_enabled == enabled {
            return;
        }
        self.hw_decode_enabled = enabled;
        self.clear_workers_async();
        self.frame_cache.lock().clear_and_bump_epoch();
        self.cached_snapshot = None;
        if !self.caches_released {
            self.schedule_decodes_forced(
                self.playhead,
                matches!(self.state, PlaybackState::Playing { .. }),
            );
        }
    }

    /// Returns the currently active hardware decode backend (or `Cpu` if disabled/unavailable).
    pub fn active_hw_backend(&self) -> HwDecodeBackend {
        if !self.hw_decode_enabled {
            return HwDecodeBackend::Cpu;
        }
        for (worker, _) in self.workers.values() {
            let b = worker.active_backend();
            if b.is_hardware() {
                return b;
            }
        }
        // Workers are open and none succeeded with HW -> CPU fallback is active.
        if self.workers.values().any(|(w, _)| w.pts_index().is_some()) {
            return HwDecodeBackend::Cpu;
        }
        self.preferred_hw_backend
    }

    pub fn use_proxies(&self) -> bool {
        self.use_proxies
    }

    pub fn set_use_proxies(&mut self, enabled: bool) {
        if self.use_proxies == enabled {
            return;
        }
        self.use_proxies = enabled;
        self.clear_workers_async();
        self.pts_indexes.clear();
        self.frame_cache.lock().clear_and_bump_epoch();
        self.cached_snapshot = None;
        if !self.caches_released {
            self.schedule_decodes_forced(
                self.playhead,
                matches!(self.state, PlaybackState::Playing { .. }),
            );
        }
    }

    pub fn set_proxy_path(&mut self, media_id: MediaId, path: Option<PathBuf>) {
        let changed = match path {
            Some(p) => self.proxy_paths.insert(media_id, p.clone()).as_ref() != Some(&p),
            None => self.proxy_paths.remove(&media_id).is_some(),
        };
        if changed && self.use_proxies {
            if let Some((w, _)) = self.workers.remove(&media_id) {
                // Cancel and join synchronously so neither stale frames nor open Windows file
                // handles survive past this single-asset proxy switch/deletion.
                w.cancel();
                drop(w);
            }
            self.pts_indexes.remove(&media_id);
            self.frame_cache.lock().evict_media(media_id);
            self.cached_snapshot = None;
            if !self.caches_released {
                self.schedule_decodes_forced(
                    self.playhead,
                    matches!(self.state, PlaybackState::Playing { .. }),
                );
            }
        }
    }

    pub fn clear_proxy_paths(&mut self) {
        let had_any = !self.proxy_paths.is_empty();
        self.proxy_paths.clear();
        if had_any && self.use_proxies {
            self.clear_workers_async();
            self.pts_indexes.clear();
            self.frame_cache.lock().clear_and_bump_epoch();
            self.cached_snapshot = None;
            if !self.caches_released {
                self.schedule_decodes_forced(
                    self.playhead,
                    matches!(self.state, PlaybackState::Playing { .. }),
                );
            }
        }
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
        self.clear_workers_async();
        self.pts_indexes.clear();
        self.frame_cache.lock().clear_and_bump_epoch();
        self.image_cache.lock().clear();
        self.failed_images.lock().clear();
        self.loading_images.lock().clear();
        self.audio_shared.audio_chunks.lock().clear();
        self.audio_shared.failed_audio.write().clear();
        self.audio_shared.protected_audio.write().clear();
        self.audio_shared.audio_dec_queue.clear_all();
        self.last_decode_schedule = None;
        self.cached_snapshot = None;
        self.caches_released = true;
    }

    fn ensure_active(&mut self) {
        if self.caches_released {
            self.caches_released = false;
            let proj = Arc::clone(&self.project.read());
            self.sync_workers_with_project(&proj);
        }
    }

    #[inline]
    fn decode_schedule_key(&self, t: Time) -> (u64, i64, u32) {
        let fps = self.project.read().settings.fps;
        let frame_idx = t.to_frame_floor(fps);
        let rate_bits = match self.state {
            PlaybackState::Playing { rate } => {
                if rate == 0.0 {
                    0
                } else {
                    rate.to_bits()
                }
            }
            PlaybackState::Paused | PlaybackState::Scrubbing => 0,
        };
        (self.project_gen, frame_idx, rate_bits)
    }

    #[inline]
    fn schedule_decodes_forced(&mut self, t: Time, prefetch: bool) {
        let key = self.decode_schedule_key(t);
        self.last_decode_schedule = Some(key);
        self.schedule_decodes(t, prefetch);
    }

    #[inline]
    fn schedule_decodes_throttled(&mut self, t: Time, prefetch: bool) {
        let key = self.decode_schedule_key(t);
        if self.last_decode_schedule == Some(key) {
            return;
        }
        self.last_decode_schedule = Some(key);
        self.schedule_decodes(t, prefetch);
    }

    /// Fast path for inspector property edits (transform, opacity, color, gain, pan) that do not
    /// add/remove clips or media assets: swaps the project snapshot without scanning tracks or
    /// touching filesystem metadata, and only schedules decodes if an opacity/transform change
    /// newly exposes an un-loaded lower layer.
    pub fn sync_clip_props(&mut self, project: &Project) {
        if self.caches_released {
            self.sync_project(project);
            return;
        }
        let next = Arc::new(project.clone());
        {
            let mut guard = self.project.write();
            *guard = next;
        }
        self.project_gen = self.project_gen.wrapping_add(1);
        self.cached_snapshot = None;

        let mut needs_decode = false;
        let active_layers = project.timeline.active_video_layers_at(self.playhead);
        for layer in active_layers.iter().rev() {
            let mut check_clip = |clip: &kadr_core::Clip| -> bool {
                let Some(asset) = project.media.get(clip.source) else {
                    return false;
                };
                if asset.is_image {
                    if self.missing_media.contains(&asset.id)
                        || self.failed_images.lock().contains(&asset.id)
                    {
                        return false;
                    }
                    if !self.image_cache.lock().contains_key(&asset.id) {
                        needs_decode = true;
                    }
                } else if asset.video.is_some() {
                    if !self.has_playable_video_source(asset.id) {
                        return false;
                    }
                    if !self.workers.contains_key(&asset.id) {
                        needs_decode = true;
                    }
                }
                self.is_opaque_fullscreen_clip(clip, asset, &project.settings, self.playhead)
            };
            match &layer.source {
                ActiveVideoSource::Single { clip, .. } => {
                    if check_clip(clip) {
                        break;
                    }
                }
                ActiveVideoSource::Transition {
                    left_clip,
                    right_clip,
                    ..
                } => {
                    let _ = check_clip(left_clip);
                    let _ = check_clip(right_clip);
                }
            }
        }
        if needs_decode {
            self.schedule_decodes_forced(
                self.playhead,
                matches!(self.state, PlaybackState::Playing { .. }),
            );
        }
    }

    pub fn sync_project(&mut self, project: &Project) {
        self.caches_released = false;
        let next = Arc::new(project.clone());
        {
            let mut guard = self.project.write();
            *guard = next;
        }
        self.project_gen = self.project_gen.wrapping_add(1);
        self.cached_snapshot = None;
        self.sync_workers_with_project(project);
        self.schedule_decodes_forced(
            self.playhead,
            matches!(self.state, PlaybackState::Playing { .. }),
        );
    }

    fn sync_workers_with_project(&mut self, proj: &Project) {
        // Refresh cached offline/missing asset set once per project sync (avoids per-tick stat()).
        self.missing_media.clear();
        for asset in proj.media.assets.values() {
            if !asset.path.is_file() {
                self.missing_media.insert(asset.id);
            }
        }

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

        self.proxy_paths
            .retain(|id, _| proj.media.get(*id).is_some());
        self.failed_images.lock().clear();
        self.retain_workers_async(&used_video);
        self.pts_indexes.retain(|id, _| used_video.contains(id));
        self.image_cache
            .lock()
            .retain(|id| used_images.contains(id));
        self.frame_cache.lock().retain_media(&used_video);
        self.audio_shared
            .audio_chunks
            .lock()
            .retain_media(&used_audio);
        self.audio_shared.failed_audio.write().clear();
        self.audio_shared.audio_dec_queue.retain_media(used_audio);
    }

    pub fn play(&mut self) {
        self.last_scrub_target = None;
        self.scrub_velocity_ema = 0.0;
        self.shuttle(1.0);
    }

    pub fn pause(&mut self) {
        self.state = PlaybackState::Paused;
        self.last_decode_schedule = None;
        self.last_scrub_target = None;
        self.scrub_velocity_ema = 0.0;
        self.play_origin_instant = None;
        self.audio_shared
            .playing_unity
            .store(false, Ordering::Release);
        self.sink.set_playing(false);
        self.audio_shared.protected_audio.write().clear();
        self.audio_shared.notify_feed();
    }

    pub fn toggle_play(&mut self) {
        match self.state {
            PlaybackState::Playing { .. } => self.pause(),
            PlaybackState::Paused | PlaybackState::Scrubbing => self.play(),
        }
    }

    pub fn shuttle(&mut self, rate: f32) {
        if !rate.is_finite() || rate == 0.0 {
            self.pause();
            return;
        }
        self.ensure_active();
        let dur = self.project.read().timeline.duration();
        if rate > 0.0 && self.playhead >= dur && dur > Time::ZERO {
            self.playhead = Time::ZERO;
        }
        let unity = (rate - 1.0).abs() < 1e-4;
        self.state = PlaybackState::Playing { rate };
        self.last_scrub_target = None;
        self.scrub_velocity_ema = 0.0;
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
        self.audio_shared.notify_feed();
        self.schedule_decodes_forced(self.playhead, true);
        (self.repaint)();
    }

    pub fn seek(&mut self, t: Time) {
        if !matches!(self.state, PlaybackState::Scrubbing) {
            self.last_scrub_target = None;
            self.scrub_velocity_ema = 0.0;
        }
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
        self.audio_shared.notify_feed();
        self.schedule_decodes_forced(clamped, matches!(self.state, PlaybackState::Playing { .. }));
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
        let now = Instant::now();
        self.state = PlaybackState::Scrubbing;
        self.seek(t);
        let target = self.playhead;
        if let Some((prev_t, prev_instant)) = self.last_scrub_target {
            let dt = now.duration_since(prev_instant).as_secs_f64();
            if dt <= 0.0 || dt > 0.5 {
                self.scrub_velocity_ema = 0.0;
            } else {
                let raw_rate = (target.as_secs_f64() - prev_t.as_secs_f64()) / dt;
                if raw_rate.is_finite() {
                    // Exponential moving average (alpha = 0.35) for smooth scrub speed tracking.
                    const ALPHA: f64 = 0.35;
                    self.scrub_velocity_ema = if self.scrub_velocity_ema == 0.0 {
                        raw_rate
                    } else {
                        ALPHA * raw_rate + (1.0 - ALPHA) * self.scrub_velocity_ema
                    };
                } else {
                    self.scrub_velocity_ema = 0.0;
                }
            }
        } else {
            self.scrub_velocity_ema = 0.0;
        }
        self.last_scrub_target = Some((target, now));
    }

    pub fn end_scrub(&mut self) {
        self.state = PlaybackState::Paused;
        self.last_scrub_target = None;
        self.scrub_velocity_ema = 0.0;
        let proj = Arc::clone(&self.project.read());
        self.prefetch_audio_around(&proj, self.playhead);
    }

    /// Advances the playback clock and returns `true` if the visual frame or playhead changed.
    pub fn tick(&mut self) -> bool {
        self.tick_and_snapshot().0
    }

    /// Advances the playback clock and returns `(changed, resolved_frame_set)` in a single
    /// `snapshot_layers()` pass, reusing a cached snapshot in `O(1)` when playhead, project,
    /// and frame/image caches are unchanged.
    pub fn tick_and_snapshot(&mut self) -> (bool, ResolvedFrameSet) {
        if self
            .last_scrub_target
            .is_some_and(|(_, t0)| t0.elapsed().as_secs_f64() > 0.5)
        {
            self.last_scrub_target = None;
            self.scrub_velocity_ema = 0.0;
        }
        self.sink.advance();
        self.evict_idle_workers();
        let mut changed = false;

        if let PlaybackState::Playing { rate } = self.state {
            let unity = (rate - 1.0).abs() < 1e-4;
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

            if dur == Time::ZERO {
                if self.playhead != Time::ZERO {
                    self.playhead = Time::ZERO;
                    changed = true;
                }
                self.pause();
            } else if rate > 0.0 && next_t >= dur {
                self.playhead = dur;
                self.pause();
                changed = true;
            } else if rate < 0.0 && next_t <= Time::ZERO {
                self.playhead = Time::ZERO;
                self.pause();
                changed = true;
            } else if next_t != self.playhead {
                self.playhead = next_t;
                self.schedule_decodes_throttled(next_t, true);
                changed = true;
            }
        }

        let v_gen = self.video_cache_gen.load(Ordering::Acquire);
        let i_gen = self.image_cache_gen.load(Ordering::Acquire);
        let bypass = self.effects_bypass();
        let bypass_disabled = self
            .cached_snapshot
            .as_ref()
            .is_some_and(|(_, _, _, _, cached_bypass, _)| *cached_bypass && !bypass);
        if let Some((cached_ph, cached_pg, cached_vg, cached_ig, cached_bypass, cached_set)) =
            &self.cached_snapshot
            && *cached_ph == self.playhead
            && *cached_pg == self.project_gen
            && *cached_vg == v_gen
            && *cached_ig == i_gen
            && *cached_bypass == bypass
        {
            return (changed, cached_set.clone());
        }
        if bypass_disabled && !self.caches_released {
            self.schedule_decodes_forced(
                self.playhead,
                matches!(self.state, PlaybackState::Playing { .. }),
            );
        }

        let resolved = self.snapshot_layers_with_bypass(bypass);
        if resolved.content_hash != self.last_resolved_hash {
            self.last_resolved_hash = resolved.content_hash;
            changed = true;
        }
        self.cached_snapshot = Some((
            self.playhead,
            self.project_gen,
            v_gen,
            i_gen,
            bypass,
            resolved.clone(),
        ));
        (changed, resolved)
    }
}

impl Drop for PlaybackEngine {
    fn drop(&mut self) {
        // Bump cache_epoch before closing channels so kadr-img-loader and kadr-audio-dec skip
        // any queued disk decodes immediately instead of blocking shutdown.
        self.cache_epoch.fetch_add(1, Ordering::AcqRel);
        self.audio_shared.quit.store(true, Ordering::Release);
        self.audio_shared.notify_feed();
        self.audio_shared.audio_dec_queue.quit();
        self.sink.set_playing(false);
        self.clear_workers_async();
        drop(self.reaper_tx.take());
        drop(self.img_loader_tx.take());
        if let Some(h) = self.audio_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.audio_dec_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.img_loader_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.reaper_thread.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kadr_core::{ColorInfo, PixelFormat};

    #[test]
    fn hash_clip_visuals_normalizes_negative_zero() {
        let frame = Arc::new(VideoFrame {
            frame_id: 1,
            width: 16,
            height: 16,
            pts: Time::ZERO,
            format: PixelFormat::Rgba8,
            color: ColorInfo::default(),
            planes: Vec::new(),
        });
        let pos = ResolvedClip {
            frame: Arc::clone(&frame),
            transform: Transform {
                x: 0.0,
                y: 0.0,
                scale_x: 1.0,
                scale_y: 1.0,
                rotation_deg: 0.0,
            },
            base_rotation_deg: 0,
            opacity: 1.0,
            color_adjust: (0.0, 1.0, 1.0),
            effects: ClipEffectsParams::default(),
        };
        let neg = ResolvedClip {
            frame,
            transform: Transform {
                x: -0.0,
                y: -0.0,
                scale_x: 1.0,
                scale_y: 1.0,
                rotation_deg: -0.0,
            },
            base_rotation_deg: 0,
            opacity: 1.0,
            color_adjust: (-0.0, 1.0, 1.0),
            effects: ClipEffectsParams {
                vignette: -0.0,
                temperature: -0.0,
                tint: -0.0,
                crop_left: -0.0,
                crop_right: -0.0,
                crop_top: -0.0,
                crop_bottom: -0.0,
                hue_shift_deg: -0.0,
                blur_radius: -0.0,
                sharpen_amount: -0.0,
                lift: [-0.0, -0.0, -0.0],
                ..Default::default()
            },
        };
        assert_eq!(hash_clip_visuals(42, &pos), hash_clip_visuals(42, &neg));
    }

    #[test]
    fn hash_clip_visuals_canonicalizes_nan_and_tracks_all_effects() {
        let frame = Arc::new(VideoFrame {
            frame_id: 2,
            width: 16,
            height: 16,
            pts: Time::ZERO,
            format: PixelFormat::Rgba8,
            color: ColorInfo::default(),
            planes: Vec::new(),
        });
        let base = ResolvedClip {
            frame: Arc::clone(&frame),
            transform: Transform::default(),
            base_rotation_deg: 0,
            opacity: 1.0,
            color_adjust: (0.0, 1.0, 1.0),
            effects: ClipEffectsParams::default(),
        };
        let mut nan_a = base.clone();
        nan_a.effects.vignette = f32::from_bits(0x7fc0_0001);
        let mut nan_b = base.clone();
        nan_b.effects.vignette = -f32::NAN;
        assert_eq!(hash_clip_visuals(7, &nan_a), hash_clip_visuals(7, &nan_b));

        let mut modified = base.clone();
        modified.effects.blur_radius = 2.5;
        assert_ne!(hash_clip_visuals(7, &base), hash_clip_visuals(7, &modified));
    }

    #[test]
    fn hash_clip_visuals_avoids_field_swap_and_cancellation_collisions() {
        let frame = Arc::new(VideoFrame {
            frame_id: 3,
            width: 16,
            height: 16,
            pts: Time::ZERO,
            format: PixelFormat::Rgba8,
            color: ColorInfo::default(),
            planes: Vec::new(),
        });
        let mut a = ResolvedClip {
            frame: Arc::clone(&frame),
            transform: Transform::default(),
            base_rotation_deg: 0,
            opacity: 1.0,
            color_adjust: (0.0, 1.0, 1.0),
            effects: ClipEffectsParams::default(),
        };
        let mut b = a.clone();
        a.effects.crop_left = 0.25;
        a.effects.crop_right = 0.1;
        b.effects.crop_left = 0.1;
        b.effects.crop_right = 0.25;
        assert_ne!(hash_clip_visuals(0, &a), hash_clip_visuals(0, &b));

        // Flipping a single input bit in mix64 must produce widespread bit differences.
        let h0 = mix64(0, 0);
        let h1 = mix64(0, 1);
        assert!((h0 ^ h1).count_ones() >= 16);
    }
}

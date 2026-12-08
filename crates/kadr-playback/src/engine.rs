use kadr_audio::{AudioSink, CpalSink, NullSink, render_timeline_audio_block};
use kadr_core::{ActiveVideoSource, MediaId, Project, Time, Transform, TransitionKind, VideoFrame};
use kadr_media::{
    DEFAULT_CACHE_MAX_BYTES, FrameCache, RepaintCallback, VideoDecoderWorker,
    decode_audio_full_i16, load_image_frame,
};
use kadr_render::{LayerClipInput, RenderLayer};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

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

struct AudioSharedState {
    project: Arc<RwLock<Project>>,
    /// Compact `i16` stereo PCM (half the RAM of `f32`) loaded only for timeline-referenced audio.
    pcm_cache: Arc<Mutex<HashMap<MediaId, Arc<Vec<i16>>>>>,
    loading_audio: Mutex<HashSet<MediaId>>,
    feed_sample: AtomicU64,
    playing_unity: AtomicBool,
    quit: AtomicBool,
    sample_rate: u32,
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
    caches_released: bool,

    project: Arc<RwLock<Project>>,
    frame_cache: Arc<Mutex<FrameCache>>,
    image_cache: Arc<Mutex<HashMap<MediaId, Arc<VideoFrame>>>>,
    loading_images: Arc<Mutex<HashSet<MediaId>>>,
    workers: HashMap<MediaId, VideoDecoderWorker>,
    repaint: RepaintCallback,

    sink: Box<dyn AudioSink>,
    audio_shared: Arc<AudioSharedState>,
    audio_thread: Option<JoinHandle<()>>,
}

impl PlaybackEngine {
    pub fn with_default_audio_or_null(project: Project, repaint: RepaintCallback) -> Self {
        let sr = project.settings.sample_rate;
        let sink: Box<dyn AudioSink> = match CpalSink::new(sr) {
            Ok(s) => Box::new(s),
            Err(e) => {
                tracing::info!("using NullSink audio fallback ({e})");
                Box::new(NullSink::new(sr))
            }
        };
        Self::new(project, sink, repaint)
    }

    pub fn new(project: Project, mut sink: Box<dyn AudioSink>, repaint: RepaintCallback) -> Self {
        let sample_rate = sink.sample_rate();
        let producer = sink.take_producer();
        let project_arc = Arc::new(RwLock::new(project));
        let pcm_cache = Arc::new(Mutex::new(HashMap::new()));

        let audio_shared = Arc::new(AudioSharedState {
            project: Arc::clone(&project_arc),
            pcm_cache: Arc::clone(&pcm_cache),
            loading_audio: Mutex::new(HashSet::new()),
            feed_sample: AtomicU64::new(0),
            playing_unity: AtomicBool::new(false),
            quit: AtomicBool::new(false),
            sample_rate,
            reset_generation: AtomicU32::new(0),
        });

        let audio_thread = producer.map(|mut prod| {
            let shared = Arc::clone(&audio_shared);
            thread::Builder::new()
                .name("kadr-audio-feed".into())
                .spawn(move || {
                    const BLOCK_FRAMES: usize = 512;
                    let mut mix_buf = vec![0.0_f32; BLOCK_FRAMES * 2];
                    while !shared.quit.load(Ordering::Acquire) {
                        if !shared.playing_unity.load(Ordering::Acquire) {
                            thread::sleep(Duration::from_millis(8));
                            continue;
                        }
                        if prod.slots() < BLOCK_FRAMES * 2 {
                            thread::sleep(Duration::from_millis(4));
                            continue;
                        }
                        let gen_before = shared.reset_generation.load(Ordering::Acquire);
                        let start_sample = shared.feed_sample.load(Ordering::Acquire);
                        {
                            let proj = shared.project.read().unwrap();
                            let pcm_map = shared.pcm_cache.lock().unwrap();
                            render_timeline_audio_block(
                                &proj.timeline,
                                shared.sample_rate,
                                start_sample,
                                BLOCK_FRAMES,
                                |id| pcm_map.get(&id).map(|v| v.as_slice()),
                                &mut mix_buf,
                            );
                        }
                        // Discard block if seek/shuttle bumped reset_generation while mixing.
                        if shared.reset_generation.load(Ordering::Acquire) != gen_before
                            || !shared.playing_unity.load(Ordering::Acquire)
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
            caches_released: false,
            project: project_arc,
            frame_cache: Arc::new(Mutex::new(FrameCache::new(DEFAULT_CACHE_MAX_BYTES))),
            image_cache: Arc::new(Mutex::new(HashMap::new())),
            loading_images: Arc::new(Mutex::new(HashSet::new())),
            workers: HashMap::new(),
            repaint,
            sink,
            audio_shared,
            audio_thread,
        };
        let initial_proj = engine.project.read().unwrap().clone();
        engine.sync_workers_with_project(&initial_proj);
        engine.schedule_decodes(Time::ZERO, false);
        engine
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

    /// Pauses playback and releases decoded frame/image/audio caches and video decoder workers
    /// before starting an export, avoiding double RAM usage during rendering.
    pub fn release_caches_for_export(&mut self) {
        self.pause();
        self.workers.clear();
        self.frame_cache.lock().unwrap().clear();
        self.image_cache.lock().unwrap().clear();
        self.audio_shared.pcm_cache.lock().unwrap().clear();
        self.caches_released = true;
    }

    fn ensure_active(&mut self) {
        if self.caches_released {
            self.caches_released = false;
            let proj = self.project.read().unwrap().clone();
            self.sync_workers_with_project(&proj);
        }
    }

    pub fn sync_project(&mut self, project: &Project) {
        self.caches_released = false;
        {
            let mut guard = self.project.write().unwrap();
            *guard = project.clone();
        }
        self.sync_workers_with_project(project);
        self.schedule_decodes(
            self.playhead,
            matches!(self.state, PlaybackState::Playing { .. }),
        );
    }

    fn sync_workers_with_project(&mut self, proj: &Project) {
        // Only spawn decoders and load image/audio caches for assets actually placed on the timeline.
        // Assets sitting unused in the Media Pool consume zero playback RAM or decoder threads.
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
        self.image_cache
            .lock()
            .unwrap()
            .retain(|id, _| used_images.contains(id));
        self.frame_cache.lock().unwrap().retain_media(&used_video);
        self.audio_shared
            .pcm_cache
            .lock()
            .unwrap()
            .retain(|id, _| used_audio.contains(id));

        for &id in &used_images {
            let Some(asset) = proj.media.get(id) else {
                continue;
            };
            let already = self.image_cache.lock().unwrap().contains_key(&id);
            if !already {
                let mut loading = self.loading_images.lock().unwrap();
                if loading.insert(id) {
                    let image_cache = Arc::clone(&self.image_cache);
                    let loading_images = Arc::clone(&self.loading_images);
                    let proj_arc = Arc::clone(&self.project);
                    let path = asset.path.clone();
                    let repaint = Arc::clone(&self.repaint);
                    rayon::spawn(move || {
                        if let Ok(vf) = load_image_frame(&path) {
                            let still_used = {
                                let p = proj_arc.read().unwrap();
                                p.media.get(id).is_some()
                                    && p.timeline
                                        .video_tracks
                                        .iter()
                                        .any(|t| t.clips.iter().any(|c| c.source == id))
                            };
                            if still_used {
                                image_cache.lock().unwrap().insert(id, vf);
                                (repaint)();
                            }
                        }
                        loading_images.lock().unwrap().remove(&id);
                    });
                }
            }
        }

        for &id in &used_video {
            if self.workers.contains_key(&id) {
                continue;
            }
            if let Some(asset) = proj.media.get(id)
                && let Some(v) = &asset.video
            {
                let worker = VideoDecoderWorker::spawn(
                    asset.id,
                    asset.path.clone(),
                    v.stream_index.0,
                    Arc::clone(&self.frame_cache),
                    Arc::clone(&self.repaint),
                );
                self.workers.insert(asset.id, worker);
            }
        }

        for &id in &used_audio {
            let Some(asset) = proj.media.get(id) else {
                continue;
            };
            let Some(a) = &asset.audio else {
                continue;
            };
            let already = self
                .audio_shared
                .pcm_cache
                .lock()
                .unwrap()
                .contains_key(&id);
            if !already {
                let mut loading = self.audio_shared.loading_audio.lock().unwrap();
                if loading.insert(id) {
                    let shared = Arc::clone(&self.audio_shared);
                    let path = asset.path.clone();
                    let sidx = a.stream_index.0;
                    let repaint = Arc::clone(&self.repaint);
                    rayon::spawn(move || {
                        if let Ok(pcm) = decode_audio_full_i16(&path, sidx, shared.sample_rate) {
                            let still_used = {
                                let p = shared.project.read().unwrap();
                                p.media.get(id).is_some()
                                    && p.timeline
                                        .audio_tracks
                                        .iter()
                                        .any(|t| t.clips.iter().any(|c| c.source == id))
                            };
                            if still_used {
                                shared.pcm_cache.lock().unwrap().insert(id, Arc::new(pcm));
                                (repaint)();
                            }
                        }
                        shared.loading_audio.lock().unwrap().remove(&id);
                    });
                }
            }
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
        let dur = self.project.read().unwrap().timeline.duration();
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
        let dur = self.project.read().unwrap().timeline.duration();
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
        let fps = self.project.read().unwrap().settings.fps;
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
        self.sink.advance();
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
            let dur = self.project.read().unwrap().timeline.duration();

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
        changed
    }

    fn schedule_decodes(&self, t: Time, prefetch: bool) {
        let proj = self.project.read().unwrap();
        let fps = proj.settings.fps;
        let step = Time::frame_duration(fps);
        let rate = match self.state {
            PlaybackState::Playing { rate } => rate,
            _ => 1.0,
        };

        let mut urgent_by_media: HashMap<MediaId, Vec<Time>> = HashMap::new();
        let mut prefetch_by_media: HashMap<MediaId, Vec<Time>> = HashMap::new();

        for layer in proj.timeline.active_video_layers_at(t) {
            match layer.source {
                ActiveVideoSource::Single { clip, source_time } => {
                    urgent_by_media
                        .entry(clip.source)
                        .or_default()
                        .push(source_time);
                    if prefetch {
                        let pref_list = prefetch_by_media.entry(clip.source).or_default();
                        for k in 1..=4 {
                            let dt = Time((step.0 as f64 * k as f64 * rate as f64) as i64);
                            pref_list.push(clip.timeline_to_source(t + dt).max(Time::ZERO));
                        }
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

        for (media_id, times) in urgent_by_media {
            if let Some(worker) = self.workers.get(&media_id) {
                worker.request_frames(&times);
                if let Some(pref) = prefetch_by_media.get(&media_id) {
                    worker.request_prefetch(pref);
                }
            }
        }
    }

    /// Snapshots `Arc<VideoFrame>`s for the current playhead without holding locks during GPU passes.
    pub fn snapshot_layers(&self) -> ResolvedFrameSet {
        let proj = self.project.read().unwrap();
        let mut fc = self.frame_cache.lock().unwrap();
        let img_cache = self.image_cache.lock().unwrap();
        let mut layers = Vec::new();
        let mut hash: u64 = self.playhead.0 as u64;

        let mut resolve_clip = |clip: &kadr_core::Clip, src_t: Time| -> Option<ResolvedClip> {
            let asset = proj.media.get(clip.source)?;
            let base_rot = asset.video.as_ref().map(|v| v.rotation_deg).unwrap_or(0);
            let frame = if asset.is_image {
                img_cache.get(&clip.source).cloned()?
            } else {
                let target_pts = self
                    .workers
                    .get(&clip.source)
                    .and_then(|w| w.pts_index())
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

        for layer in proj.timeline.active_video_layers_at(self.playhead) {
            match layer.source {
                ActiveVideoSource::Single { clip, source_time } => {
                    if let Some(rc) = resolve_clip(clip, source_time) {
                        hash = hash.wrapping_mul(1315423911) ^ (rc.frame.pts.0 as u64);
                        hash = hash.rotate_left(7) ^ (Arc::as_ptr(&rc.frame) as usize as u64);
                        layers.push(ResolvedLayer::Single(rc));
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

        ResolvedFrameSet {
            layers,
            content_hash: hash,
        }
    }
}

impl Drop for PlaybackEngine {
    fn drop(&mut self) {
        self.audio_shared.quit.store(true, Ordering::Release);
        self.sink.set_playing(false);
        if let Some(h) = self.audio_thread.take() {
            let _ = h.join();
        }
    }
}

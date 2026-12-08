use kadr_audio::{AudioSink, CpalSink, NullSink, render_timeline_audio_block};
use kadr_core::{ActiveVideoSource, MediaId, Project, Time, Transform, TransitionKind, VideoFrame};
use kadr_media::{
    DEFAULT_CACHE_MAX_BYTES, FrameCache, RepaintCallback, VideoDecoderWorker, decode_audio_full,
    load_image_frame,
};
use kadr_render::{LayerClipInput, RenderLayer};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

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
    /// Fingerprints `(pts_ticks, ptr)` used to detect when newly decoded frames arrive.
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
    pcm_cache: Arc<Mutex<HashMap<MediaId, Arc<Vec<f32>>>>>,
    loading_audio: Mutex<HashSet<MediaId>>,
    feed_sample: AtomicU64,
    playing_unity: AtomicBool,
    quit: AtomicBool,
    sample_rate: u32,
    /// Bumped whenever seek/scrub moves audio position.
    reset_generation: AtomicU32,
}

pub struct PlaybackEngine {
    state: PlaybackState,
    playhead: Time,
    play_origin_time: Time,
    play_origin_sample: u64,
    last_resolved_hash: u64,

    project: Arc<RwLock<Project>>,
    frame_cache: Arc<Mutex<FrameCache>>,
    image_cache: HashMap<MediaId, Arc<VideoFrame>>,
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
                    let mut last_gen = shared.reset_generation.load(Ordering::Acquire);
                    while !shared.quit.load(Ordering::Acquire) {
                        let cur_gen = shared.reset_generation.load(Ordering::Acquire);
                        if cur_gen != last_gen {
                            last_gen = cur_gen;
                        }
                        if !shared.playing_unity.load(Ordering::Acquire) {
                            thread::sleep(Duration::from_millis(8));
                            continue;
                        }
                        if prod.slots() < BLOCK_FRAMES * 2 {
                            thread::sleep(Duration::from_millis(4));
                            continue;
                        }
                        let start_sample = shared
                            .feed_sample
                            .fetch_add(BLOCK_FRAMES as u64, Ordering::Relaxed);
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
                        for &s in &mix_buf {
                            if prod.push(s).is_err() {
                                break;
                            }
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
            last_resolved_hash: 0,
            project: project_arc,
            frame_cache: Arc::new(Mutex::new(FrameCache::new(DEFAULT_CACHE_MAX_BYTES))),
            image_cache: HashMap::new(),
            workers: HashMap::new(),
            repaint,
            sink,
            audio_shared,
            audio_thread,
        };
        engine.sync_workers_with_project();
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

    pub fn sync_project(&mut self, project: &Project) {
        {
            let mut guard = self.project.write().unwrap();
            *guard = project.clone();
        }
        self.sync_workers_with_project();
        self.schedule_decodes(
            self.playhead,
            matches!(self.state, PlaybackState::Playing { .. }),
        );
    }

    fn sync_workers_with_project(&mut self) {
        let proj = self.project.read().unwrap().clone();
        let active_ids: HashSet<MediaId> = proj.media.assets.keys().copied().collect();
        self.workers.retain(|id, _| active_ids.contains(id));
        self.image_cache.retain(|id, _| active_ids.contains(id));

        for asset in proj.media.assets.values() {
            if asset.is_image {
                if !self.image_cache.contains_key(&asset.id)
                    && let Ok(vf) = load_image_frame(&asset.path)
                {
                    self.image_cache.insert(asset.id, vf);
                }
            } else if let Some(v) = &asset.video
                && !self.workers.contains_key(&asset.id)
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

            if let Some(a) = &asset.audio {
                let already = self
                    .audio_shared
                    .pcm_cache
                    .lock()
                    .unwrap()
                    .contains_key(&asset.id);
                if !already {
                    let mut loading = self.audio_shared.loading_audio.lock().unwrap();
                    if loading.insert(asset.id) {
                        let shared = Arc::clone(&self.audio_shared);
                        let id = asset.id;
                        let path = asset.path.clone();
                        let sidx = a.stream_index.0;
                        let repaint = Arc::clone(&self.repaint);
                        thread::spawn(move || {
                            if let Ok(pcm) = decode_audio_full(&path, sidx, shared.sample_rate) {
                                shared.pcm_cache.lock().unwrap().insert(id, Arc::new(pcm));
                                (repaint)();
                            }
                            shared.loading_audio.lock().unwrap().remove(&id);
                        });
                    }
                }
            }
        }
    }

    pub fn play(&mut self) {
        self.shuttle(1.0);
    }

    pub fn pause(&mut self) {
        self.state = PlaybackState::Paused;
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
        let dur = self.project.read().unwrap().timeline.duration();
        if rate > 0.0 && self.playhead >= dur && dur > Time::ZERO {
            self.playhead = Time::ZERO;
        }
        self.state = PlaybackState::Playing { rate };
        let start_sample = (self.playhead.as_secs_f64() * self.sink.sample_rate() as f64)
            .round()
            .max(0.0) as u64;
        self.sink.reset_clock(0);
        self.play_origin_time = self.playhead;
        self.play_origin_sample = 0;
        self.audio_shared
            .feed_sample
            .store(start_sample, Ordering::Release);
        self.audio_shared
            .reset_generation
            .fetch_add(1, Ordering::AcqRel);
        let unity = (rate - 1.0).abs() < 0.01;
        self.audio_shared
            .playing_unity
            .store(unity, Ordering::Release);
        self.sink.set_playing(true);
        self.schedule_decodes(self.playhead, true);
        (self.repaint)();
    }

    pub fn seek(&mut self, t: Time) {
        let dur = self.project.read().unwrap().timeline.duration();
        let clamped = Time(t.0.clamp(0, dur.0.max(0)));
        self.playhead = clamped;
        self.play_origin_time = clamped;
        let sample = (clamped.as_secs_f64() * self.sink.sample_rate() as f64)
            .round()
            .max(0.0) as u64;
        self.sink.reset_clock(0);
        self.play_origin_sample = 0;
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
            let played = self
                .sink
                .played_samples()
                .saturating_sub(self.play_origin_sample);
            let delta_secs = (played as f64 / self.sink.sample_rate() as f64) * rate as f64;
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

        for layer in proj.timeline.active_video_layers_at(t) {
            match layer.source {
                ActiveVideoSource::Single { clip, source_time } => {
                    if let Some(worker) = self.workers.get(&clip.source) {
                        worker.request_frame(source_time);
                        if prefetch {
                            let pref: Vec<Time> = (1..=4)
                                .map(|k| {
                                    let dt = Time((step.0 as f64 * k as f64 * rate as f64) as i64);
                                    clip.timeline_to_source(t + dt).max(Time::ZERO)
                                })
                                .collect();
                            worker.request_prefetch(&pref);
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
                    if let Some(w) = self.workers.get(&left_clip.source) {
                        w.request_frame(left_source_time);
                    }
                    if let Some(w) = self.workers.get(&right_clip.source) {
                        w.request_frame(right_source_time);
                    }
                }
            }
        }
    }

    /// Snapshots `Arc<VideoFrame>`s for the current playhead without holding locks during GPU passes.
    pub fn snapshot_layers(&self) -> ResolvedFrameSet {
        let proj = self.project.read().unwrap();
        let fc = self.frame_cache.lock().unwrap();
        let mut layers = Vec::new();
        let mut hash: u64 = self.playhead.0 as u64;

        let resolve_clip = |clip: &kadr_core::Clip, src_t: Time| -> Option<ResolvedClip> {
            let asset = proj.media.get(clip.source)?;
            let base_rot = asset.video.as_ref().map(|v| v.rotation_deg).unwrap_or(0);
            let frame = if asset.is_image {
                self.image_cache.get(&clip.source).cloned()?
            } else {
                let target_pts = self
                    .workers
                    .get(&clip.source)
                    .and_then(|w| w.pts_index())
                    .and_then(|idx| idx.frame_at(src_t))
                    .map(|e| e.pts)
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
                                ^ (r.frame.pts.0 as u64);
                            layers.push(ResolvedLayer::Transition {
                                left: l,
                                right: r,
                                progress,
                                kind,
                            });
                        }
                        (Some(l), None) => layers.push(ResolvedLayer::Single(l)),
                        (None, Some(r)) => layers.push(ResolvedLayer::Single(r)),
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

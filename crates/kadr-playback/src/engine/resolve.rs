use super::caches::{AudioChunkReq, ImageLoadReq};
use super::{
    AUDIO_CHUNK_SECS, PlaybackEngine, PlaybackState, ResolvedClip, ResolvedFrameSet, ResolvedLayer,
    f32_canonical_bits, hash_clip_visuals,
};
use kadr_core::{
    ActiveVideoSource, BlendMode, ClipEffectsParams, MediaId, Project, Time, Transform,
};
use kadr_media::VideoDecoderWorker;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const IDLE_WORKER_EVICT_SECS: u64 = 15;

impl PlaybackEngine {
    #[inline]
    pub(super) fn has_playable_video_source(&self, media_id: MediaId) -> bool {
        !self.missing_media.contains(&media_id)
            || (self.use_proxies && self.proxy_paths.get(&media_id).is_some_and(|p| p.is_file()))
    }

    #[inline]
    pub(super) fn is_opaque_fullscreen_clip(
        &self,
        clip: &kadr_core::Clip,
        asset: &kadr_core::MediaAsset,
        settings: &kadr_core::SequenceSettings,
        timeline_t: Time,
    ) -> bool {
        // Offline / missing media on an upper track cannot occlude lower tracks unless a ready
        // local proxy is active. Be conservative about pre-decode occlusion when a proxy is active
        // because proxy dimensions can differ from the original asset's metadata.
        if self.use_proxies && self.proxy_paths.contains_key(&asset.id) {
            return false;
        }
        if self.missing_media.contains(&asset.id) || asset.is_image {
            return false;
        }
        let Some(v) = &asset.video else {
            return false;
        };
        let local_t = timeline_t - clip.timeline_start;
        let opacity = clip.eval_opacity(local_t);
        if !opacity.is_finite() || opacity < 1.0 - 1e-4 {
            return false;
        }
        if !self.effects_bypass() {
            let effects = clip.effects_params();
            if effects.has_crop()
                || effects.blend_mode != BlendMode::Normal
                || effects.chroma_key_enabled
            {
                return false;
            }
        }
        let transform = clip.eval_transform(local_t);
        is_opaque_fullscreen_rect(
            transform,
            opacity,
            false,
            v.width,
            v.height,
            v.rotation_deg,
            settings,
        )
    }

    pub(super) fn retire_worker(&mut self, id: MediaId, worker: VideoDecoderWorker) {
        if let Some(idx) = worker.pts_index() {
            self.pts_indexes.insert(id, idx);
        }
        worker.cancel();
        if let Some(tx) = &self.reaper_tx {
            let _ = tx.try_send(worker);
        }
    }

    pub(super) fn clear_workers_async(&mut self) {
        let drained: Vec<(MediaId, (VideoDecoderWorker, Instant))> = self.workers.drain().collect();
        for (id, (w, _)) in drained {
            if let Some(idx) = w.pts_index() {
                self.pts_indexes.insert(id, idx);
            }
            // Cancel every evicted worker immediately before handing it to the sequential reaper
            // so in-flight decodes stop touching FrameCache right away.
            w.cancel();
            if let Some(tx) = &self.reaper_tx {
                let _ = tx.try_send(w);
            } else {
                drop(w);
            }
        }
    }

    pub(super) fn retain_workers_async(&mut self, keep: &HashSet<MediaId>) {
        let to_remove: Vec<MediaId> = self
            .workers
            .keys()
            .filter(|id| !keep.contains(id))
            .copied()
            .collect();
        for id in to_remove {
            if let Some((w, _)) = self.workers.remove(&id) {
                if let Some(idx) = w.pts_index() {
                    self.pts_indexes.insert(id, idx);
                }
                w.cancel();
                if let Some(tx) = &self.reaper_tx {
                    let _ = tx.try_send(w);
                } else {
                    drop(w);
                }
            }
        }
    }

    fn ensure_video_worker(
        &mut self,
        proj: &Project,
        media_id: MediaId,
        protected: &HashSet<MediaId>,
        allow_exceed_cap: bool,
    ) -> bool {
        let now = Instant::now();
        if let Some((worker, last_used)) = self.workers.get_mut(&media_id) {
            *last_used = now;
            if let Some(idx) = worker.pts_index() {
                self.pts_indexes.entry(media_id).or_insert(idx);
            }
            return true;
        }
        if !self.has_playable_video_source(media_id) {
            return false;
        }
        let Some(asset) = proj.media.get(media_id) else {
            return false;
        };
        let Some(v) = &asset.video else {
            return false;
        };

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
                if !allow_exceed_cap {
                    return false;
                }
                break;
            };
            if let Some((w, _)) = self.workers.remove(&victim_id) {
                self.retire_worker(victim_id, w);
            }
        }

        let (decode_path, decode_stream) = if self.use_proxies
            && let Some(proxy_path) = self.proxy_paths.get(&media_id)
            && proxy_path.is_file()
        {
            (proxy_path.clone(), 0usize)
        } else {
            (asset.path.clone(), v.stream_index.0)
        };

        let cache_epoch = self.frame_cache.lock().epoch();
        let worker = VideoDecoderWorker::spawn_with_options_epoch(
            asset.id,
            decode_path,
            decode_stream,
            Arc::clone(&self.frame_cache),
            cache_epoch,
            Arc::clone(&self.repaint),
            self.budget.max_gop_frames,
            self.budget.max_gop_bytes,
            self.decode_scale_div,
            self.hw_decode_enabled,
        );
        self.workers.insert(media_id, (worker, now));
        true
    }

    pub(super) fn evict_idle_workers(&mut self) {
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

        let idle_limit = Duration::from_secs(IDLE_WORKER_EVICT_SECS);
        let to_evict: Vec<MediaId> = self
            .workers
            .iter()
            .filter(|(id, (_, last))| !active.contains(id) && last.elapsed() >= idle_limit)
            .map(|(id, _)| *id)
            .collect();
        for id in to_evict {
            if let Some((w, _)) = self.workers.remove(&id) {
                self.retire_worker(id, w);
            }
        }

        let worker_cap = self.budget.max_active_video_workers.max(1);
        while self.workers.len() > worker_cap {
            let victim = self
                .workers
                .iter()
                .filter(|(id, _)| !active.contains(id))
                .min_by_key(|(_, (_, last))| *last)
                .map(|(id, _)| *id);
            let Some(victim_id) = victim else {
                break;
            };
            if let Some((w, _)) = self.workers.remove(&victim_id) {
                self.retire_worker(victim_id, w);
            }
        }
    }

    fn request_lazy_image(&self, proj: &Project, media_id: MediaId) {
        if self.missing_media.contains(&media_id) || self.failed_images.lock().contains(&media_id) {
            return;
        }
        let Some(asset) = proj.media.get(media_id) else {
            return;
        };
        if !asset.is_image || self.image_cache.lock().contains_key(&media_id) {
            return;
        }
        let epoch = self.cache_epoch.load(Ordering::Acquire);
        {
            let mut loading = self.loading_images.lock();
            if loading.get(&media_id).copied() == Some(epoch) {
                return;
            }
            loading.insert(media_id, epoch);
        }
        let div = self.decode_scale_div.max(1);
        let max_w = (proj.settings.width / div).max(64);
        let max_h = (proj.settings.height / div).max(64);
        if let Some(tx) = &self.img_loader_tx {
            if tx
                .send(ImageLoadReq {
                    media_id,
                    path: asset.path.clone(),
                    max_w,
                    max_h,
                    epoch,
                })
                .is_err()
            {
                let mut loading = self.loading_images.lock();
                if loading.get(&media_id).copied() == Some(epoch) {
                    loading.remove(&media_id);
                }
            }
        } else {
            let mut loading = self.loading_images.lock();
            if loading.get(&media_id).copied() == Some(epoch) {
                loading.remove(&media_id);
            }
        }
    }

    pub(super) fn prefetch_audio_around(&self, proj: &Project, t: Time) {
        let sr = self.audio_shared.sample_rate as f64;
        let chunk_frames = self.audio_shared.chunk_frames as u64;
        let epoch = self.cache_epoch.load(Ordering::Acquire);
        let win_end = t + Time::from_secs_f64(AUDIO_CHUNK_SECS as f64 * 2.0);
        let mut candidates = Vec::new();
        let mut active_audio = HashSet::new();
        let failed_audio = self.audio_shared.failed_audio.read();

        for trk in proj.timeline.audible_audio_tracks() {
            let max_tr_pad = trk
                .transitions
                .iter()
                .map(|tr| tr.duration)
                .max()
                .unwrap_or(Time::ZERO);
            let search_t0 = Time(t.0.saturating_sub(max_tr_pad.0));
            let search_t1 = Time(win_end.0.saturating_add(max_tr_pad.0));
            for idx in trk.visible_clip_range(search_t0, search_t1) {
                let clip = &trk.clips[idx];
                let left_tr = if idx > 0 && !trk.transitions.is_empty() {
                    let prev = &trk.clips[idx - 1];
                    trk.transitions
                        .iter()
                        .find(|tr| tr.left == prev.id && tr.right == clip.id)
                        .map(|tr| tr.span_at_junction(prev.timeline_end()))
                } else {
                    None
                };
                let right_tr = if !trk.transitions.is_empty() {
                    trk.clips.get(idx + 1).and_then(|next| {
                        trk.transitions
                            .iter()
                            .find(|tr| tr.left == clip.id && tr.right == next.id)
                            .map(|tr| tr.span_at_junction(clip.timeline_end()))
                    })
                } else {
                    None
                };
                let eff_start = left_tr.map(|(s, _)| s).unwrap_or(clip.timeline_start);
                let eff_end = right_tr.map(|(_, e)| e).unwrap_or(clip.timeline_end());
                if eff_end <= t || eff_start >= win_end {
                    continue;
                }
                if self.missing_media.contains(&clip.source) || failed_audio.contains(&clip.source)
                {
                    continue;
                }
                let Some(asset) = proj.media.get(clip.source) else {
                    continue;
                };
                let Some(a) = &asset.audio else {
                    continue;
                };
                active_audio.insert(asset.id);
                let probe_start = t.max(eff_start);
                let probe_end = win_end.min(eff_end).max(probe_start);
                let src_start = clip.timeline_to_source(probe_start).max(Time::ZERO);
                let src_end = clip.timeline_to_source(probe_end).max(src_start);
                let start_frame = (src_start.as_secs_f64() * sr).floor().max(0.0) as u64;
                let end_frame = (src_end.as_secs_f64() * sr).ceil().max(0.0) as u64;
                let base_chunk = start_frame / chunk_frames;
                let total_samples = (asset.duration.as_secs_f64() * sr).ceil() as u64;
                let max_chunk = total_samples.saturating_sub(1) / chunk_frames;
                // Cover the full speed-scaled source span plus one look-ahead chunk, capped
                // to avoid enqueuing excessive chunks on extreme speedups.
                let end_chunk = (end_frame.saturating_sub(1) / chunk_frames)
                    .max(base_chunk + 1)
                    .min(base_chunk + 6)
                    .min(max_chunk);
                for c_idx in base_chunk..=end_chunk {
                    candidates.push((asset.id, c_idx, &asset.path, a.stream_index.0));
                }
            }
        }
        drop(failed_audio);
        {
            let chunks = self.audio_shared.audio_chunks.lock();
            candidates.retain(|&(media_id, c_idx, _, _)| !chunks.contains((media_id, c_idx)));
        }
        let reqs: Vec<AudioChunkReq> = candidates
            .into_iter()
            .map(|(media_id, chunk_idx, path, stream_index)| AudioChunkReq {
                media_id,
                path: path.clone(),
                stream_index,
                chunk_idx,
                epoch,
            })
            .collect();
        *self.audio_shared.protected_audio.write() = active_audio;
        if !reqs.is_empty() {
            self.audio_shared.audio_dec_queue.enqueue_many(reqs);
        }
    }

    pub(super) fn schedule_decodes(&mut self, t: Time, prefetch: bool) {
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
                    if let Some(asset) = proj.media.get(clip.source)
                        && self.is_opaque_fullscreen_clip(clip, asset, &proj.settings, t)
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

        // Look ahead along the timeline so transitions and upcoming clip junctions are prefetched
        // smoothly while never requesting frames past any clip's out-point.
        if prefetch {
            for k in 1..=prefetch_depth {
                let dt = Time((step.0 as f64 * k as f64 * rate as f64) as i64);
                let future_t = t + dt;
                if future_t < Time::ZERO {
                    continue;
                }
                for layer in proj
                    .timeline
                    .active_video_layers_at(future_t)
                    .into_iter()
                    .rev()
                {
                    match layer.source {
                        ActiveVideoSource::Single { clip, source_time } => {
                            prefetch_by_media
                                .entry(clip.source)
                                .or_default()
                                .push(source_time);
                            if let Some(asset) = proj.media.get(clip.source)
                                && self.is_opaque_fullscreen_clip(
                                    clip,
                                    asset,
                                    &proj.settings,
                                    future_t,
                                )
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
                            prefetch_by_media
                                .entry(left_clip.source)
                                .or_default()
                                .push(left_source_time);
                            prefetch_by_media
                                .entry(right_clip.source)
                                .or_default()
                                .push(right_source_time);
                        }
                    }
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
            if self.ensure_video_worker(&proj, media_id, &protected_video, true)
                && let Some((worker, _)) = self.workers.get(&media_id)
            {
                let pref = prefetch_by_media.remove(&media_id).unwrap_or_default();
                worker.request_urgent_and_prefetch(&times, &pref);
            }
        }

        // Pre-warm upcoming clips across cuts/transitions without evicting urgent playhead workers.
        for (media_id, pref_times) in prefetch_by_media {
            if pref_times.is_empty() {
                continue;
            }
            let Some(asset) = proj.media.get(media_id) else {
                continue;
            };
            if asset.is_image {
                self.request_lazy_image(&proj, media_id);
                continue;
            }
            if self.ensure_video_worker(&proj, media_id, &protected_video, false)
                && let Some((worker, _)) = self.workers.get(&media_id)
            {
                worker.request_urgent_and_prefetch(&[], &pref_times);
            }
        }

        // Skip audio chunk prefetch while scrubbing or shuttling at non-1x rates (audio is muted
        // when rate != 1.0), avoiding unnecessary CPU/RAM churn on fast shuttle.
        let is_non_unity_shuttle =
            matches!(self.state, PlaybackState::Playing { rate } if (rate - 1.0).abs() >= 1e-4);
        if !matches!(self.state, PlaybackState::Scrubbing) && !is_non_unity_shuttle {
            self.prefetch_audio_around(&proj, t);
        }
    }

    /// Snapshots `Arc<VideoFrame>`s for the current playhead without holding locks during GPU passes.
    pub fn snapshot_layers(&self) -> ResolvedFrameSet {
        self.snapshot_layers_with_bypass(self.effects_bypass())
    }

    pub(super) fn snapshot_layers_with_bypass(&self, effects_bypass: bool) -> ResolvedFrameSet {
        let proj = self.project.read();
        let mut fc = self.frame_cache.lock();
        let mut img_cache = self.image_cache.lock();
        let mut layers = Vec::new();
        let mut hash: u64 = (self.playhead.0 as u64)
            ^ self.project_gen.rotate_left(17)
            ^ (u64::from(effects_bypass) << 63);

        let playhead = self.playhead;
        type ResolvedLayerEntry = (ResolvedClip, bool, Option<(u32, u32, i32)>);
        let mut resolve_clip =
            |clip: &kadr_core::Clip, src_t: Time| -> Option<ResolvedLayerEntry> {
                let asset = proj.media.get(clip.source)?;
                let video_dims = asset
                    .video
                    .as_ref()
                    .map(|v| (v.width, v.height, v.rotation_deg));
                let base_rot = video_dims.map_or(0, |(_, _, rot)| rot);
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
                        .or_else(|| fc.get_at(clip.source, src_t))
                        .or_else(|| {
                            fc.get_matching(clip.source, target_pts, Time::from_secs_f64(2.0))
                        })?
                };
                let local_t = playhead - clip.timeline_start;
                let (color_adjust, effects) = if effects_bypass {
                    ((0.0, 1.0, 1.0), ClipEffectsParams::default())
                } else {
                    (clip.eval_color_adjust(local_t), clip.effects_params())
                };
                Some((
                    ResolvedClip {
                        frame,
                        transform: clip.eval_transform(local_t),
                        base_rotation_deg: base_rot,
                        opacity: clip.eval_opacity(local_t),
                        color_adjust,
                        effects,
                    },
                    asset.is_image,
                    video_dims,
                ))
            };

        // Iterate top-to-bottom so an already-resolved opaque fullscreen clip culls all lower layers.
        for layer in proj
            .timeline
            .active_video_layers_at(playhead)
            .into_iter()
            .rev()
        {
            match layer.source {
                ActiveVideoSource::Single { clip, source_time } => {
                    if let Some((rc, is_image, video_dims)) = resolve_clip(clip, source_time) {
                        hash = hash.wrapping_mul(1315423911) ^ (rc.frame.pts.0 as u64);
                        hash = hash_frame_identity(hash, &rc.frame);
                        hash = hash_clip_visuals(hash, &rc);
                        let frame_w = rc.frame.width;
                        let frame_h = rc.frame.height;
                        let frame_rot = rc.base_rotation_deg;
                        let rc_transform = rc.transform;
                        let rc_opacity = rc.opacity;
                        let rc_chroma_key = rc.effects.chroma_key_enabled
                            || rc.effects.has_crop()
                            || rc.effects.blend_mode != BlendMode::Normal;
                        layers.push(ResolvedLayer::Single(rc));
                        let occludes = if is_image {
                            false
                        } else if self.use_proxies && self.proxy_paths.contains_key(&clip.source) {
                            is_opaque_fullscreen_rect(
                                rc_transform,
                                rc_opacity,
                                rc_chroma_key,
                                frame_w,
                                frame_h,
                                frame_rot,
                                &proj.settings,
                            )
                        } else {
                            video_dims.is_some_and(|(vw, vh, vrot)| {
                                is_opaque_fullscreen_rect(
                                    rc_transform,
                                    rc_opacity,
                                    rc_chroma_key,
                                    vw,
                                    vh,
                                    vrot,
                                    &proj.settings,
                                )
                            })
                        };
                        if occludes {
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
                        (Some((l, _, _)), Some((r, _, _))) => {
                            hash = hash.wrapping_mul(1315423911)
                                ^ (l.frame.pts.0 as u64)
                                ^ (r.frame.pts.0 as u64).rotate_left(13)
                                ^ f32_canonical_bits(progress)
                                ^ (kind.to_u32() as u64).rotate_left(29);
                            hash = hash_frame_identity(hash, &l.frame);
                            hash = hash_frame_identity(hash.rotate_left(3), &r.frame);
                            hash = hash_clip_visuals(hash, &l);
                            hash = hash_clip_visuals(hash, &r);
                            layers.push(ResolvedLayer::Transition {
                                left: l,
                                right: r,
                                progress,
                                kind,
                            });
                        }
                        (Some((l, _, _)), None) => {
                            hash =
                                hash.wrapping_mul(1315423911) ^ (l.frame.pts.0 as u64) ^ 0x1111_u64;
                            hash = hash_frame_identity(hash, &l.frame);
                            hash = hash_clip_visuals(hash, &l);
                            layers.push(ResolvedLayer::Single(l));
                        }
                        (None, Some((r, _, _))) => {
                            hash =
                                hash.wrapping_mul(1315423911) ^ (r.frame.pts.0 as u64) ^ 0x2222_u64;
                            hash = hash_frame_identity(hash, &r.frame);
                            hash = hash_clip_visuals(hash, &r);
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

#[inline]
fn hash_frame_identity(mut hash: u64, frame: &kadr_core::VideoFrame) -> u64 {
    let fmt_tag: u64 = match frame.format {
        kadr_core::PixelFormat::Yuv420p => 0,
        kadr_core::PixelFormat::Nv12 => 1,
        kadr_core::PixelFormat::Rgba8 => 2,
    };
    hash = hash.rotate_left(7) ^ frame.frame_id;
    hash = hash.rotate_left(7) ^ (((frame.width as u64) << 32) | (frame.height as u64));
    hash = hash.rotate_left(7) ^ fmt_tag;
    hash
}

fn is_opaque_fullscreen_rect(
    transform: Transform,
    opacity: f32,
    chroma_key_enabled: bool,
    frame_w: u32,
    frame_h: u32,
    base_rotation_deg: i32,
    settings: &kadr_core::SequenceSettings,
) -> bool {
    if chroma_key_enabled
        || !opacity.is_finite()
        || opacity < 1.0 - 1e-4
        || !transform.x.is_finite()
        || !transform.y.is_finite()
        || !transform.scale_x.is_finite()
        || !transform.scale_y.is_finite()
        || !transform.rotation_deg.is_finite()
        || transform.rotation_deg.abs() > 1e-3
    {
        return false;
    }
    let sw = frame_w.max(1) as f32;
    let sh = frame_h.max(1) as f32;
    let cw = settings.width.max(1) as f32;
    let ch = settings.height.max(1) as f32;
    let base_rad = (base_rotation_deg as f32).to_radians();
    let cos_b = base_rad.cos().abs();
    let sin_b = base_rad.sin().abs();
    let base_w = sw * cos_b + sh * sin_b;
    let base_h = sw * sin_b + sh * cos_b;
    let fit = (cw / base_w.max(1.0)).min(ch / base_h.max(1.0));
    let half_w = (base_w * fit * transform.scale_x.abs()) / cw;
    let half_h = (base_h * fit * transform.scale_y.abs()) / ch;
    let left = transform.x - half_w;
    let right = transform.x + half_w;
    let bottom = transform.y - half_h;
    let top = transform.y + half_h;
    left <= -1.0 + 1e-3 && right >= 1.0 - 1e-3 && bottom <= -1.0 + 1e-3 && top >= 1.0 - 1e-3
}

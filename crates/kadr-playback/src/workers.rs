use crate::engine::{AudioChunkReq, AudioSharedState, ImageCache, ImageLoadReq};
use kadr_audio::{ClipDspState, render_timeline_audio_block_streaming_with_dsp};
use kadr_core::{ClipId, MediaId, Project};
use kadr_media::{
    RepaintCallback, StreamingAudioDecoder, VideoDecoderWorker, load_image_frame_capped,
};
use parking_lot::{Mutex, RwLock};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const AUDIO_FEED_BLOCK_FRAMES: usize = 512;
const FLUSH_GATE_TIMEOUT: Duration = Duration::from_millis(250);
const REAPER_QUEUE_CAP: usize = 32;

/// Spawns the background reaper thread that drops evicted `VideoDecoderWorker`s off the UI thread.
pub(crate) fn spawn_reaper_thread() -> (mpsc::SyncSender<VideoDecoderWorker>, Option<JoinHandle<()>>)
{
    let (tx, rx) = mpsc::sync_channel::<VideoDecoderWorker>(REAPER_QUEUE_CAP);
    let handle = thread::Builder::new()
        .name("kadr-vdec-reaper".into())
        .spawn(move || {
            while let Ok(worker) = rx.recv() {
                drop(worker);
            }
        })
        .ok();
    (tx, handle)
}

/// Spawns the dedicated background thread for lazy image decoding and caching.
pub(crate) fn spawn_image_loader_thread(
    image_cache: Arc<Mutex<ImageCache>>,
    loading_images: Arc<Mutex<HashMap<MediaId, u64>>>,
    failed_images: Arc<Mutex<HashSet<MediaId>>>,
    project: Arc<RwLock<Arc<Project>>>,
    cache_epoch: Arc<AtomicU64>,
    repaint: RepaintCallback,
) -> (mpsc::Sender<ImageLoadReq>, Option<JoinHandle<()>>) {
    let (tx, rx) = mpsc::channel::<ImageLoadReq>();
    let handle = thread::Builder::new()
        .name("kadr-img-loader".into())
        .spawn(move || {
            run_image_loader_loop(
                rx,
                image_cache,
                loading_images,
                failed_images,
                project,
                cache_epoch,
                repaint,
            );
        })
        .ok();
    (tx, handle)
}

fn run_image_loader_loop(
    rx: mpsc::Receiver<ImageLoadReq>,
    image_cache: Arc<Mutex<ImageCache>>,
    loading_images: Arc<Mutex<HashMap<MediaId, u64>>>,
    failed_images: Arc<Mutex<HashSet<MediaId>>>,
    project: Arc<RwLock<Arc<Project>>>,
    cache_epoch: Arc<AtomicU64>,
    repaint: RepaintCallback,
) {
    while let Ok(req) = rx.recv() {
        if cache_epoch.load(Ordering::Acquire) == req.epoch {
            match load_image_frame_capped(&req.path, req.max_w, req.max_h) {
                Ok(vf) => {
                    let still_used = cache_epoch.load(Ordering::Acquire) == req.epoch && {
                        let p = project.read();
                        p.media.get(req.media_id).is_some()
                            && p.timeline
                                .video_tracks
                                .iter()
                                .any(|t| t.clips.iter().any(|c| c.source == req.media_id))
                    };
                    if still_used {
                        let mut cache = image_cache.lock();
                        if cache_epoch.load(Ordering::Acquire) == req.epoch {
                            cache.insert(req.media_id, vf);
                            drop(cache);
                            (repaint)();
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!("image load failed for {}: {e}", req.path.display());
                    if cache_epoch.load(Ordering::Acquire) == req.epoch {
                        failed_images.lock().insert(req.media_id);
                    }
                }
            }
        }
        // Only clear the in-flight entry if it still matches this request's epoch so a newer
        // post-export request cannot be clobbered by a stale worker finishing late.
        let mut loading = loading_images.lock();
        if loading.get(&req.media_id).copied() == Some(req.epoch) {
            loading.remove(&req.media_id);
        }
    }
}

/// Spawns the background streaming audio chunk decoder thread with bounded decoder LRU.
pub(crate) fn spawn_audio_decode_thread(shared: Arc<AudioSharedState>) -> Option<JoinHandle<()>> {
    match thread::Builder::new()
        .name("kadr-audio-dec".into())
        .spawn(move || run_audio_decode_loop(shared))
    {
        Ok(h) => Some(h),
        Err(e) => {
            tracing::error!("failed to spawn audio decoder thread: {e}");
            None
        }
    }
}

fn evict_unprotected_audio_decoders(
    decoders: &mut HashMap<MediaId, (StreamingAudioDecoder, u64)>,
    protected: &HashSet<MediaId>,
    keep_media: Option<MediaId>,
    target_max: usize,
) {
    while decoders.len() > target_max {
        let oldest = decoders
            .iter()
            .filter(|(id, _)| Some(**id) != keep_media && !protected.contains(id))
            .min_by_key(|(_, (_, last))| *last)
            .map(|(k, _)| *k);
        if let Some(oldest) = oldest {
            decoders.remove(&oldest);
        } else {
            break;
        }
    }
}

fn is_audio_media_used(project: &RwLock<Arc<Project>>, media_id: MediaId) -> bool {
    let p = project.read();
    p.media.get(media_id).is_some()
        && p.timeline
            .audio_tracks
            .iter()
            .any(|t| t.clips.iter().any(|c| c.source == media_id))
}

fn run_audio_decode_loop(shared: Arc<AudioSharedState>) {
    let mut decoders: HashMap<MediaId, (StreamingAudioDecoder, u64)> = HashMap::new();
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
                    shared.failed_audio.write().clear();
                }
                if let Some(keep) = st.retain_media.take() {
                    decoders.retain(|id, _| keep.contains(id));
                    // Reset failed cache on project sync so relocated media retries cleanly.
                    shared.failed_audio.write().clear();
                }
                if let Some(r) = st.pending.pop_front() {
                    break r;
                }
                shared.audio_dec_queue.cv.wait(&mut st);
            }
        };

        let key = (req.media_id, req.chunk_idx);
        // Discard stale requests whose epoch predates `release_caches_for_export` BEFORE
        // opening any decoder or touching `audio_chunks`.
        if shared.cache_epoch.load(Ordering::Acquire) != req.epoch {
            let mut st = shared.audio_dec_queue.state.lock();
            if st.in_flight.get(&key).copied() == Some(req.epoch) {
                st.in_flight.remove(&key);
            }
            continue;
        }
        let already_cached = shared.audio_chunks.lock().contains(key);
        let is_failed = shared.failed_audio.read().contains(&req.media_id);
        if !already_cached && !is_failed {
            if !req.path.exists() {
                if shared.cache_epoch.load(Ordering::Acquire) == req.epoch {
                    shared.failed_audio.write().insert(req.media_id);
                }
            } else if is_audio_media_used(&shared.project, req.media_id) {
                dec_tick = dec_tick.wrapping_add(1);
                let cap = shared.max_audio_decoders.load(Ordering::Relaxed).max(1);
                {
                    let protected = shared.protected_audio.read();
                    evict_unprotected_audio_decoders(
                        &mut decoders,
                        &protected,
                        Some(req.media_id),
                        cap,
                    );
                }
                if !decoders.contains_key(&req.media_id) {
                    if decoders.len() >= cap {
                        let protected = shared.protected_audio.read();
                        evict_unprotected_audio_decoders(
                            &mut decoders,
                            &protected,
                            None,
                            cap.saturating_sub(1),
                        );
                    }
                    let hard_cap = cap.saturating_mul(2).max(cap.saturating_add(4));
                    while decoders.len() >= hard_cap {
                        let oldest = decoders
                            .iter()
                            .filter(|(id, _)| **id != req.media_id)
                            .min_by_key(|(_, (_, last))| *last)
                            .map(|(k, _)| *k);
                        if let Some(oldest) = oldest {
                            decoders.remove(&oldest);
                        } else {
                            break;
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
                            if shared.cache_epoch.load(Ordering::Acquire) == req.epoch {
                                shared.failed_audio.write().insert(req.media_id);
                            }
                        }
                    }
                }
                if let Some((dec, last)) = decoders.get_mut(&req.media_id) {
                    *last = dec_tick;
                    let pcm = dec.decode_chunk_i16(req.chunk_idx, shared.chunk_frames);
                    let still_valid = shared.cache_epoch.load(Ordering::Acquire) == req.epoch
                        && is_audio_media_used(&shared.project, req.media_id);
                    if still_valid {
                        let mut chunks = shared.audio_chunks.lock();
                        if shared.cache_epoch.load(Ordering::Acquire) == req.epoch {
                            chunks.insert(key, Arc::new(pcm));
                        }
                    }
                }
            }
        }

        let mut st = shared.audio_dec_queue.state.lock();
        if st.in_flight.get(&key).copied() == Some(req.epoch) {
            st.in_flight.remove(&key);
        }
    }
}

/// Spawns the real-time audio ring-buffer feeder thread.
pub(crate) fn spawn_audio_feed_thread(
    shared: Arc<AudioSharedState>,
    prod: rtrb::Producer<f32>,
) -> Option<JoinHandle<()>> {
    match thread::Builder::new()
        .name("kadr-audio-feed".into())
        .spawn(move || run_audio_feed_loop(shared, prod))
    {
        Ok(h) => Some(h),
        Err(e) => {
            tracing::error!("failed to spawn audio feeder thread: {e}");
            None
        }
    }
}

fn run_audio_feed_loop(shared: Arc<AudioSharedState>, mut prod: rtrb::Producer<f32>) {
    let mut mix_buf = vec![0.0_f32; AUDIO_FEED_BLOCK_FRAMES * 2];
    let mut clip_scratch: Vec<f32> = Vec::new();
    let mut missing_keys: Vec<(MediaId, u64)> = Vec::new();
    let mut to_enqueue: Vec<AudioChunkReq> = Vec::new();
    let mut chunk_refs: Vec<(u64, Arc<Vec<i16>>)> = Vec::with_capacity(4);
    let mut dsp_states: HashMap<ClipId, ClipDspState> = HashMap::new();
    let mut last_dsp_gen: u32 = 0;
    let mut last_dsp_epoch: u64 = 0;
    let mut flush_wait: Option<(u64, Instant)> = None;
    let chunk_frames = shared.chunk_frames;
    let ring_cap = prod.buffer().capacity();
    // High-water mark (~80 ms) bounds audio latency while avoiding underruns.
    let high_water_samples = ((shared.sample_rate as usize * 80 / 1000) * 2)
        .min(ring_cap.saturating_sub(AUDIO_FEED_BLOCK_FRAMES * 2))
        .max(AUDIO_FEED_BLOCK_FRAMES * 2);

    while !shared.quit.load(Ordering::Acquire) {
        if !shared.playing_unity.load(Ordering::Acquire) {
            dsp_states.clear();
            flush_wait = None;
            let mut g = shared.feed_lock.lock();
            while !shared.quit.load(Ordering::Acquire)
                && !shared.playing_unity.load(Ordering::Acquire)
            {
                shared.feed_cv.wait(&mut g);
            }
            continue;
        }
        if let Some((seek_gen, ack_gen)) = &shared.flush_gate {
            let sg = seek_gen.load(Ordering::Acquire);
            if sg != ack_gen.load(Ordering::Acquire) {
                match flush_wait {
                    Some((wait_sg, since)) if wait_sg == sg => {
                        if since.elapsed() >= FLUSH_GATE_TIMEOUT {
                            tracing::warn!(
                                "audio sink flush_gate timed out after {}ms (device stalled/disconnected); releasing barrier",
                                FLUSH_GATE_TIMEOUT.as_millis()
                            );
                            if let Some(failed) = &shared.stream_failed {
                                failed.store(true, Ordering::Release);
                            }
                            ack_gen.fetch_max(sg, Ordering::AcqRel);
                            flush_wait = None;
                        } else {
                            thread::sleep(Duration::from_millis(2));
                            continue;
                        }
                    }
                    _ => {
                        flush_wait = Some((sg, Instant::now()));
                        thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                }
            } else {
                flush_wait = None;
            }
        }
        let free_slots = prod.slots();
        let buffered = ring_cap.saturating_sub(free_slots);
        if buffered >= high_water_samples || free_slots < AUDIO_FEED_BLOCK_FRAMES * 2 {
            thread::sleep(Duration::from_millis(4));
            continue;
        }
        let gen_before = shared.reset_generation.load(Ordering::Acquire);
        // Odd reset_generation indicates seek()/shuttle() is mid-update; wait for it to settle.
        if gen_before & 1 != 0 {
            thread::yield_now();
            continue;
        }
        let epoch_before = shared.cache_epoch.load(Ordering::Acquire);
        if gen_before != last_dsp_gen || epoch_before != last_dsp_epoch {
            dsp_states.clear();
            last_dsp_gen = gen_before;
            last_dsp_epoch = epoch_before;
        }
        let start_sample = shared.feed_sample.load(Ordering::Acquire);
        missing_keys.clear();
        to_enqueue.clear();
        {
            let proj = Arc::clone(&shared.project.read());
            if dsp_states.len() > 64 {
                dsp_states.retain(|id, _| {
                    proj.timeline
                        .audio_tracks
                        .iter()
                        .any(|t| t.clips.iter().any(|c| c.id == *id))
                });
            }
            render_timeline_audio_block_streaming_with_dsp(
                &proj.timeline,
                shared.sample_rate,
                start_sample,
                AUDIO_FEED_BLOCK_FRAMES,
                &mut clip_scratch,
                |_clip_id, media_id, s_min, win_frames, dst| {
                    if win_frames == 0 {
                        return false;
                    }
                    let first_c = s_min / chunk_frames as u64;
                    let raw_last_c = (s_min.saturating_add(win_frames as u64 - 1)
                        / chunk_frames as u64)
                        .min(first_c.saturating_add(6));
                    let max_chunk = proj
                        .media
                        .get(media_id)
                        .map(|a| {
                            let total_samples = (a.duration.as_secs_f64()
                                * shared.sample_rate as f64)
                                .ceil() as u64;
                            total_samples.saturating_sub(1) / chunk_frames as u64
                        })
                        .unwrap_or(raw_last_c);
                    let last_c = raw_last_c.min(max_chunk);

                    // Hold audio_chunks lock ONLY for quick HashMap lookups, then
                    // release immediately before converting i16->f32 and mixing.
                    chunk_refs.clear();
                    {
                        let mut chunks = shared.audio_chunks.lock();
                        for c_idx in first_c..=last_c {
                            if let Some(pcm) = chunks.get((media_id, c_idx)) {
                                chunk_refs.push((c_idx, pcm));
                            } else {
                                missing_keys.push((media_id, c_idx));
                            }
                        }
                        for ahead in 1..=2_u64 {
                            let nc = last_c + ahead;
                            if nc <= max_chunk && !chunks.contains((media_id, nc)) {
                                missing_keys.push((media_id, nc));
                            }
                        }
                    }

                    let any_hit = !chunk_refs.is_empty();
                    for (c_idx, pcm) in &chunk_refs {
                        let c_start = *c_idx * chunk_frames as u64;
                        let c_end = c_start + (pcm.len() / 2) as u64;
                        let copy_lo = s_min.max(c_start);
                        let copy_hi = (s_min + win_frames as u64).min(c_end);
                        if copy_hi > copy_lo {
                            let src_f = (copy_lo - c_start) as usize;
                            let dst_f = (copy_lo - s_min) as usize;
                            let count = (copy_hi - copy_lo) as usize;
                            let src_slice = &pcm[src_f * 2..(src_f + count) * 2];
                            let dst_slice = &mut dst[dst_f * 2..(dst_f + count) * 2];
                            for (d, &s) in dst_slice.iter_mut().zip(src_slice) {
                                *d = s as f32 * (1.0 / 32768.0);
                            }
                        }
                    }
                    any_hit
                },
                Some(&mut dsp_states),
                &mut mix_buf,
            );
            if clip_scratch.capacity() > 65_536 {
                clip_scratch.clear();
                clip_scratch.shrink_to(16_384);
            }
            if !missing_keys.is_empty() {
                let failed = shared.failed_audio.read();
                for &(media_id, chunk_idx) in &missing_keys {
                    if failed.contains(&media_id) {
                        continue;
                    }
                    if let Some(asset) = proj.media.get(media_id)
                        && let Some(a) = &asset.audio
                    {
                        to_enqueue.push(AudioChunkReq {
                            media_id,
                            path: asset.path.clone(),
                            stream_index: a.stream_index.0,
                            chunk_idx,
                            epoch: epoch_before,
                        });
                    }
                }
            }
        }
        // Discard block and skip enqueue if seek/shuttle/pause or `release_caches_for_export`
        // invalidated this iteration.
        if shared.reset_generation.load(Ordering::Acquire) != gen_before
            || !shared.playing_unity.load(Ordering::Acquire)
            || shared.cache_epoch.load(Ordering::Acquire) != epoch_before
        {
            continue;
        }
        if !to_enqueue.is_empty() {
            shared
                .audio_dec_queue
                .enqueue_many(std::mem::take(&mut to_enqueue));
        }
        if let Some((seek_gen, ack_gen)) = &shared.flush_gate
            && seek_gen.load(Ordering::Acquire) != ack_gen.load(Ordering::Acquire)
        {
            continue;
        }
        if shared.reset_generation.load(Ordering::Acquire) != gen_before
            || !shared.playing_unity.load(Ordering::Acquire)
            || shared.cache_epoch.load(Ordering::Acquire) != epoch_before
        {
            continue;
        }
        if shared.preview_muted.load(Ordering::Acquire) {
            mix_buf.fill(0.0);
        }
        if let Ok(mut chunk) = prod.write_chunk(AUDIO_FEED_BLOCK_FRAMES * 2) {
            let (s1, s2) = chunk.as_mut_slices();
            let n1 = s1.len();
            s1.copy_from_slice(&mix_buf[..n1]);
            if !s2.is_empty() {
                s2.copy_from_slice(&mix_buf[n1..]);
            }
            // Final TOCTOU check before committing samples to the RT ring buffer.
            if shared.reset_generation.load(Ordering::Acquire) != gen_before
                || !shared.playing_unity.load(Ordering::Acquire)
                || shared.cache_epoch.load(Ordering::Acquire) != epoch_before
            {
                drop(chunk);
                continue;
            }
            chunk.commit_all();
            if shared.reset_generation.load(Ordering::Acquire) == gen_before {
                let _ = shared.feed_sample.compare_exchange(
                    start_sample,
                    start_sample + AUDIO_FEED_BLOCK_FRAMES as u64,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
        }
    }
}

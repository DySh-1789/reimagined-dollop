use crossbeam_channel::{Receiver, Sender, TryRecvError, bounded};
use kadr_audio::WaveformPeaks;
use kadr_core::{MediaAsset, MediaId};
use kadr_media::{
    ProxyResolution, ScrubStrip, Thumbnail, delete_proxies_for, generate_proxy_with_hw,
    load_or_generate_scrub_strip_cancellable, load_or_generate_thumbnail,
    load_or_generate_waveform_cancellable, probe,
};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

enum MediaTask {
    Import {
        path: PathBuf,
        gen_id: u64,
        ctx: egui::Context,
    },
    Relocate {
        media_id: MediaId,
        path: PathBuf,
        gen_id: u64,
        ctx: egui::Context,
    },
    Analyze {
        asset: MediaAsset,
        sample_rate: u32,
        gen_id: u64,
        ctx: egui::Context,
    },
}

struct ProxyTask {
    asset: MediaAsset,
    resolution: ProxyResolution,
    hw_encode: bool,
    gen_id: u64,
    media_gen: u64,
    ctx: egui::Context,
}

#[derive(Clone, Debug)]
pub enum ProxyWorkerEvent {
    Progress {
        media_id: MediaId,
        resolution: ProxyResolution,
        progress: f32,
    },
    Ready {
        media_id: MediaId,
        resolution: ProxyResolution,
        path: PathBuf,
    },
    Failed {
        media_id: MediaId,
        error: String,
    },
}

impl ProxyWorkerEvent {
    fn media_id(&self) -> MediaId {
        match self {
            Self::Progress { media_id, .. }
            | Self::Ready { media_id, .. }
            | Self::Failed { media_id, .. } => *media_id,
        }
    }
}

#[derive(Default)]
struct QueueState {
    imports: VecDeque<MediaTask>,
    analyses: VecDeque<MediaTask>,
    active_cancels: Vec<Arc<AtomicBool>>,
    quit: bool,
}

#[derive(Default)]
struct ProxyQueueState {
    jobs: VecDeque<ProxyTask>,
    pending_deletes: VecDeque<PathBuf>,
    active_job: Option<(MediaId, Arc<AtomicBool>)>,
    media_gens: HashMap<MediaId, u64>,
    quit: bool,
}

pub type ImportResult = Result<MediaAsset, (PathBuf, String)>;
pub type RelocateResult = Result<(MediaId, MediaAsset), (MediaId, PathBuf, String)>;

/// Bounded background media pool for import/relocate probing, thumbnail/scrub-strip generation,
/// waveform extraction, and dedicated cancellable proxy transcoding.
pub struct MediaWorkerPool {
    state: Arc<(Mutex<QueueState>, Condvar)>,
    proxy_state: Arc<(Mutex<ProxyQueueState>, Condvar)>,
    generation: Arc<AtomicU64>,
    proxy_generation: Arc<AtomicU64>,
    handles: Vec<JoinHandle<()>>,
    thumb_rx: Option<Receiver<(u64, MediaId, Thumbnail)>>,
    scrub_rx: Option<Receiver<(u64, MediaId, ScrubStrip)>>,
    wave_rx: Option<Receiver<(u64, MediaId, WaveformPeaks)>>,
    import_rx: Option<Receiver<(u64, ImportResult)>>,
    relocate_rx: Option<Receiver<(u64, RelocateResult)>>,
    proxy_rx: Option<Receiver<(u64, u64, ProxyWorkerEvent)>>,
}

impl MediaWorkerPool {
    pub fn new() -> Self {
        let (thumb_tx, thumb_rx) = bounded(64);
        let (scrub_tx, scrub_rx) = bounded(24);
        let (wave_tx, wave_rx) = bounded(64);
        let (import_tx, import_rx) = bounded(256);
        let (relocate_tx, relocate_rx) = bounded(64);
        let (proxy_tx, proxy_rx) = bounded(256);
        let state = Arc::new((Mutex::new(QueueState::default()), Condvar::new()));
        let proxy_state = Arc::new((Mutex::new(ProxyQueueState::default()), Condvar::new()));
        let generation = Arc::new(AtomicU64::new(1));
        let proxy_generation = Arc::new(AtomicU64::new(1));

        let mut handles = Vec::with_capacity(3);
        for idx in 0..2 {
            let st = Arc::clone(&state);
            let gen_arc = Arc::clone(&generation);
            let t_tx: Sender<(u64, MediaId, Thumbnail)> = thumb_tx.clone();
            let s_tx: Sender<(u64, MediaId, ScrubStrip)> = scrub_tx.clone();
            let w_tx: Sender<(u64, MediaId, WaveformPeaks)> = wave_tx.clone();
            let i_tx: Sender<(u64, ImportResult)> = import_tx.clone();
            let r_tx: Sender<(u64, RelocateResult)> = relocate_tx.clone();
            if let Ok(h) = thread::Builder::new()
                .name(format!("kadr-media-bg-{idx}"))
                .spawn(move || Self::worker_loop(st, gen_arc, t_tx, s_tx, w_tx, i_tx, r_tx))
            {
                handles.push(h);
            }
        }

        // Dedicated single-thread proxy transcoder so 4K proxy generation never blocks imports/thumbs
        {
            let pst = Arc::clone(&proxy_state);
            let pgen_arc = Arc::clone(&proxy_generation);
            if let Ok(h) = thread::Builder::new()
                .name("kadr-proxy-bg".into())
                .spawn(move || Self::proxy_worker_loop(pst, pgen_arc, proxy_tx))
            {
                handles.push(h);
            }
        }

        Self {
            state,
            proxy_state,
            generation,
            proxy_generation,
            handles,
            thumb_rx: Some(thumb_rx),
            scrub_rx: Some(scrub_rx),
            wave_rx: Some(wave_rx),
            import_rx: Some(import_rx),
            relocate_rx: Some(relocate_rx),
            proxy_rx: Some(proxy_rx),
        }
    }

    pub fn try_recv_thumb(&self) -> Result<(MediaId, Thumbnail), TryRecvError> {
        let rx = self.thumb_rx.as_ref().ok_or(TryRecvError::Disconnected)?;
        let cur = self.generation.load(Ordering::Acquire);
        loop {
            let (g, id, thumb) = rx.try_recv()?;
            if g == cur {
                return Ok((id, thumb));
            }
        }
    }

    pub fn try_recv_scrub(&self) -> Result<(MediaId, ScrubStrip), TryRecvError> {
        let rx = self.scrub_rx.as_ref().ok_or(TryRecvError::Disconnected)?;
        let cur = self.generation.load(Ordering::Acquire);
        loop {
            let (g, id, strip) = rx.try_recv()?;
            if g == cur {
                return Ok((id, strip));
            }
        }
    }

    pub fn try_recv_wave(&self) -> Result<(MediaId, WaveformPeaks), TryRecvError> {
        let rx = self.wave_rx.as_ref().ok_or(TryRecvError::Disconnected)?;
        let cur = self.generation.load(Ordering::Acquire);
        loop {
            let (g, id, peaks) = rx.try_recv()?;
            if g == cur {
                return Ok((id, peaks));
            }
        }
    }

    pub fn try_recv_import(&self) -> Result<ImportResult, TryRecvError> {
        let rx = self.import_rx.as_ref().ok_or(TryRecvError::Disconnected)?;
        let cur = self.generation.load(Ordering::Acquire);
        loop {
            let (g, res) = rx.try_recv()?;
            if g == cur {
                return Ok(res);
            }
        }
    }

    pub fn try_recv_relocate(&self) -> Result<RelocateResult, TryRecvError> {
        let rx = self
            .relocate_rx
            .as_ref()
            .ok_or(TryRecvError::Disconnected)?;
        let cur = self.generation.load(Ordering::Acquire);
        loop {
            let (g, res) = rx.try_recv()?;
            if g == cur {
                return Ok(res);
            }
        }
    }

    pub fn try_recv_proxy(&self) -> Result<ProxyWorkerEvent, TryRecvError> {
        let rx = self.proxy_rx.as_ref().ok_or(TryRecvError::Disconnected)?;
        let cur = self.proxy_generation.load(Ordering::Acquire);
        let mut media_gens: Option<HashMap<MediaId, u64>> = None;
        loop {
            let (g, mgen, ev) = rx.try_recv()?;
            if g != cur {
                continue;
            }
            let gens = media_gens.get_or_insert_with(|| {
                let (lock, _) = &*self.proxy_state;
                let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                guard.media_gens.clone()
            });
            let cur_mgen = gens.get(&ev.media_id()).copied().unwrap_or(0);
            if mgen == cur_mgen {
                return Ok(ev);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn worker_loop(
        state: Arc<(Mutex<QueueState>, Condvar)>,
        generation: Arc<AtomicU64>,
        thumb_tx: Sender<(u64, MediaId, Thumbnail)>,
        scrub_tx: Sender<(u64, MediaId, ScrubStrip)>,
        wave_tx: Sender<(u64, MediaId, WaveformPeaks)>,
        import_tx: Sender<(u64, ImportResult)>,
        relocate_tx: Sender<(u64, RelocateResult)>,
    ) {
        let (lock, cv) = &*state;
        loop {
            let (task, task_cancel) = {
                let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if guard.quit {
                        return;
                    }
                    let popped = guard
                        .imports
                        .pop_front()
                        .or_else(|| guard.analyses.pop_front());
                    if let Some(t) = popped {
                        let c = Arc::new(AtomicBool::new(false));
                        guard.active_cancels.push(Arc::clone(&c));
                        break (t, c);
                    }
                    guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
                }
            };

            let keep_running = match task {
                MediaTask::Import { path, gen_id, ctx } => {
                    if generation.load(Ordering::Acquire) != gen_id
                        || task_cancel.load(Ordering::Acquire)
                    {
                        true
                    } else {
                        let res = probe(&path).map_err(|e| (path, e.to_string()));
                        if generation.load(Ordering::Acquire) != gen_id
                            || task_cancel.load(Ordering::Acquire)
                        {
                            true
                        } else if import_tx.send((gen_id, res)).is_err() {
                            false
                        } else {
                            ctx.request_repaint();
                            true
                        }
                    }
                }
                MediaTask::Relocate {
                    media_id,
                    path,
                    gen_id,
                    ctx,
                } => {
                    if generation.load(Ordering::Acquire) != gen_id
                        || task_cancel.load(Ordering::Acquire)
                    {
                        true
                    } else {
                        let res = match probe(&path) {
                            Ok(mut probed) => {
                                probed.id = media_id;
                                Ok((media_id, probed))
                            }
                            Err(e) => Err((media_id, path, e.to_string())),
                        };
                        if generation.load(Ordering::Acquire) != gen_id
                            || task_cancel.load(Ordering::Acquire)
                        {
                            true
                        } else if relocate_tx.send((gen_id, res)).is_err() {
                            false
                        } else {
                            ctx.request_repaint();
                            true
                        }
                    }
                }
                MediaTask::Analyze {
                    asset,
                    sample_rate,
                    gen_id,
                    ctx,
                } => {
                    let mut ok = true;
                    if generation.load(Ordering::Acquire) == gen_id
                        && !task_cancel.load(Ordering::Acquire)
                        && asset.path.exists()
                    {
                        if let Ok(thumb) = load_or_generate_thumbnail(&asset)
                            && generation.load(Ordering::Acquire) == gen_id
                            && !task_cancel.load(Ordering::Acquire)
                        {
                            if thumb_tx.send((gen_id, asset.id, thumb)).is_err() {
                                ok = false;
                            } else {
                                ctx.request_repaint();
                            }
                        }
                        if ok
                            && asset.audio.is_some()
                            && generation.load(Ordering::Acquire) == gen_id
                            && !task_cancel.load(Ordering::Acquire)
                            && let Ok(peaks) = load_or_generate_waveform_cancellable(
                                &asset,
                                sample_rate,
                                &task_cancel,
                            )
                            && generation.load(Ordering::Acquire) == gen_id
                            && !task_cancel.load(Ordering::Acquire)
                        {
                            if wave_tx.send((gen_id, asset.id, peaks)).is_err() {
                                ok = false;
                            } else {
                                ctx.request_repaint();
                            }
                        }
                        if ok
                            && asset.video.is_some()
                            && !asset.is_image
                            && generation.load(Ordering::Acquire) == gen_id
                            && !task_cancel.load(Ordering::Acquire)
                            && let Ok(strip) =
                                load_or_generate_scrub_strip_cancellable(&asset, &task_cancel)
                            && generation.load(Ordering::Acquire) == gen_id
                            && !task_cancel.load(Ordering::Acquire)
                        {
                            if scrub_tx.send((gen_id, asset.id, strip)).is_err() {
                                ok = false;
                            } else {
                                ctx.request_repaint();
                            }
                        }
                    }
                    ok
                }
            };

            {
                let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                guard
                    .active_cancels
                    .retain(|c| !Arc::ptr_eq(c, &task_cancel));
                cv.notify_all();
            }
            if !keep_running {
                return;
            }
        }
    }

    fn proxy_worker_loop(
        state: Arc<(Mutex<ProxyQueueState>, Condvar)>,
        proxy_generation: Arc<AtomicU64>,
        proxy_tx: Sender<(u64, u64, ProxyWorkerEvent)>,
    ) {
        let (lock, cv) = &*state;
        loop {
            // Allocate & register a fresh per-task cancel token under the queue lock so a
            // concurrent cancel_proxies()/cancel_proxy_for() can never race with resetting it.
            let (task, task_cancel) = {
                let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if guard.quit {
                        return;
                    }
                    if let Some(path) = guard.pending_deletes.pop_front() {
                        drop(guard);
                        delete_proxies_for(&path);
                        guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        continue;
                    }
                    if let Some(t) = guard.jobs.pop_front() {
                        let cur_mgen = guard.media_gens.get(&t.asset.id).copied().unwrap_or(0);
                        if proxy_generation.load(Ordering::Acquire) != t.gen_id
                            || cur_mgen != t.media_gen
                        {
                            continue;
                        }
                        let c = Arc::new(AtomicBool::new(false));
                        guard.active_job = Some((t.asset.id, Arc::clone(&c)));
                        break (t, c);
                    }
                    guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
                }
            };

            let media_id = task.asset.id;
            let res = task.resolution;
            let ctx = task.ctx.clone();
            let tx_prog = proxy_tx.clone();
            let gen_id = task.gen_id;
            let media_gen = task.media_gen;
            let gen_check = Arc::clone(&proxy_generation);
            let cancel_check = Arc::clone(&task_cancel);
            let mut last_sent = -1.0_f32;

            let result =
                generate_proxy_with_hw(&task.asset, res, task.hw_encode, &task_cancel, |p| {
                    if gen_check.load(Ordering::Acquire) != gen_id {
                        cancel_check.store(true, Ordering::Release);
                        return;
                    }
                    if (p - last_sent).abs() >= 0.04 || p >= 0.99 {
                        last_sent = p;
                        let _ = tx_prog.try_send((
                            gen_id,
                            media_gen,
                            ProxyWorkerEvent::Progress {
                                media_id,
                                resolution: res,
                                progress: p,
                            },
                        ));
                        ctx.request_repaint();
                    }
                });

            let still_current_media_gen = {
                let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                if guard
                    .active_job
                    .as_ref()
                    .is_some_and(|(_, c)| Arc::ptr_eq(c, &task_cancel))
                {
                    guard.active_job = None;
                    cv.notify_all();
                }
                guard.media_gens.get(&media_id).copied().unwrap_or(0) == media_gen
            };

            if proxy_generation.load(Ordering::Acquire) != gen_id
                || !still_current_media_gen
                || task_cancel.load(Ordering::Acquire)
            {
                continue;
            }
            let event = match result {
                Ok(path) => ProxyWorkerEvent::Ready {
                    media_id,
                    resolution: res,
                    path,
                },
                Err(kadr_media::MediaError::Cancelled) => continue,
                Err(e) => ProxyWorkerEvent::Failed {
                    media_id,
                    error: e.to_string(),
                },
            };
            if proxy_tx.send((gen_id, media_gen, event)).is_err() {
                return;
            }
            task.ctx.request_repaint();
        }
    }

    pub fn enqueue_import(&self, ctx: egui::Context, path: PathBuf) {
        let gen_id = self.generation.load(Ordering::Acquire);
        let (lock, cv) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .imports
            .push_back(MediaTask::Import { path, gen_id, ctx });
        cv.notify_one();
    }

    pub fn enqueue_relocate(&self, ctx: egui::Context, media_id: MediaId, path: PathBuf) {
        let gen_id = self.generation.load(Ordering::Acquire);
        let (lock, cv) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.imports.push_back(MediaTask::Relocate {
            media_id,
            path,
            gen_id,
            ctx,
        });
        cv.notify_one();
    }

    pub fn enqueue_analysis(&self, ctx: egui::Context, asset: MediaAsset, sample_rate: u32) {
        let gen_id = self.generation.load(Ordering::Acquire);
        let (lock, cv) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.analyses.push_back(MediaTask::Analyze {
            asset,
            sample_rate,
            gen_id,
            ctx,
        });
        cv.notify_one();
    }

    pub fn enqueue_proxy(
        &self,
        ctx: egui::Context,
        asset: MediaAsset,
        resolution: ProxyResolution,
        hw_encode: bool,
    ) {
        let gen_id = self.proxy_generation.load(Ordering::Acquire);
        let (lock, cv) = &*self.proxy_state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let media_gen = guard.media_gens.get(&asset.id).copied().unwrap_or(0);
        guard
            .jobs
            .retain(|j| !(j.asset.id == asset.id && j.resolution == resolution));
        guard.jobs.push_back(ProxyTask {
            asset,
            resolution,
            hw_encode,
            gen_id,
            media_gen,
            ctx,
        });
        cv.notify_one();
    }

    /// Cancels any queued or currently-running proxy transcode specifically for `media_id`
    /// without interrupting proxy generation for other assets, and waits briefly for the active
    /// job to unwind so subsequent file deletion cannot race with an open file handle.
    pub fn cancel_proxy_for(&self, media_id: MediaId) {
        let (lock, cv) = &*self.proxy_state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.media_gens.entry(media_id).or_insert(0);
        *entry = entry.wrapping_add(1);
        guard.jobs.retain(|j| j.asset.id != media_id);
        let is_active = if let Some((active_id, c)) = &guard.active_job
            && *active_id == media_id
        {
            c.store(true, Ordering::Release);
            true
        } else {
            false
        };
        if is_active {
            let deadline = Instant::now() + Duration::from_millis(400);
            while guard
                .active_job
                .as_ref()
                .is_some_and(|(id, _)| *id == media_id)
            {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                let (g, _) = cv
                    .wait_timeout(guard, rem)
                    .unwrap_or_else(|e| e.into_inner());
                guard = g;
            }
        }
    }

    /// Prunes `media_gens` entries for deleted `MediaId`s while preserving any ID that still has
    /// an active or queued proxy job so cancellation epochs can never wrap back to 0 mid-flight.
    pub fn retain_media_gens(&self, mut keep: impl FnMut(&MediaId) -> bool) {
        let (lock, _) = &*self.proxy_state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let active_id = guard.active_job.as_ref().map(|(id, _)| *id);
        let queued_ids: Vec<MediaId> = guard.jobs.iter().map(|j| j.asset.id).collect();
        guard
            .media_gens
            .retain(|id, _| active_id == Some(*id) || queued_ids.contains(id) || keep(id));
    }

    /// Schedules deletion of on-disk proxy files on the dedicated proxy worker thread so
    /// deletion is serialized after any cancelled transcode exits and before any subsequent
    /// proxy generation job starts.
    pub fn enqueue_proxy_delete(&self, source_path: PathBuf) {
        let (lock, cv) = &*self.proxy_state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.pending_deletes.contains(&source_path) {
            guard.pending_deletes.push_back(source_path);
        }
        cv.notify_one();
    }

    /// Cancels any active/queued proxy transcodes (used when starting an export so proxy
    /// transcoding does not compete for CPU/RAM with the export encoder).
    pub fn cancel_proxies(&self) {
        self.proxy_generation.fetch_add(1, Ordering::AcqRel);
        {
            let (lock, _) = &*self.proxy_state;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.jobs.clear();
            guard.media_gens.clear();
            if let Some((_, c)) = &guard.active_job {
                c.store(true, Ordering::Release);
            }
        }
        if let Some(rx) = &self.proxy_rx {
            while rx.try_recv().is_ok() {}
        }
    }

    /// Cancels all queued & in-flight background analysis and proxy jobs during export.
    pub fn cancel_for_export(&self) {
        self.cancel_proxies();
        self.generation.fetch_add(1, Ordering::AcqRel);
        {
            let (lock, _) = &*self.state;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.imports.clear();
            guard.analyses.clear();
            for c in &guard.active_cancels {
                c.store(true, Ordering::Release);
            }
        }
        if let Some(rx) = &self.thumb_rx {
            while rx.try_recv().is_ok() {}
        }
        if let Some(rx) = &self.scrub_rx {
            while rx.try_recv().is_ok() {}
        }
        if let Some(rx) = &self.wave_rx {
            while rx.try_recv().is_ok() {}
        }
        if let Some(rx) = &self.import_rx {
            while rx.try_recv().is_ok() {}
        }
        if let Some(rx) = &self.relocate_rx {
            while rx.try_recv().is_ok() {}
        }
    }

    /// Cancels background analysis & proxy workers and waits up to `max_wait` for any active
    /// proxy transcoder and media workers to exit before starting an export (preventing RAM/VRAM peaks).
    pub fn cancel_for_export_and_wait(&self, max_wait: Duration) {
        self.cancel_for_export();
        let deadline = Instant::now() + max_wait;
        {
            let (lock, cv) = &*self.proxy_state;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            while guard.active_job.is_some() {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                let (g, _) = cv
                    .wait_timeout(guard, rem)
                    .unwrap_or_else(|e| e.into_inner());
                guard = g;
            }
        }
        {
            let (lock, cv) = &*self.state;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !guard.active_cancels.is_empty() {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    break;
                };
                let (g, _) = cv
                    .wait_timeout(guard, rem)
                    .unwrap_or_else(|e| e.into_inner());
                guard = g;
            }
        }
    }

    pub fn cancel_pending_tasks(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.proxy_generation.fetch_add(1, Ordering::AcqRel);
        {
            let (lock, _) = &*self.state;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.imports.clear();
            guard.analyses.clear();
            for c in &guard.active_cancels {
                c.store(true, Ordering::Release);
            }
        }
        {
            let (lock, _) = &*self.proxy_state;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.jobs.clear();
            guard.pending_deletes.clear();
            guard.media_gens.clear();
            if let Some((_, c)) = &guard.active_job {
                c.store(true, Ordering::Release);
            }
        }
        if let Some(rx) = &self.thumb_rx {
            while rx.try_recv().is_ok() {}
        }
        if let Some(rx) = &self.scrub_rx {
            while rx.try_recv().is_ok() {}
        }
        if let Some(rx) = &self.wave_rx {
            while rx.try_recv().is_ok() {}
        }
        if let Some(rx) = &self.import_rx {
            while rx.try_recv().is_ok() {}
        }
        if let Some(rx) = &self.relocate_rx {
            while rx.try_recv().is_ok() {}
        }
        if let Some(rx) = &self.proxy_rx {
            while rx.try_recv().is_ok() {}
        }
    }
}

impl Drop for MediaWorkerPool {
    fn drop(&mut self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.proxy_generation.fetch_add(1, Ordering::AcqRel);
        {
            let (lock, cv) = &*self.state;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.quit = true;
            guard.imports.clear();
            guard.analyses.clear();
            for c in &guard.active_cancels {
                c.store(true, Ordering::Release);
            }
            cv.notify_all();
        }
        {
            let (lock, cv) = &*self.proxy_state;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.quit = true;
            guard.jobs.clear();
            guard.pending_deletes.clear();
            if let Some((_, c)) = &guard.active_job {
                c.store(true, Ordering::Release);
            }
            cv.notify_all();
        }
        // Drop receivers BEFORE joining workers so any thread blocked on a full bounded
        // channel immediately wakes with `SendError` instead of deadlocking on exit.
        self.thumb_rx.take();
        self.scrub_rx.take();
        self.wave_rx.take();
        self.import_rx.take();
        self.relocate_rx.take();
        self.proxy_rx.take();
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kadr_core::Time;

    #[test]
    fn drop_does_not_deadlock_with_pending_work() {
        let pool = MediaWorkerPool::new();
        let ctx = egui::Context::default();
        for i in 0..32 {
            pool.enqueue_import(
                ctx.clone(),
                PathBuf::from(format!("/nonexistent/kadr_drop_test_{i}.mp4")),
            );
        }
        let start = Instant::now();
        drop(pool);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "MediaWorkerPool::drop took too long"
        );
    }

    #[test]
    fn cancel_pending_tasks_drops_completed_stale_imports() {
        let pool = MediaWorkerPool::new();
        let ctx = egui::Context::default();
        pool.enqueue_import(ctx, PathBuf::from("/nonexistent/stale_project_clip.mp4"));
        // Wait until the worker completes the probe and places the result into import_rx.
        std::thread::sleep(Duration::from_millis(120));
        // Switching projects cancels pending & already-buffered results from the old generation.
        pool.cancel_pending_tasks();
        assert!(
            matches!(pool.try_recv_import(), Err(TryRecvError::Empty)),
            "stale import result leaked across cancel_pending_tasks"
        );
    }

    #[test]
    fn v023_cancel_proxy_for_isolates_single_media_id() {
        let pool = MediaWorkerPool::new();
        let ctx = egui::Context::default();
        let id_a = MediaId::new();
        let id_b = MediaId::new();
        let mk = |id: MediaId, name: &str| MediaAsset {
            id,
            name: name.into(),
            path: PathBuf::from(format!("/nonexistent/{name}")),
            duration: Time::from_secs_f64(1.0),
            is_image: false,
            video: None,
            audio: None,
        };
        pool.enqueue_proxy(ctx.clone(), mk(id_a, "a.mp4"), ProxyResolution::P720, false);
        pool.enqueue_proxy(ctx, mk(id_b, "b.mp4"), ProxyResolution::P720, false);
        std::thread::sleep(Duration::from_millis(80));
        // Cancelling media A drops any buffered events for A while leaving B's event intact.
        pool.cancel_proxy_for(id_a);
        let mut seen = Vec::new();
        while let Ok(ev) = pool.try_recv_proxy() {
            seen.push(ev.media_id());
        }
        assert!(
            !seen.contains(&id_a),
            "cancelled media_id A must not deliver stale proxy events"
        );
        // Bounded export wait returns promptly when idle.
        let t0 = Instant::now();
        pool.cancel_for_export_and_wait(Duration::from_millis(200));
        assert!(t0.elapsed() < Duration::from_millis(150));
    }
}

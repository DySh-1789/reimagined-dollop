use crossbeam_channel::{Receiver, Sender, TryRecvError, bounded};
use kadr_audio::WaveformPeaks;
use kadr_core::{MediaAsset, MediaId};
use kadr_media::{Thumbnail, load_or_generate_thumbnail, load_or_generate_waveform, probe};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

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

#[derive(Default)]
struct QueueState {
    imports: VecDeque<MediaTask>,
    analyses: VecDeque<MediaTask>,
    quit: bool,
}

pub type ImportResult = Result<MediaAsset, (PathBuf, String)>;
pub type RelocateResult = Result<(MediaId, MediaAsset), (MediaId, PathBuf, String)>;

/// Bounded 2-thread background media pool for import/relocate probing, thumbnail generation, and
/// waveform extraction so bulk imports never flood CPU/disk or starve playback.
pub struct MediaWorkerPool {
    state: Arc<(Mutex<QueueState>, Condvar)>,
    generation: Arc<AtomicU64>,
    handles: Vec<JoinHandle<()>>,
    thumb_rx: Option<Receiver<(u64, MediaId, Thumbnail)>>,
    wave_rx: Option<Receiver<(u64, MediaId, WaveformPeaks)>>,
    import_rx: Option<Receiver<(u64, ImportResult)>>,
    relocate_rx: Option<Receiver<(u64, RelocateResult)>>,
}

impl MediaWorkerPool {
    pub fn new() -> Self {
        let (thumb_tx, thumb_rx) = bounded(256);
        let (wave_tx, wave_rx) = bounded(256);
        let (import_tx, import_rx) = bounded(256);
        let (relocate_tx, relocate_rx) = bounded(64);
        let state = Arc::new((Mutex::new(QueueState::default()), Condvar::new()));
        let generation = Arc::new(AtomicU64::new(1));

        let mut handles = Vec::with_capacity(2);
        for idx in 0..2 {
            let st = Arc::clone(&state);
            let gen_arc = Arc::clone(&generation);
            let t_tx: Sender<(u64, MediaId, Thumbnail)> = thumb_tx.clone();
            let w_tx: Sender<(u64, MediaId, WaveformPeaks)> = wave_tx.clone();
            let i_tx: Sender<(u64, ImportResult)> = import_tx.clone();
            let r_tx: Sender<(u64, RelocateResult)> = relocate_tx.clone();
            if let Ok(h) = thread::Builder::new()
                .name(format!("kadr-media-bg-{idx}"))
                .spawn(move || Self::worker_loop(st, gen_arc, t_tx, w_tx, i_tx, r_tx))
            {
                handles.push(h);
            }
        }

        Self {
            state,
            generation,
            handles,
            thumb_rx: Some(thumb_rx),
            wave_rx: Some(wave_rx),
            import_rx: Some(import_rx),
            relocate_rx: Some(relocate_rx),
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

    fn worker_loop(
        state: Arc<(Mutex<QueueState>, Condvar)>,
        generation: Arc<AtomicU64>,
        thumb_tx: Sender<(u64, MediaId, Thumbnail)>,
        wave_tx: Sender<(u64, MediaId, WaveformPeaks)>,
        import_tx: Sender<(u64, ImportResult)>,
        relocate_tx: Sender<(u64, RelocateResult)>,
    ) {
        let (lock, cv) = &*state;
        loop {
            let task = {
                let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if guard.quit {
                        return;
                    }
                    if let Some(t) = guard.imports.pop_front() {
                        break t;
                    }
                    if let Some(t) = guard.analyses.pop_front() {
                        break t;
                    }
                    guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
                }
            };

            match task {
                MediaTask::Import { path, gen_id, ctx } => {
                    if generation.load(Ordering::Acquire) != gen_id {
                        continue;
                    }
                    let res = probe(&path).map_err(|e| (path, e.to_string()));
                    if generation.load(Ordering::Acquire) != gen_id {
                        continue;
                    }
                    if import_tx.send((gen_id, res)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
                MediaTask::Relocate {
                    media_id,
                    path,
                    gen_id,
                    ctx,
                } => {
                    if generation.load(Ordering::Acquire) != gen_id {
                        continue;
                    }
                    let res = match probe(&path) {
                        Ok(mut probed) => {
                            probed.id = media_id;
                            Ok((media_id, probed))
                        }
                        Err(e) => Err((media_id, path, e.to_string())),
                    };
                    if generation.load(Ordering::Acquire) != gen_id {
                        continue;
                    }
                    if relocate_tx.send((gen_id, res)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
                MediaTask::Analyze {
                    asset,
                    sample_rate,
                    gen_id,
                    ctx,
                } => {
                    if generation.load(Ordering::Acquire) != gen_id || !asset.path.exists() {
                        continue;
                    }
                    if let Ok(thumb) = load_or_generate_thumbnail(&asset) {
                        if generation.load(Ordering::Acquire) != gen_id {
                            continue;
                        }
                        if thumb_tx.send((gen_id, asset.id, thumb)).is_err() {
                            return;
                        }
                        ctx.request_repaint();
                    }
                    if asset.audio.is_some()
                        && generation.load(Ordering::Acquire) == gen_id
                        && let Ok(peaks) = load_or_generate_waveform(&asset, sample_rate)
                        && generation.load(Ordering::Acquire) == gen_id
                    {
                        if wave_tx.send((gen_id, asset.id, peaks)).is_err() {
                            return;
                        }
                        ctx.request_repaint();
                    }
                }
            }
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

    pub fn cancel_pending_tasks(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        {
            let (lock, _) = &*self.state;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.imports.clear();
            guard.analyses.clear();
        }
        if let Some(rx) = &self.thumb_rx {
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
}

impl Drop for MediaWorkerPool {
    fn drop(&mut self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        {
            let (lock, cv) = &*self.state;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.quit = true;
            guard.imports.clear();
            guard.analyses.clear();
            cv.notify_all();
        }
        // Drop receivers BEFORE joining workers so any thread blocked on a full bounded
        // channel immediately wakes with `SendError` instead of deadlocking on exit.
        self.thumb_rx.take();
        self.wave_rx.take();
        self.import_rx.take();
        self.relocate_rx.take();
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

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
}

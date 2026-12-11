use crossbeam_channel::{Receiver, Sender, bounded};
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

/// Bounded 2-thread background media pool for import probing, thumbnail generation, and
/// waveform extraction so bulk imports never flood CPU/disk or starve playback.
pub struct MediaWorkerPool {
    state: Arc<(Mutex<QueueState>, Condvar)>,
    generation: Arc<AtomicU64>,
    handles: Vec<JoinHandle<()>>,
    pub thumb_rx: Receiver<(MediaId, Thumbnail)>,
    pub wave_rx: Receiver<(MediaId, WaveformPeaks)>,
    pub import_rx: Receiver<Result<MediaAsset, (PathBuf, String)>>,
}

impl MediaWorkerPool {
    pub fn new() -> Self {
        let (thumb_tx, thumb_rx) = bounded(256);
        let (wave_tx, wave_rx) = bounded(256);
        let (import_tx, import_rx) = bounded(256);
        let state = Arc::new((Mutex::new(QueueState::default()), Condvar::new()));
        let generation = Arc::new(AtomicU64::new(1));

        let mut handles = Vec::with_capacity(2);
        for idx in 0..2 {
            let st = Arc::clone(&state);
            let gen_arc = Arc::clone(&generation);
            let t_tx: Sender<(MediaId, Thumbnail)> = thumb_tx.clone();
            let w_tx: Sender<(MediaId, WaveformPeaks)> = wave_tx.clone();
            let i_tx: Sender<Result<MediaAsset, (PathBuf, String)>> = import_tx.clone();
            if let Ok(h) = thread::Builder::new()
                .name(format!("kadr-media-bg-{idx}"))
                .spawn(move || Self::worker_loop(st, gen_arc, t_tx, w_tx, i_tx))
            {
                handles.push(h);
            }
        }

        Self {
            state,
            generation,
            handles,
            thumb_rx,
            wave_rx,
            import_rx,
        }
    }

    fn worker_loop(
        state: Arc<(Mutex<QueueState>, Condvar)>,
        generation: Arc<AtomicU64>,
        thumb_tx: Sender<(MediaId, Thumbnail)>,
        wave_tx: Sender<(MediaId, WaveformPeaks)>,
        import_tx: Sender<Result<MediaAsset, (PathBuf, String)>>,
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
                MediaTask::Import { path, ctx } => {
                    let res = probe(&path).map_err(|e| (path, e.to_string()));
                    let _ = import_tx.send(res);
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
                        let _ = thumb_tx.send((asset.id, thumb));
                        ctx.request_repaint();
                    }
                    if asset.audio.is_some()
                        && generation.load(Ordering::Acquire) == gen_id
                        && let Ok(peaks) = load_or_generate_waveform(&asset, sample_rate)
                        && generation.load(Ordering::Acquire) == gen_id
                    {
                        let _ = wave_tx.send((asset.id, peaks));
                        ctx.request_repaint();
                    }
                }
            }
        }
    }

    pub fn enqueue_import(&self, ctx: egui::Context, path: PathBuf) {
        let (lock, cv) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.imports.push_back(MediaTask::Import { path, ctx });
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

    pub fn cancel_pending_analyses(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        let (lock, _) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.analyses.clear();
    }
}

impl Drop for MediaWorkerPool {
    fn drop(&mut self) {
        {
            let (lock, cv) = &*self.state;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.quit = true;
            guard.imports.clear();
            guard.analyses.clear();
            cv.notify_all();
        }
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}

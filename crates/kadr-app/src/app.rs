use crate::dialogs::export::{self, ExportDialogEvent, ExportDialogState};
use crate::media_workers::MediaWorkerPool;
use crate::panels::{
    self, AppAction, PoolTab, preview::PreviewQuality, timeline::TimelineViewState,
};
use crate::shortcuts::{self, ShortcutAction};
use crossbeam_channel::{Receiver, Sender, unbounded};
use eframe::egui_wgpu;
use egui::{Color32, ColorImage, TextureHandle, TextureOptions};
use kadr_audio::WaveformCache;
use kadr_core::{
    AddClips, Clip, ClipId, Command, History, LinkId, MediaId, MemoryBudgetPreset, Project,
    Rational, RelocateMedia, RemoveClips, RemoveTransition, SplitAt, Time, Track, TrackId,
    TrackKind, TransitionId, has_newer_autosave, load_project, remove_autosave, save_project,
    write_autosave,
};
use kadr_playback::{PlaybackEngine, PlaybackState};
use kadr_render::{Compositor, CompositorPrecision, GpuContext, wgpu};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub struct CliOptions {
    pub open_project: Option<PathBuf>,
    pub seek_secs: Option<f64>,
    pub screenshot_path: Option<PathBuf>,
}

struct ScreenshotRunner {
    out_path: PathBuf,
    frames_seen: u32,
    requested: bool,
    done: Arc<AtomicBool>,
}

struct RecoveryPrompt {
    main_path: Option<PathBuf>,
    autosave_path: PathBuf,
}

pub struct KadrApp {
    project: Project,
    project_path: Option<PathBuf>,
    history: History,
    playback: PlaybackEngine,
    compositor: Compositor,
    render_state: egui_wgpu::RenderState,
    preview_tex_id: egui::TextureId,
    preview_dims: (u32, u32),
    preview_target_dims: (u32, u32),
    preview_quality: PreviewQuality,
    memory_preset: MemoryBudgetPreset,
    compact_vram_pref: bool,
    compact_vram: bool,

    thumbnails: HashMap<MediaId, TextureHandle>,
    waveforms: WaveformCache,
    missing_media: HashSet<MediaId>,
    media_workers: MediaWorkerPool,

    pool_tab: PoolTab,
    selected_clip: Option<ClipId>,
    selected_transition: Option<(TrackId, TransitionId)>,
    timeline_state: TimelineViewState,
    export_dialog: Option<ExportDialogState>,
    recovery_prompt: Option<RecoveryPrompt>,
    close_confirm_open: bool,
    allow_close: bool,

    status_msg: Option<(String, Instant)>,
    /// True whenever the project has edits not explicitly saved to the main `.kadr` file.
    unsaved_changes: bool,
    /// True when the latest edits have not yet been flushed to `.autosave`.
    autosave_dirty: bool,
    edit_revision: u64,
    autosave_in_flight: Arc<AtomicBool>,
    autosave_result_tx: Sender<(u64, Result<(), String>)>,
    autosave_result_rx: Receiver<(u64, Result<(), String>)>,
    last_autosave: Instant,
    last_rendered_hash: u64,
    last_rendered_rev: u64,
    screenshot: Option<ScreenshotRunner>,
}

impl KadrApp {
    pub fn new(cc: &eframe::CreationContext<'_>, cli: CliOptions) -> Self {
        configure_dark_theme(&cc.egui_ctx);

        let memory_preset = cc
            .storage
            .and_then(|s| s.get_string("kadr_ram_preset"))
            .and_then(|v| MemoryBudgetPreset::from_key(&v))
            .unwrap_or_default();
        let compact_vram_pref = cc
            .storage
            .and_then(|s| s.get_string("kadr_compact_vram"))
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or_else(|| memory_preset.budget().compact_vram);
        let preview_quality = cc
            .storage
            .and_then(|s| s.get_string("kadr_preview_quality"))
            .and_then(|v| PreviewQuality::from_key(&v))
            .unwrap_or_default();

        let render_state = cc
            .wgpu_render_state
            .clone()
            .expect("eframe must be initialized with wgpu renderer");

        let mut opened_path = cli.open_project;
        let mut init_status: Option<(String, Instant)> = None;
        let mut project = if let Some(path) = &opened_path {
            match load_project(path) {
                Ok(p) => p,
                Err(e) => {
                    tracing::error!("failed to load project {}: {e}", path.display());
                    init_status = Some((
                        format!("Failed to open {}: {e}", path.display()),
                        Instant::now(),
                    ));
                    opened_path = None;
                    Project::new("Untitled")
                }
            }
        } else {
            Project::new("Untitled")
        };

        if project.timeline.video_tracks.is_empty() {
            project = Project::new(project.name);
        }

        let gpu = GpuContext::from_shared_with_adapter(
            render_state.device.clone(),
            render_state.queue.clone(),
            &render_state.adapter,
        );
        let compact_vram = compact_vram_pref || !gpu.supports_rgba16float;
        let precision = if compact_vram {
            CompositorPrecision::Compact8Unorm
        } else {
            CompositorPrecision::Linear16Float
        };
        let init_dims = panels::preview::compute_preview_target_dims(
            project.settings.width,
            project.settings.height,
            960,
            540,
            preview_quality.scale(),
        );
        let mut compositor =
            Compositor::new_with_precision(gpu, init_dims.0, init_dims.1, precision);
        compositor.render_to_preview(init_dims.0, init_dims.1, &[]);

        let preview_tex_id = render_state.renderer.write().register_native_texture(
            &render_state.device,
            compositor.preview_view(),
            wgpu::FilterMode::Linear,
        );
        let preview_dims = init_dims;

        let ctx_clone = cc.egui_ctx.clone();
        let repaint = Arc::new(move || ctx_clone.request_repaint());
        let mut playback = PlaybackEngine::with_default_audio_or_null_budget(
            project.clone(),
            repaint,
            memory_preset.budget(),
        );
        playback.set_decode_scale_div(preview_quality.decode_scale_div());

        if let Some(seek_s) = cli.seek_secs {
            playback.seek(Time::from_secs_f64(seek_s));
        } else if project.timeline.duration() > Time::ZERO {
            playback.seek(Time::ZERO);
        }

        let initial_clip = if opened_path.is_some() {
            project
                .timeline
                .video_tracks
                .first()
                .and_then(|t| t.clips.first())
                .map(|c| c.id)
        } else {
            None
        };

        let recovery_prompt = if cli.screenshot_path.is_none() {
            has_newer_autosave(opened_path.as_deref()).map(|autosave| RecoveryPrompt {
                main_path: opened_path.clone(),
                autosave_path: autosave,
            })
        } else {
            None
        };

        let (autosave_result_tx, autosave_result_rx) = unbounded();
        let mut app = Self {
            project,
            project_path: opened_path,
            history: History::new(),
            playback,
            compositor,
            render_state,
            preview_tex_id,
            preview_dims,
            preview_target_dims: init_dims,
            preview_quality,
            memory_preset,
            compact_vram_pref,
            compact_vram,
            thumbnails: HashMap::new(),
            waveforms: WaveformCache::default(),
            missing_media: HashSet::new(),
            media_workers: MediaWorkerPool::new(),
            pool_tab: PoolTab::Media,
            selected_clip: initial_clip,
            selected_transition: None,
            timeline_state: TimelineViewState::default(),
            export_dialog: None,
            recovery_prompt,
            close_confirm_open: false,
            allow_close: false,
            status_msg: init_status,
            unsaved_changes: false,
            autosave_dirty: false,
            edit_revision: 0,
            autosave_in_flight: Arc::new(AtomicBool::new(false)),
            autosave_result_tx,
            autosave_result_rx,
            last_autosave: Instant::now(),
            last_rendered_hash: u64::MAX,
            last_rendered_rev: u64::MAX,
            screenshot: cli.screenshot_path.map(|out_path| ScreenshotRunner {
                out_path,
                frames_seen: 0,
                requested: false,
                done: Arc::new(AtomicBool::new(false)),
            }),
        };

        app.refresh_missing_media();

        // Trigger bounded background thumbnail/waveform generation for any pre-loaded project assets
        for asset in app
            .project
            .media
            .assets
            .values()
            .cloned()
            .collect::<Vec<_>>()
        {
            if !app.missing_media.contains(&asset.id) {
                app.spawn_asset_analysis(cc.egui_ctx.clone(), asset);
            }
        }
        app
    }

    fn set_status(&mut self, msg: impl Into<String>) {
        self.status_msg = Some((msg.into(), Instant::now()));
    }

    fn mark_dirty(&mut self) {
        self.unsaved_changes = true;
        self.autosave_dirty = true;
        self.edit_revision = self.edit_revision.wrapping_add(1);
    }

    fn export_is_running(&self) -> bool {
        self.export_dialog
            .as_ref()
            .is_some_and(ExportDialogState::is_running)
    }

    fn refresh_missing_media(&mut self) {
        self.missing_media.clear();
        for asset in self.project.media.assets.values() {
            if !asset.path.exists() {
                self.missing_media.insert(asset.id);
            }
        }
        if !self.missing_media.is_empty() {
            self.set_status(format!(
                "{} media file(s) missing — see Media Pool to relocate",
                self.missing_media.len()
            ));
        }
    }

    fn sync_after_project_change(&mut self) {
        self.thumbnails
            .retain(|id, _| self.project.media.assets.contains_key(id));
        self.waveforms
            .entries
            .retain(|id, _| self.project.media.assets.contains_key(id));
        self.missing_media
            .retain(|id| self.project.media.assets.contains_key(id));
        self.mark_dirty();
        self.playback.sync_project(&self.project);
    }

    fn execute_command(&mut self, cmd: Box<dyn Command>) {
        let label = cmd.label().to_string();
        let props_only = label == "Edit Clip Properties";
        match self.history.execute(&mut self.project, cmd) {
            Ok(()) => {
                if props_only {
                    self.mark_dirty();
                    self.playback.sync_clip_props(&self.project);
                } else {
                    self.sync_after_project_change();
                }
            }
            Err(e) => {
                self.set_status(format!("{label} blocked: {e}"));
            }
        }
    }

    fn spawn_asset_analysis(&self, ctx: egui::Context, asset: kadr_core::MediaAsset) {
        self.media_workers
            .enqueue_analysis(ctx, asset, self.project.settings.sample_rate);
    }

    fn import_paths(&mut self, ctx: &egui::Context, paths: &[PathBuf]) {
        if paths.is_empty() {
            return;
        }
        self.set_status(format!("Importing {} file(s)...", paths.len()));
        for path in paths.iter().cloned() {
            self.media_workers.enqueue_import(ctx.clone(), path);
        }
    }

    fn add_asset_to_timeline(
        &mut self,
        asset_id: MediaId,
        target_track: Option<TrackId>,
        at_time: Option<Time>,
    ) {
        let Some(asset) = self.project.media.get(asset_id).cloned() else {
            return;
        };
        let dur = asset.duration;
        if dur <= Time::ZERO {
            return;
        }

        let v_track_id = target_track
            .and_then(|id| {
                self.project
                    .timeline
                    .find_track(id)
                    .filter(|t| t.kind == TrackKind::Video)
                    .map(|t| t.id)
            })
            .or_else(|| self.project.timeline.video_tracks.first().map(|t| t.id));
        let a_track_id = target_track
            .and_then(|id| {
                self.project
                    .timeline
                    .find_track(id)
                    .filter(|t| t.kind == TrackKind::Audio)
                    .map(|t| t.id)
            })
            .or_else(|| self.project.timeline.audio_tracks.first().map(|t| t.id));

        let track_free_at = |trk: &Track, start: Time| -> bool {
            !trk.locked
                && !trk
                    .clips
                    .iter()
                    .any(|c| !(start + dur <= c.timeline_start || start >= c.timeline_end()))
        };

        let compute_start = |trk_id: TrackId, desired: Option<Time>| -> Time {
            let Some(trk) = self.project.timeline.find_track(trk_id) else {
                return Time::ZERO;
            };
            if let Some(d) = desired
                && track_free_at(trk, d)
            {
                return d;
            }
            trk.duration()
        };

        let mut placements = Vec::new();
        let has_v = asset.video.is_some();
        let has_a = asset.audio.is_some();
        let link = (has_v && has_a).then(LinkId::new);

        match (&asset.video, v_track_id, &asset.audio, a_track_id) {
            (Some(v), Some(v_trk), Some(a), Some(pref_a_trk)) => {
                let candidate_t = compute_start(v_trk, at_time);
                let free_a = self
                    .project
                    .timeline
                    .find_track(pref_a_trk)
                    .filter(|t| track_free_at(t, candidate_t))
                    .map(|t| t.id)
                    .or_else(|| {
                        self.project
                            .timeline
                            .audio_tracks
                            .iter()
                            .find(|t| track_free_at(t, candidate_t))
                            .map(|t| t.id)
                    });

                let (chosen_a_trk, chosen_start) = if let Some(a_id) = free_a {
                    (a_id, candidate_t)
                } else {
                    let v_end = self
                        .project
                        .timeline
                        .find_track(v_trk)
                        .map(|t| t.duration())
                        .unwrap_or(Time::ZERO);
                    let a_end = self
                        .project
                        .timeline
                        .find_track(pref_a_trk)
                        .map(|t| t.duration())
                        .unwrap_or(Time::ZERO);
                    (pref_a_trk, v_end.max(a_end))
                };

                let mut vc = Clip::new(asset.id, v.stream_index, chosen_start, Time::ZERO, dur);
                vc.link = link;
                let mut ac = Clip::new(asset.id, a.stream_index, chosen_start, Time::ZERO, dur);
                ac.link = link;
                self.selected_clip = Some(vc.id);
                placements.push((v_trk, vc));
                placements.push((chosen_a_trk, ac));
            }
            (Some(v), Some(v_trk), _, _) => {
                let start_t = compute_start(v_trk, at_time);
                let mut vc = Clip::new(asset.id, v.stream_index, start_t, Time::ZERO, dur);
                vc.link = link;
                self.selected_clip = Some(vc.id);
                placements.push((v_trk, vc));
            }
            (_, _, Some(a), Some(a_trk)) => {
                let start_t = compute_start(a_trk, at_time);
                let mut ac = Clip::new(asset.id, a.stream_index, start_t, Time::ZERO, dur);
                ac.link = link;
                self.selected_clip = Some(ac.id);
                placements.push((a_trk, ac));
            }
            _ => {}
        }

        if !placements.is_empty() {
            self.execute_command(Box::new(AddClips::new(placements)));
        }
    }

    fn split_selected_or_under_playhead(&mut self) {
        let t = self.playback.playhead();
        let target = self
            .selected_clip
            .filter(|&id| {
                self.project
                    .timeline
                    .find_clip(id)
                    .is_some_and(|(_, c)| t > c.timeline_start && t < c.timeline_end())
            })
            .or_else(|| {
                self.project
                    .timeline
                    .all_tracks()
                    .flat_map(|trk| trk.clips.iter())
                    .find(|c| t > c.timeline_start && t < c.timeline_end())
                    .map(|c| c.id)
            });

        if let Some(clip_id) = target {
            self.execute_command(Box::new(SplitAt::new(clip_id, t, false)));
        } else {
            self.set_status("Move playhead inside a clip to split");
        }
    }

    fn delete_selected(&mut self) {
        if let Some((trk_id, tr_id)) = self.selected_transition.take() {
            self.execute_command(Box::new(RemoveTransition::new(trk_id, tr_id)));
            return;
        }
        if let Some(clip_id) = self.selected_clip.take() {
            self.execute_command(Box::new(RemoveClips::new(vec![clip_id], false)));
        }
    }

    fn save_current_project(&mut self, force_dialog: bool) -> bool {
        let dest = if force_dialog || self.project_path.is_none() {
            rfd::FileDialog::new()
                .add_filter("Kadr Project", &["kadr"])
                .set_file_name(format!("{}.kadr", self.project.name))
                .save_file()
        } else {
            self.project_path.clone()
        };
        if let Some(path) = dest {
            let prev_path = self.project_path.clone();
            match save_project(&self.project, &path) {
                Ok(()) => {
                    self.project_path = Some(path.clone());
                    self.unsaved_changes = false;
                    self.autosave_dirty = false;
                    remove_autosave(prev_path.as_deref());
                    remove_autosave(Some(&path));
                    self.set_status(format!("Saved {}", path.display()));
                    return true;
                }
                Err(e) => self.set_status(format!("Save error: {e}")),
            }
        }
        false
    }

    fn reset_project_state(
        &mut self,
        ctx: &egui::Context,
        project: Project,
        path: Option<PathBuf>,
    ) {
        self.media_workers.cancel_pending_tasks();
        self.project = project;
        self.project_path = path;
        self.history.clear();
        self.selected_clip = None;
        self.selected_transition = None;
        self.timeline_state = TimelineViewState::default();
        self.thumbnails.clear();
        self.waveforms.entries.clear();
        self.unsaved_changes = false;
        self.autosave_dirty = false;
        self.edit_revision = self.edit_revision.wrapping_add(1);
        self.last_autosave = Instant::now();
        self.refresh_missing_media();
        self.playback.pause();
        self.playback.sync_project(&self.project);
        self.playback.seek(Time::ZERO);
        for asset in self
            .project
            .media
            .assets
            .values()
            .cloned()
            .collect::<Vec<_>>()
        {
            if !self.missing_media.contains(&asset.id) {
                self.spawn_asset_analysis(ctx.clone(), asset);
            }
        }
    }

    fn open_project_dialog(&mut self, ctx: &egui::Context) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("Kadr Project", &["kadr"])
            .pick_file()
        {
            if let Some(auto) = has_newer_autosave(Some(&path)) {
                match load_project(&path) {
                    Ok(proj) => {
                        self.reset_project_state(ctx, proj, Some(path.clone()));
                        self.recovery_prompt = Some(RecoveryPrompt {
                            main_path: Some(path),
                            autosave_path: auto,
                        });
                    }
                    Err(e) => self.set_status(format!("Open failed: {e}")),
                }
            } else {
                match load_project(&path) {
                    Ok(proj) => {
                        self.reset_project_state(ctx, proj, Some(path.clone()));
                        self.set_status(format!("Loaded {}", path.display()));
                    }
                    Err(e) => self.set_status(format!("Open failed: {e}")),
                }
            }
        }
    }

    fn open_import_dialog(&mut self, ctx: &egui::Context) {
        if let Some(files) = rfd::FileDialog::new()
            .add_filter(
                "Media Files",
                &[
                    "mp4", "mov", "mkv", "webm", "avi", "wav", "mp3", "aac", "flac", "png", "jpg",
                    "jpeg", "webp", "bmp",
                ],
            )
            .pick_files()
        {
            self.import_paths(ctx, &files);
        }
    }

    fn relocate_asset(&mut self, ctx: &egui::Context, media_id: MediaId) {
        let Some(existing_name) = self.project.media.get(media_id).map(|a| a.name.clone()) else {
            return;
        };
        if let Some(new_path) = rfd::FileDialog::new()
            .set_title(format!("Locate missing file: {existing_name}"))
            .pick_file()
        {
            self.set_status(format!("Probing relocated file for {existing_name}..."));
            self.media_workers
                .enqueue_relocate(ctx.clone(), media_id, new_path);
        }
    }

    fn apply_memory_preset(&mut self, preset: MemoryBudgetPreset) {
        self.memory_preset = preset;
        let budget = preset.budget();
        self.playback.set_memory_budget(budget);
        self.set_compact_vram(budget.compact_vram);
        self.set_status(format!("Memory preset: {}", preset.label()));
    }

    fn set_compact_vram(&mut self, compact: bool) {
        self.compact_vram_pref = compact;
        let effective = compact || !self.compositor.context().supports_rgba16float;
        let changed = self.compact_vram != effective;
        self.compact_vram = effective;
        let precision = if effective {
            CompositorPrecision::Compact8Unorm
        } else {
            CompositorPrecision::Linear16Float
        };
        self.compositor.set_precision(precision);
        if changed {
            // Force egui_wgpu texture rebind since Compact8Unorm uses canvas_unorm_view directly.
            self.preview_dims = (0, 0);
        }
        self.last_rendered_hash = u64::MAX;
    }

    fn ensure_preview_updated(&mut self, snap: &kadr_playback::ResolvedFrameSet) {
        let w = self
            .preview_target_dims
            .0
            .clamp(2, self.project.settings.width.max(2));
        let h = self
            .preview_target_dims
            .1
            .clamp(2, self.project.settings.height.max(2));
        let rev = self.history.revision();

        if snap.content_hash == self.last_rendered_hash
            && rev == self.last_rendered_rev
            && (w, h) == self.preview_dims
        {
            return;
        }

        let layers = snap.as_render_layers();
        self.compositor.render_to_preview(w, h, &layers);
        if (w, h) != self.preview_dims {
            self.render_state
                .renderer
                .write()
                .update_egui_texture_from_wgpu_texture(
                    &self.render_state.device,
                    self.compositor.preview_view(),
                    wgpu::FilterMode::Linear,
                    self.preview_tex_id,
                );
            self.preview_dims = (w, h);
        }
        self.last_rendered_hash = snap.content_hash;
        self.last_rendered_rev = rev;
    }

    fn handle_shortcut(&mut self, ctx: &egui::Context, act: ShortcutAction) {
        match act {
            ShortcutAction::TogglePlay => self.playback.toggle_play(),
            ShortcutAction::ShuttleBack => self.playback.shuttle(-1.0),
            ShortcutAction::ShuttlePause => self.playback.pause(),
            ShortcutAction::ShuttleForward => {
                let next = match self.playback.state() {
                    PlaybackState::Playing { rate } if rate >= 1.0 => (rate * 2.0).min(4.0),
                    _ => 1.0,
                };
                self.playback.shuttle(next);
            }
            ShortcutAction::StepPrevFrame => self.playback.step_frames(-1),
            ShortcutAction::StepNextFrame => self.playback.step_frames(1),
            ShortcutAction::SplitAtPlayhead => self.split_selected_or_under_playhead(),
            ShortcutAction::DeleteSelected => self.delete_selected(),
            ShortcutAction::Undo => {
                if self.history.undo(&mut self.project) {
                    self.sync_after_project_change();
                }
            }
            ShortcutAction::Redo => {
                if let Ok(true) = self.history.redo(&mut self.project) {
                    self.sync_after_project_change();
                }
            }
            ShortcutAction::Save => {
                let _ = self.save_current_project(false);
            }
            ShortcutAction::Open => self.open_project_dialog(ctx),
            ShortcutAction::Export => {
                if !self.export_is_running() {
                    self.export_dialog =
                        Some(ExportDialogState::new(&self.project, self.compact_vram));
                }
            }
            ShortcutAction::Import => self.open_import_dialog(ctx),
        }
    }
}

impl eframe::App for KadrApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let export_running = self.export_is_running();
        let ui_locked = export_running || self.recovery_prompt.is_some();

        // Intercept window close when there are unsaved changes or an active export
        if ctx.input(|i| i.viewport().close_requested())
            && !self.allow_close
            && self.screenshot.is_none()
            && (self.unsaved_changes || export_running)
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.close_confirm_open = true;
        }

        // Drain background autosave completions; clear autosave_dirty (NOT unsaved_changes) only
        // if write succeeded and no newer edits occurred.
        while let Ok((rev, res)) = self.autosave_result_rx.try_recv() {
            match res {
                Ok(()) => {
                    if rev == self.edit_revision {
                        self.autosave_dirty = false;
                    }
                }
                Err(err) => {
                    self.autosave_dirty = true;
                    self.set_status(format!("Autosave failed: {err}"));
                }
            }
        }

        // Drain bounded async thumbnail / waveform completions (cap GPU uploads to 4/frame)
        const MAX_THUMBS_PER_FRAME: usize = 4;
        let mut thumbs_uploaded = 0usize;
        while thumbs_uploaded < MAX_THUMBS_PER_FRAME
            && let Ok((id, thumb)) = self.media_workers.try_recv_thumb()
        {
            if self.project.media.assets.contains_key(&id) {
                let img = ColorImage::from_rgba_unmultiplied(
                    [thumb.width as usize, thumb.height as usize],
                    &thumb.rgba8,
                );
                let tex = ctx.load_texture(format!("thumb_{}", id.0), img, TextureOptions::LINEAR);
                self.thumbnails.insert(id, tex);
                thumbs_uploaded += 1;
            }
        }
        if thumbs_uploaded == MAX_THUMBS_PER_FRAME {
            ctx.request_repaint();
        }
        while let Ok((id, peaks)) = self.media_workers.try_recv_wave() {
            if self.project.media.assets.contains_key(&id) {
                self.waveforms.entries.insert(id, peaks);
            }
        }
        // Defer applying Import / Relocate completions while export or recovery modal is active so
        // they cannot mutate the project or rebuild playback caches during export.
        if !ui_locked {
            let mut imported_count = 0usize;
            let mut last_imported_name = None;
            while let Ok(res) = self.media_workers.try_recv_import() {
                match res {
                    Ok(asset) => {
                        let name = asset.name.clone();
                        let asset_copy = asset.clone();
                        match self.history.execute(
                            &mut self.project,
                            Box::new(kadr_core::ImportMedia::new(asset)),
                        ) {
                            Ok(()) => {
                                self.spawn_asset_analysis(ctx.clone(), asset_copy);
                                imported_count += 1;
                                last_imported_name = Some(name);
                            }
                            Err(e) => {
                                self.set_status(format!("Import blocked: {e}"));
                            }
                        }
                    }
                    Err((path, err)) => {
                        self.set_status(format!("Failed to import {}: {err}", path.display()));
                    }
                }
            }
            if imported_count > 0 {
                self.sync_after_project_change();
                if imported_count == 1
                    && let Some(name) = last_imported_name
                {
                    self.set_status(format!("Imported {name}"));
                } else {
                    self.set_status(format!("Imported {imported_count} file(s)"));
                }
            }
            while let Ok(res) = self.media_workers.try_recv_relocate() {
                match res {
                    Ok((media_id, probed)) => {
                        let new_name = probed.name.clone();
                        let probed_copy = probed.clone();
                        let before_rev = self.history.revision();
                        self.execute_command(Box::new(RelocateMedia::new(media_id, probed)));
                        if self.history.revision() != before_rev {
                            self.refresh_missing_media();
                            self.spawn_asset_analysis(ctx.clone(), probed_copy);
                            self.set_status(format!("Relocated {new_name}"));
                        }
                    }
                    Err((_media_id, path, err)) => {
                        self.set_status(format!("Relocate failed for {}: {err}", path.display()));
                    }
                }
            }
        }

        // OS drag-and-drop file import (blocked while export or recovery modal is active)
        if !ui_locked {
            let dropped: Vec<PathBuf> = ctx.input(|i| {
                i.raw
                    .dropped_files
                    .iter()
                    .map(|f| f.path().to_path_buf())
                    .collect()
            });
            if !dropped.is_empty() {
                self.import_paths(&ctx, &dropped);
            }
        }

        // Keyboard shortcuts (blocked while export, recovery modal, or close modal is active)
        if !ui_locked
            && !self.close_confirm_open
            && let Some(act) = shortcuts::poll_shortcuts(&ctx)
        {
            self.handle_shortcut(&ctx, act);
        }

        // Advance playback clock & maintain smooth FPS repaint only while playing
        let (_, resolved) = self.playback.tick_and_snapshot();
        if matches!(self.playback.state(), PlaybackState::Playing { .. }) {
            let interval =
                Duration::from_secs_f64(1.0 / self.project.settings.fps.as_f64().max(1.0));
            ctx.request_repaint_after(interval);
        }

        // 60-second non-blocking periodic autosave (only when dirty and not already running)
        if self.autosave_dirty {
            let elapsed = self.last_autosave.elapsed();
            let interval = Duration::from_secs(60);
            if elapsed >= interval {
                if self
                    .autosave_in_flight
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    let rev = self.edit_revision;
                    self.last_autosave = Instant::now();
                    let proj_snapshot = self.project.clone();
                    let path_snapshot = self.project_path.clone();
                    let flag = Arc::clone(&self.autosave_in_flight);
                    let flag_err = Arc::clone(&self.autosave_in_flight);
                    let res_tx = self.autosave_result_tx.clone();
                    let cb_ctx = ctx.clone();
                    if std::thread::Builder::new()
                        .name("kadr-autosave".into())
                        .spawn(move || {
                            let res = write_autosave(&proj_snapshot, path_snapshot.as_deref())
                                .map(|_| ())
                                .map_err(|e| {
                                    tracing::warn!("background autosave failed: {e}");
                                    e.to_string()
                                });
                            let _ = res_tx.send((rev, res));
                            flag.store(false, Ordering::Release);
                            cb_ctx.request_repaint();
                        })
                        .is_err()
                    {
                        flag_err.store(false, Ordering::Release);
                    }
                }
            } else {
                // Ensure idle UI still wakes up to trigger periodic autosave after 60s
                ctx.request_repaint_after(interval.saturating_sub(elapsed));
            }
        }

        // Update GPU preview texture only when dirty
        self.ensure_preview_updated(&resolved);

        let mut actions: Vec<AppAction> = Vec::new();

        // Top toolbar
        egui::Panel::top("top_bar")
            .frame(
                egui::Frame::side_top_panel(&ctx.global_style())
                    .fill(Color32::from_rgb(20, 22, 27)),
            )
            .show(ui, |ui| {
                ui.add_enabled_ui(!ui_locked, |ui| {
                    ui.horizontal(|ui| {
                        ui.strong(
                            egui::RichText::new("KADR").color(Color32::from_rgb(56, 189, 248)),
                        );
                        ui.separator();
                        if ui.button("New").clicked() {
                            remove_autosave(self.project_path.as_deref());
                            self.reset_project_state(&ctx, Project::new("Untitled"), None);
                            self.set_status("New project created");
                        }
                        if ui.button("Open").clicked() {
                            self.open_project_dialog(&ctx);
                        }
                        if ui.button("Save").clicked() {
                            let _ = self.save_current_project(false);
                        }
                        if ui.button("Import").clicked() {
                            actions.push(AppAction::OpenImportDialog);
                        }
                        ui.separator();
                        if ui
                            .add_enabled(self.history.can_undo(), egui::Button::new("Undo"))
                            .on_hover_text(self.history.undo_label().unwrap_or("Nothing to undo"))
                            .clicked()
                            && self.history.undo(&mut self.project)
                        {
                            self.sync_after_project_change();
                        }
                        if ui
                            .add_enabled(self.history.can_redo(), egui::Button::new("Redo"))
                            .on_hover_text(self.history.redo_label().unwrap_or("Nothing to redo"))
                            .clicked()
                            && let Ok(true) = self.history.redo(&mut self.project)
                        {
                            self.sync_after_project_change();
                        }
                        if ui
                            .button("Split")
                            .on_hover_text("Split at Playhead (S)")
                            .clicked()
                        {
                            self.split_selected_or_under_playhead();
                        }
                        ui.separator();

                        let seq_label = format!(
                            "{}x{} · {:.0}fps",
                            self.project.settings.width,
                            self.project.settings.height,
                            self.project.settings.fps.as_f64()
                        );
                        egui::ComboBox::from_id_salt("seq_preset")
                            .selected_text(seq_label)
                            .show_ui(ui, |ui| {
                                for (label, w, h, fps) in [
                                    ("1080p 30fps", 1920, 1080, Rational::fps(30, 1)),
                                    ("1080p 60fps", 1920, 1080, Rational::fps(60, 1)),
                                    ("4K 30fps", 3840, 2160, Rational::fps(30, 1)),
                                    ("720p 30fps", 1280, 720, Rational::fps(30, 1)),
                                    (
                                        "Vertical 9:16 (1080x1920)",
                                        1080,
                                        1920,
                                        Rational::fps(30, 1),
                                    ),
                                ] {
                                    if ui.selectable_label(false, label).clicked() {
                                        self.project.settings.width = w;
                                        self.project.settings.height = h;
                                        self.project.settings.fps = fps;
                                        self.mark_dirty();
                                        self.playback.sync_project(&self.project);
                                    }
                                }
                            });

                        let mut chosen_preset = self.memory_preset;
                        egui::ComboBox::from_id_salt("ram_budget")
                            .width(110.0)
                            .selected_text(format!("RAM: {}", self.memory_preset.short_label()))
                            .show_ui(ui, |ui| {
                                for p in MemoryBudgetPreset::all() {
                                    ui.selectable_value(&mut chosen_preset, p, p.label());
                                }
                            })
                            .response
                            .on_hover_text("Cache & decoder worker memory budget");
                        if chosen_preset != self.memory_preset {
                            self.apply_memory_preset(chosen_preset);
                        }

                        let mut vram_8bit = self.compact_vram;
                        let supports_16f = self.compositor.context().supports_rgba16float;
                        if ui
                            .add_enabled(
                                supports_16f,
                                egui::Checkbox::new(&mut vram_8bit, "8-bit VRAM"),
                            )
                            .on_hover_text(if supports_16f {
                                "Use Rgba8UnormSrgb render targets (halves VRAM for <=2 GB iGPUs)"
                            } else {
                                "Adapter lacks float16 filtering; 8-bit VRAM mode active"
                            })
                            .changed()
                        {
                            self.set_compact_vram(vram_8bit);
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .button(egui::RichText::new("Export MP4").strong())
                                .clicked()
                                && !export_running
                            {
                                self.export_dialog =
                                    Some(ExportDialogState::new(&self.project, self.compact_vram));
                            }
                            if let Some((msg, when)) = &self.status_msg {
                                if when.elapsed() < Duration::from_secs(5) {
                                    ui.colored_label(Color32::from_rgb(250, 204, 21), msg);
                                } else {
                                    self.status_msg = None;
                                }
                            }
                        });
                    });
                });
            });

        // Bottom timeline
        let timeline_min_h = 140.0;
        let timeline_max_h = (ui.available_rect_before_wrap().height() * 0.75).max(timeline_min_h);
        let timeline_resp = egui::Panel::bottom("timeline_panel")
            .resizable(true)
            .default_size(300.0)
            .min_size(timeline_min_h)
            .max_size(timeline_max_h)
            .show_separator_line(true)
            .frame(
                egui::Frame::side_top_panel(&ctx.global_style())
                    .fill(Color32::from_rgb(18, 20, 25)),
            )
            .show(ui, |ui| {
                ui.add_enabled_ui(!ui_locked, |ui| {
                    panels::timeline::show(
                        ui,
                        &self.project,
                        &mut self.playback,
                        &self.thumbnails,
                        &self.waveforms,
                        &self.missing_media,
                        self.selected_clip,
                        self.selected_transition,
                        &mut self.timeline_state,
                        &mut actions,
                    );
                });
            });
        let tl_resize_cursor = ctx.output(|o| {
            matches!(
                o.cursor_icon,
                egui::CursorIcon::ResizeVertical
                    | egui::CursorIcon::ResizeNorth
                    | egui::CursorIcon::ResizeSouth
            )
        });
        let tl_resize_active = tl_resize_cursor
            && ctx.input(|i| i.pointer.primary_down())
            && self.export_dialog.is_none();
        let tl_resize_hovered =
            tl_resize_cursor && !tl_resize_active && self.export_dialog.is_none();

        // Left Media Pool / Transitions
        egui::Panel::left("media_pool_panel")
            .resizable(true)
            .default_size(270.0)
            .min_size(200.0)
            .frame(
                egui::Frame::side_top_panel(&ctx.global_style())
                    .fill(Color32::from_rgb(22, 24, 30)),
            )
            .show(ui, |ui| {
                ui.add_enabled_ui(!ui_locked, |ui| {
                    panels::media_pool::show(
                        ui,
                        &self.project,
                        &self.thumbnails,
                        &self.missing_media,
                        &mut self.pool_tab,
                        &mut actions,
                    );
                });
            });

        // Right Inspector
        egui::Panel::right("inspector_panel")
            .resizable(true)
            .default_size(265.0)
            .min_size(200.0)
            .frame(
                egui::Frame::side_top_panel(&ctx.global_style())
                    .fill(Color32::from_rgb(22, 24, 30)),
            )
            .show(ui, |ui| {
                ui.add_enabled_ui(!ui_locked, |ui| {
                    panels::inspector::show(
                        ui,
                        &self.project,
                        self.selected_clip,
                        self.selected_transition,
                        &mut actions,
                    );
                });
            });

        // Center GPU Preview
        let mut desired_preview_dims = self.preview_target_dims;
        let prev_preview_quality = self.preview_quality;
        egui::CentralPanel::default()
            .frame(
                egui::Frame::central_panel(&ctx.global_style()).fill(Color32::from_rgb(14, 15, 19)),
            )
            .show(ui, |ui| {
                ui.add_enabled_ui(!ui_locked, |ui| {
                    desired_preview_dims = panels::preview::show(
                        ui,
                        &self.project,
                        &mut self.playback,
                        self.preview_tex_id,
                        &mut self.preview_quality,
                    );
                });
            });
        if self.preview_quality != prev_preview_quality {
            self.playback
                .set_decode_scale_div(self.preview_quality.decode_scale_div());
        }
        if desired_preview_dims != self.preview_target_dims {
            self.preview_target_dims = desired_preview_dims;
            ctx.request_repaint();
        }

        // Highlight the top resize handle of timeline_panel so it stands out cleanly on hover/drag
        {
            let tl_rect = timeline_resp.response.rect;
            let divider_y = tl_rect.top();
            if tl_resize_active {
                ui.painter().hline(
                    tl_rect.x_range(),
                    divider_y,
                    egui::Stroke::new(3.0, Color32::from_rgb(56, 189, 248)),
                );
            } else if tl_resize_hovered {
                ui.painter().hline(
                    tl_rect.x_range(),
                    divider_y,
                    egui::Stroke::new(2.5, Color32::from_rgb(96, 165, 250)),
                );
            }
            let pill_col = if tl_resize_active {
                Color32::from_rgb(56, 189, 248)
            } else if tl_resize_hovered {
                Color32::from_rgb(147, 197, 253)
            } else {
                Color32::from_rgb(76, 84, 102)
            };
            let pill_rect = egui::Rect::from_center_size(
                egui::pos2(tl_rect.center().x, divider_y),
                egui::vec2(44.0, 3.0),
            );
            ui.painter()
                .rect_filled(pill_rect, egui::CornerRadius::same(2), pill_col);
        }

        // Process panel actions
        for action in actions {
            match action {
                AppAction::OpenImportDialog => self.open_import_dialog(&ctx),
                AppAction::RelocateAsset(media_id) => self.relocate_asset(&ctx, media_id),
                AppAction::AddAssetToTimeline {
                    asset_id,
                    target_track,
                    at_time,
                } => self.add_asset_to_timeline(asset_id, target_track, at_time),
                AppAction::ExecuteCommand(cmd) => self.execute_command(cmd),
                AppAction::SelectClip(cid) => {
                    self.selected_clip = cid;
                    self.selected_transition = None;
                }
                AppAction::SelectTransition(tid) => {
                    self.selected_transition = tid;
                    self.selected_clip = None;
                }
                AppAction::SetStatus(msg) => self.set_status(msg),
            }
        }

        // Export modal (flush playback caches while exporting so RAM does not double)
        match export::show(&ctx, &self.project, &mut self.export_dialog) {
            ExportDialogEvent::Started => self.playback.release_caches_for_export(),
            ExportDialogEvent::Finished(enc_name) => {
                self.playback.sync_project(&self.project);
                if let Some(enc) = enc_name {
                    self.set_status(format!("Export finished (encoder: {enc})"));
                }
            }
            ExportDialogEvent::None => {}
        }

        // Close confirmation modal (unsaved edits or active export)
        if self.close_confirm_open {
            let mut close_now = false;
            let mut dismiss = false;
            let is_exporting = self.export_is_running();
            egui::Window::new(if is_exporting {
                "Export In Progress"
            } else {
                "Unsaved Changes"
            })
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(&ctx, |ui| {
                ui.set_min_width(340.0);
                if is_exporting {
                    ui.label("An export is currently running. Cancel it and quit?");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Cancel Export & Quit").clicked() {
                            if let Some(dlg) = &mut self.export_dialog {
                                dlg.cancel_and_join();
                            }
                            close_now = true;
                        }
                        if ui.button("Keep Exporting").clicked() {
                            dismiss = true;
                        }
                    });
                } else {
                    ui.label("You have unsaved changes. Save before closing?");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Save & Quit").clicked() && self.save_current_project(false) {
                            close_now = true;
                        }
                        if ui.button("Discard & Quit").clicked() {
                            self.unsaved_changes = false;
                            self.autosave_dirty = false;
                            remove_autosave(self.project_path.as_deref());
                            close_now = true;
                        }
                        if ui.button("Cancel").clicked() {
                            dismiss = true;
                        }
                    });
                }
            });
            if close_now {
                self.close_confirm_open = false;
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else if dismiss {
                self.close_confirm_open = false;
            }
        }

        // Autosave recovery modal (on launch or opening a project with a newer .autosave)
        if let Some(prompt) = self.recovery_prompt.take() {
            let mut decision: Option<bool> = None;
            egui::Window::new("Recover Autosave")
                .order(egui::Order::Foreground)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(&ctx, |ui| {
                    ui.set_min_width(360.0);
                    ui.label("A newer autosave file was found:");
                    ui.monospace(prompt.autosave_path.display().to_string());
                    ui.add_space(6.0);
                    ui.label("Restore unsaved edits or discard the autosave?");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Recover Autosave").clicked() {
                            decision = Some(true);
                        }
                        if ui.button("Discard").clicked() {
                            decision = Some(false);
                        }
                    });
                });
            match decision {
                Some(true) => match load_project(&prompt.autosave_path) {
                    Ok(proj) => {
                        self.reset_project_state(&ctx, proj, prompt.main_path);
                        self.mark_dirty();
                        self.set_status("Recovered autosave — save project to keep changes");
                    }
                    Err(e) => self.set_status(format!("Autosave load failed: {e}")),
                },
                Some(false) => {
                    remove_autosave(prompt.main_path.as_deref());
                }
                None => {
                    self.recovery_prompt = Some(prompt);
                }
            }
        }

        // Automated headless screenshot capture (for visual verification)
        if let Some(shot) = &mut self.screenshot {
            shot.frames_seen += 1;
            if shot.done.load(Ordering::Acquire) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else if !shot.requested {
                let expected_assets = self.project.media.assets.len();
                let ready = shot.frames_seen >= 25
                    || (shot.frames_seen >= 8
                        && !resolved.layers.is_empty()
                        && self.thumbnails.len() >= expected_assets);
                if ready {
                    shot.requested = true;
                    let out_path = shot.out_path.clone();
                    let done = Arc::clone(&shot.done);
                    let cb_ctx = ctx.clone();
                    ctx.request_screenshot(move |img| {
                        save_color_image_png(&img, &out_path);
                        done.store(true, Ordering::Release);
                        cb_ctx.request_repaint();
                    });
                } else {
                    ctx.request_repaint_after(Duration::from_millis(50));
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(50));
            }
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        storage.set_string("kadr_ram_preset", self.memory_preset.as_key().to_string());
        storage.set_string(
            "kadr_compact_vram",
            if self.compact_vram_pref { "1" } else { "0" }.to_string(),
        );
        storage.set_string(
            "kadr_preview_quality",
            self.preview_quality.as_key().to_string(),
        );
    }

    fn on_exit(&mut self) {
        if let Some(dlg) = &mut self.export_dialog {
            dlg.cancel_and_join();
        }
        if !self.unsaved_changes && self.recovery_prompt.is_none() {
            remove_autosave(self.project_path.as_deref());
        }
    }
}

fn save_color_image_png(img: &ColorImage, path: &Path) {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = std::fs::create_dir_all(parent);
    }
    let w = img.width() as u32;
    let h = img.height() as u32;
    let raw: Vec<u8> = img.as_raw().to_vec();
    if let Some(buf) = image::RgbaImage::from_raw(w, h, raw)
        && let Err(e) = buf.save(path)
    {
        tracing::error!("failed to save screenshot {}: {e}", path.display());
    }
}

fn configure_dark_theme(ctx: &egui::Context) {
    ctx.global_style_mut(|style| {
        let visuals = &mut style.visuals;
        *visuals = egui::Visuals::dark();
        visuals.panel_fill = Color32::from_rgb(20, 22, 27);
        visuals.window_fill = Color32::from_rgb(24, 26, 32);
        visuals.widgets.noninteractive.bg_fill = Color32::from_rgb(28, 31, 38);
        visuals.widgets.noninteractive.bg_stroke =
            egui::Stroke::new(1.0, Color32::from_rgb(52, 58, 72));
        visuals.widgets.inactive.bg_fill = Color32::from_rgb(38, 42, 52);
        visuals.widgets.hovered.bg_fill = Color32::from_rgb(50, 56, 70);
        visuals.widgets.active.bg_fill = Color32::from_rgb(56, 189, 248);
        visuals.selection.bg_fill = Color32::from_rgb(37, 99, 235);
        style.interaction.resize_grab_radius_side = 6.0;
    });
}

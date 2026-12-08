use crate::dialogs::export::{self, ExportDialogEvent, ExportDialogState};
use crate::panels::{self, AppAction, PoolTab, timeline::TimelineViewState};
use crate::shortcuts::{self, ShortcutAction};
use crossbeam_channel::{Receiver, Sender, unbounded};
use eframe::egui_wgpu;
use egui::{Color32, ColorImage, TextureHandle, TextureOptions};
use kadr_audio::{WaveformCache, WaveformPeaks};
use kadr_core::{
    AddClips, Clip, ClipId, Command, History, LinkId, MediaAsset, MediaId, Project, Rational,
    RemoveClips, RemoveTransition, SplitAt, Time, Track, TrackId, TrackKind, TransitionId,
    autosave_path, load_project, save_project, write_autosave,
};
use kadr_media::{Thumbnail, load_or_generate_thumbnail, load_or_generate_waveform, probe};
use kadr_playback::{PlaybackEngine, PlaybackState};
use kadr_render::{Compositor, GpuContext, wgpu};
use std::collections::HashMap;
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

    thumbnails: HashMap<MediaId, TextureHandle>,
    thumb_tx: Sender<(MediaId, Thumbnail)>,
    thumb_rx: Receiver<(MediaId, Thumbnail)>,

    waveforms: WaveformCache,
    wave_tx: Sender<(MediaId, WaveformPeaks)>,
    wave_rx: Receiver<(MediaId, WaveformPeaks)>,
    import_tx: Sender<Result<MediaAsset, (PathBuf, String)>>,
    import_rx: Receiver<Result<MediaAsset, (PathBuf, String)>>,

    pool_tab: PoolTab,
    selected_clip: Option<ClipId>,
    selected_transition: Option<(TrackId, TransitionId)>,
    timeline_state: TimelineViewState,
    export_dialog: Option<ExportDialogState>,

    status_msg: Option<(String, Instant)>,
    last_autosave: Instant,
    last_rendered_hash: u64,
    last_rendered_rev: u64,
    screenshot: Option<ScreenshotRunner>,
}

impl KadrApp {
    pub fn new(cc: &eframe::CreationContext<'_>, cli: CliOptions) -> Self {
        configure_dark_theme(&cc.egui_ctx);

        let render_state = cc
            .wgpu_render_state
            .clone()
            .expect("eframe must be initialized with wgpu renderer");

        let mut project = if let Some(path) = &cli.open_project {
            match load_project(path) {
                Ok(p) => p,
                Err(e) => {
                    tracing::error!("failed to load project {}: {e}", path.display());
                    Project::new("Untitled")
                }
            }
        } else {
            Project::new("Untitled")
        };

        if project.timeline.video_tracks.is_empty() {
            project = Project::new(project.name);
        }

        let gpu = GpuContext::from_shared(render_state.device.clone(), render_state.queue.clone());
        let init_dims = panels::preview::compute_preview_target_dims(
            project.settings.width,
            project.settings.height,
            960,
            540,
        );
        let mut compositor = Compositor::new(gpu, init_dims.0, init_dims.1);
        compositor.render_to_preview(init_dims.0, init_dims.1, &[]);

        let preview_tex_id = render_state.renderer.write().register_native_texture(
            &render_state.device,
            compositor.preview_view(),
            wgpu::FilterMode::Linear,
        );
        let preview_dims = init_dims;

        let ctx_clone = cc.egui_ctx.clone();
        let repaint = Arc::new(move || ctx_clone.request_repaint());
        let mut playback = PlaybackEngine::with_default_audio_or_null(project.clone(), repaint);

        if let Some(seek_s) = cli.seek_secs {
            playback.seek(Time::from_secs_f64(seek_s));
        } else if project.timeline.duration() > Time::ZERO {
            playback.seek(Time::ZERO);
        }

        let (thumb_tx, thumb_rx) = unbounded();
        let (wave_tx, wave_rx) = unbounded();
        let (import_tx, import_rx) = unbounded();

        let initial_clip = if cli.open_project.is_some() {
            project
                .timeline
                .video_tracks
                .first()
                .and_then(|t| t.clips.first())
                .map(|c| c.id)
        } else {
            None
        };

        let app = Self {
            project,
            project_path: cli.open_project,
            history: History::new(),
            playback,
            compositor,
            render_state,
            preview_tex_id,
            preview_dims,
            preview_target_dims: init_dims,
            thumbnails: HashMap::new(),
            thumb_tx,
            thumb_rx,
            waveforms: WaveformCache::default(),
            wave_tx,
            wave_rx,
            import_tx,
            import_rx,
            pool_tab: PoolTab::Media,
            selected_clip: initial_clip,
            selected_transition: None,
            timeline_state: TimelineViewState::default(),
            export_dialog: None,
            status_msg: None,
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

        // Trigger background thumbnail/waveform generation for any pre-loaded project assets
        for asset in app
            .project
            .media
            .assets
            .values()
            .cloned()
            .collect::<Vec<_>>()
        {
            app.spawn_asset_analysis(cc.egui_ctx.clone(), asset);
        }
        app
    }

    fn set_status(&mut self, msg: impl Into<String>) {
        self.status_msg = Some((msg.into(), Instant::now()));
    }

    fn sync_after_project_change(&mut self) {
        self.thumbnails
            .retain(|id, _| self.project.media.assets.contains_key(id));
        self.waveforms
            .entries
            .retain(|id, _| self.project.media.assets.contains_key(id));
        self.playback.sync_project(&self.project);
    }

    fn execute_command(&mut self, cmd: Box<dyn Command>) {
        let label = cmd.label().to_string();
        match self.history.execute(&mut self.project, cmd) {
            Ok(()) => {
                self.sync_after_project_change();
            }
            Err(e) => {
                self.set_status(format!("{label} blocked: {e}"));
            }
        }
    }

    fn spawn_asset_analysis(&self, ctx: egui::Context, asset: MediaAsset) {
        let t_tx = self.thumb_tx.clone();
        let t_asset = asset.clone();
        let t_ctx = ctx.clone();
        rayon::spawn(move || {
            if let Ok(thumb) = load_or_generate_thumbnail(&t_asset) {
                let _ = t_tx.send((t_asset.id, thumb));
                t_ctx.request_repaint();
            }
        });

        if asset.audio.is_some() {
            let w_tx = self.wave_tx.clone();
            let sr = self.project.settings.sample_rate;
            rayon::spawn(move || {
                if let Ok(peaks) = load_or_generate_waveform(&asset, sr) {
                    let _ = w_tx.send((asset.id, peaks));
                    ctx.request_repaint();
                }
            });
        }
    }

    fn import_paths(&mut self, ctx: &egui::Context, paths: &[PathBuf]) {
        if paths.is_empty() {
            return;
        }
        self.set_status(format!("Importing {} file(s)...", paths.len()));
        for path in paths.iter().cloned() {
            let tx = self.import_tx.clone();
            let cb_ctx = ctx.clone();
            rayon::spawn(move || {
                let res = probe(&path).map_err(|e| (path, e.to_string()));
                let _ = tx.send(res);
                cb_ctx.request_repaint();
            });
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

    fn save_current_project(&mut self, force_dialog: bool) {
        let dest = if force_dialog || self.project_path.is_none() {
            rfd::FileDialog::new()
                .add_filter("Kadr Project", &["kadr"])
                .set_file_name(format!("{}.kadr", self.project.name))
                .save_file()
        } else {
            self.project_path.clone()
        };
        if let Some(path) = dest {
            match save_project(&self.project, &path) {
                Ok(()) => {
                    self.project_path = Some(path.clone());
                    self.set_status(format!("Saved {}", path.display()));
                }
                Err(e) => self.set_status(format!("Save error: {e}")),
            }
        }
    }

    fn reset_project_state(
        &mut self,
        ctx: &egui::Context,
        project: Project,
        path: Option<PathBuf>,
    ) {
        self.project = project;
        self.project_path = path;
        self.history.clear();
        self.selected_clip = None;
        self.selected_transition = None;
        self.timeline_state = TimelineViewState::default();
        self.thumbnails.clear();
        self.waveforms.entries.clear();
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
            self.spawn_asset_analysis(ctx.clone(), asset);
        }
    }

    fn open_project_dialog(&mut self, ctx: &egui::Context) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("Kadr Project", &["kadr"])
            .pick_file()
        {
            match load_project(&path) {
                Ok(proj) => {
                    self.reset_project_state(ctx, proj, Some(path.clone()));
                    self.set_status(format!("Loaded {}", path.display()));
                }
                Err(e) => self.set_status(format!("Open failed: {e}")),
            }
        }
    }

    fn open_import_dialog(&mut self, ctx: &egui::Context) {
        if let Some(files) = rfd::FileDialog::new()
            .add_filter(
                "Media Files",
                &[
                    "mp4", "mov", "mkv", "webm", "avi", "wav", "mp3", "aac", "flac", "png", "jpg",
                    "jpeg", "webp",
                ],
            )
            .pick_files()
        {
            self.import_paths(ctx, &files);
        }
    }

    fn ensure_preview_updated(&mut self) {
        let w = self
            .preview_target_dims
            .0
            .clamp(2, self.project.settings.width.max(2));
        let h = self
            .preview_target_dims
            .1
            .clamp(2, self.project.settings.height.max(2));
        let snap = self.playback.snapshot_layers();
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
            ShortcutAction::Save => self.save_current_project(false),
            ShortcutAction::Open => self.open_project_dialog(ctx),
            ShortcutAction::Export => {
                self.export_dialog = Some(ExportDialogState::new(&self.project));
            }
            ShortcutAction::Import => self.open_import_dialog(ctx),
        }
    }
}

impl eframe::App for KadrApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        // Drain async thumbnail / waveform completions (ignore assets already removed/undone)
        while let Ok((id, thumb)) = self.thumb_rx.try_recv() {
            if self.project.media.assets.contains_key(&id) {
                let img = ColorImage::from_rgba_unmultiplied(
                    [thumb.width as usize, thumb.height as usize],
                    &thumb.rgba8,
                );
                let tex = ctx.load_texture(format!("thumb_{}", id.0), img, TextureOptions::LINEAR);
                self.thumbnails.insert(id, tex);
            }
        }
        while let Ok((id, peaks)) = self.wave_rx.try_recv() {
            if self.project.media.assets.contains_key(&id) {
                self.waveforms.entries.insert(id, peaks);
            }
        }
        while let Ok(res) = self.import_rx.try_recv() {
            match res {
                Ok(asset) => {
                    let name = asset.name.clone();
                    let asset_copy = asset.clone();
                    self.execute_command(Box::new(kadr_core::ImportMedia::new(asset)));
                    self.spawn_asset_analysis(ctx.clone(), asset_copy);
                    self.set_status(format!("Imported {name}"));
                }
                Err((path, err)) => {
                    self.set_status(format!("Failed to import {}: {err}", path.display()));
                }
            }
        }

        // OS drag-and-drop file import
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

        // Keyboard shortcuts
        if let Some(act) = shortcuts::poll_shortcuts(&ctx) {
            self.handle_shortcut(&ctx, act);
        }

        // Advance playback clock & maintain smooth FPS repaint only while playing
        let _ = self.playback.tick();
        if matches!(self.playback.state(), PlaybackState::Playing { .. }) {
            let interval =
                Duration::from_secs_f64(1.0 / self.project.settings.fps.as_f64().max(1.0));
            ctx.request_repaint_after(interval);
        }

        // 60-second periodic autosave
        if self.last_autosave.elapsed() >= Duration::from_secs(60) {
            let _ = write_autosave(&self.project, self.project_path.as_deref());
            self.last_autosave = Instant::now();
        }

        // Update GPU preview texture only when dirty
        self.ensure_preview_updated();

        let mut actions: Vec<AppAction> = Vec::new();

        // Top toolbar
        egui::Panel::top("top_bar")
            .frame(
                egui::Frame::side_top_panel(&ctx.global_style())
                    .fill(Color32::from_rgb(20, 22, 27)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.strong(egui::RichText::new("KADR").color(Color32::from_rgb(56, 189, 248)));
                    ui.separator();
                    if ui.button("New").clicked() {
                        self.reset_project_state(&ctx, Project::new("Untitled"), None);
                        self.set_status("New project created");
                    }
                    if ui.button("Open").clicked() {
                        self.open_project_dialog(&ctx);
                    }
                    if ui.button("Save").clicked() {
                        self.save_current_project(false);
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
                                    self.playback.sync_project(&self.project);
                                }
                            }
                        });

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .button(egui::RichText::new("Export MP4").strong())
                            .clicked()
                        {
                            self.export_dialog = Some(ExportDialogState::new(&self.project));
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
                panels::timeline::show(
                    ui,
                    &self.project,
                    &mut self.playback,
                    &self.thumbnails,
                    &self.waveforms,
                    self.selected_clip,
                    self.selected_transition,
                    &mut self.timeline_state,
                    &mut actions,
                );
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
                panels::media_pool::show(
                    ui,
                    &self.project,
                    &self.thumbnails,
                    &mut self.pool_tab,
                    &mut actions,
                );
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
                panels::inspector::show(
                    ui,
                    &self.project,
                    self.selected_clip,
                    self.selected_transition,
                    &mut actions,
                );
            });

        // Center GPU Preview
        let mut desired_preview_dims = self.preview_target_dims;
        egui::CentralPanel::default()
            .frame(
                egui::Frame::central_panel(&ctx.global_style()).fill(Color32::from_rgb(14, 15, 19)),
            )
            .show(ui, |ui| {
                desired_preview_dims = panels::preview::show(
                    ui,
                    &self.project,
                    &mut self.playback,
                    self.preview_tex_id,
                );
            });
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
            ExportDialogEvent::Finished => self.playback.sync_project(&self.project),
            ExportDialogEvent::None => {}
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
                        && !self.playback.snapshot_layers().layers.is_empty()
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

    fn on_exit(&mut self) {
        let _ = write_autosave(&self.project, self.project_path.as_deref());
        let _ = autosave_path(self.project_path.as_deref());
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

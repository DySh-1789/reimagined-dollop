use crate::dialogs::export::{self, ExportDialogEvent, ExportDialogState};
use crate::i18n::Language;
use crate::media_workers::{MediaWorkerPool, ProxyWorkerEvent};
use crate::panels::{
    self, AppAction, EditTool, PoolTab,
    preview::{PreviewGizmoState, PreviewQuality},
    timeline::TimelineViewState,
};
use crate::shortcuts::{self, ShortcutAction};
use crate::workspace::{CommandPaletteState, PaletteCommand, WorkspacePreset};
use crossbeam_channel::{Receiver, Sender, unbounded};
use eframe::egui_wgpu;
use egui::{Color32, ColorImage, TextureHandle, TextureOptions};
use kadr_audio::WaveformCache;
use kadr_core::{
    AddClips, AddMarker, AddTrack, Clip, ClipId, Command, History, LinkId, Marker, MarkerColor,
    MarkerId, MediaId, MemoryBudgetPreset, Project, Rational, RelocateMedia, RemoveClips,
    RemoveTransition, RippleDelete, SplitAt, Time, Track, TrackId, TrackKind, TransitionId,
    UpdateMarker, has_newer_autosave, load_project, remove_autosave, save_project, write_autosave,
};
use kadr_media::{ProxyResolution, ProxyStatus, delete_proxies_for, find_existing_proxy};
use kadr_playback::{PlaybackEngine, PlaybackState, ResolvedFrameSet};
use kadr_render::{Compositor, CompositorPrecision, GpuContext, wgpu};
use std::collections::{BTreeSet, HashMap, HashSet};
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

struct MarkerEditPrompt {
    marker_id: MarkerId,
    label: String,
    color: MarkerColor,
    focus_input: bool,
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
    hw_decode_enabled: bool,
    hw_proxy_encode: bool,
    use_proxies: bool,
    show_gizmos: bool,
    show_safe_margins: bool,
    gizmo_state: PreviewGizmoState,
    workspace: WorkspacePreset,
    lang: Language,
    edit_tool: EditTool,
    command_palette: CommandPaletteState,
    marker_edit: Option<MarkerEditPrompt>,

    thumbnails: HashMap<MediaId, TextureHandle>,
    scrub_strips: HashMap<MediaId, (TextureHandle, u32)>,
    proxy_statuses: HashMap<MediaId, ProxyStatus>,
    waveforms: WaveformCache,
    missing_media: HashSet<MediaId>,
    media_workers: MediaWorkerPool,

    pool_tab: PoolTab,
    selected_clips: BTreeSet<ClipId>,
    primary_selected: Option<ClipId>,
    selected_transition: Option<(TrackId, TransitionId)>,
    clipboard: Vec<(TrackKind, usize, Clip)>,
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
        let hw_decode_enabled = cc
            .storage
            .and_then(|s| s.get_string("kadr_hw_decode"))
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(true);
        let hw_proxy_encode = cc
            .storage
            .and_then(|s| s.get_string("kadr_hw_proxy_encode"))
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(true);
        let use_proxies = cc
            .storage
            .and_then(|s| s.get_string("kadr_use_proxies"))
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let show_gizmos = cc
            .storage
            .and_then(|s| s.get_string("kadr_show_gizmos"))
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(true);
        let show_safe_margins = cc
            .storage
            .and_then(|s| s.get_string("kadr_safe_margins"))
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let workspace = cc
            .storage
            .and_then(|s| s.get_string("kadr_workspace"))
            .and_then(|v| WorkspacePreset::from_key(&v))
            .unwrap_or_default();
        let lang = cc
            .storage
            .and_then(|s| s.get_string("kadr_language"))
            .and_then(|v| Language::from_key(&v))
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
                        format!(
                            "{} {}: {e}",
                            lang.t("Failed to open", "Не удалось открыть"),
                            path.display()
                        ),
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
        playback.set_hw_decode_enabled(hw_decode_enabled);
        playback.set_use_proxies(use_proxies);

        if let Some(seek_s) = cli.seek_secs {
            playback.seek(Time::from_secs_f64(seek_s));
        } else if project.timeline.duration() > Time::ZERO {
            playback.seek(Time::ZERO);
        }

        let mut initial_selected = BTreeSet::new();
        let mut initial_primary = None;
        if opened_path.is_some()
            && let Some(cid) = project
                .timeline
                .video_tracks
                .first()
                .and_then(|t| t.clips.first())
                .map(|c| c.id)
        {
            initial_selected.insert(cid);
            initial_primary = Some(cid);
        }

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
            hw_decode_enabled,
            hw_proxy_encode,
            use_proxies,
            show_gizmos,
            show_safe_margins,
            gizmo_state: PreviewGizmoState::default(),
            workspace,
            lang,
            edit_tool: EditTool::Select,
            command_palette: CommandPaletteState::default(),
            marker_edit: None,
            thumbnails: HashMap::new(),
            scrub_strips: HashMap::new(),
            proxy_statuses: HashMap::new(),
            waveforms: WaveformCache::default(),
            missing_media: HashSet::new(),
            media_workers: MediaWorkerPool::new(),
            pool_tab: PoolTab::Media,
            selected_clips: initial_selected,
            primary_selected: initial_primary,
            selected_transition: None,
            clipboard: Vec::new(),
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
        app.scan_cached_proxies();

        // Trigger bounded background thumbnail/waveform/scrub-strip generation for pre-loaded assets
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

    fn primary_selected_clip(&self) -> Option<ClipId> {
        self.primary_selected
            .filter(|id| self.selected_clips.contains(id))
            .or_else(|| self.selected_clips.iter().next().copied())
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
            let n = self.missing_media.len();
            self.set_status(format!(
                "{n} {}",
                self.lang.t(
                    "media file(s) missing — see Media Pool to relocate",
                    "медиафайл(ов) не найдено — укажите путь в пуле медиа",
                )
            ));
        }
    }

    fn scan_cached_proxies(&mut self) {
        self.proxy_statuses.clear();
        self.playback.clear_proxy_paths();
        let assets: Vec<kadr_core::MediaAsset> =
            self.project.media.assets.values().cloned().collect();
        for asset in assets {
            if asset.video.is_some()
                && !asset.is_image
                && !self.missing_media.contains(&asset.id)
                && let Some((res, path)) = find_existing_proxy(&asset.path)
            {
                self.playback.set_proxy_path(asset.id, Some(path.clone()));
                self.proxy_statuses.insert(
                    asset.id,
                    ProxyStatus::Ready {
                        path,
                        resolution: res,
                    },
                );
            }
        }
    }

    fn scan_proxy_for_asset(&mut self, asset: &kadr_core::MediaAsset) {
        if asset.video.is_some()
            && !asset.is_image
            && asset.path.exists()
            && let Some((res, path)) = find_existing_proxy(&asset.path)
        {
            self.playback.set_proxy_path(asset.id, Some(path.clone()));
            self.proxy_statuses.insert(
                asset.id,
                ProxyStatus::Ready {
                    path,
                    resolution: res,
                },
            );
        }
    }

    fn sync_after_project_change(&mut self) {
        self.thumbnails
            .retain(|id, _| self.project.media.assets.contains_key(id));
        self.scrub_strips
            .retain(|id, _| self.project.media.assets.contains_key(id));
        self.proxy_statuses
            .retain(|id, _| self.project.media.assets.contains_key(id));
        self.waveforms
            .entries
            .retain(|id, _| self.project.media.assets.contains_key(id));
        self.missing_media
            .retain(|id| self.project.media.assets.contains_key(id));
        self.selected_clips
            .retain(|cid| self.project.timeline.find_clip(*cid).is_some());
        if self
            .primary_selected
            .is_some_and(|cid| !self.selected_clips.contains(&cid))
        {
            self.primary_selected = self.selected_clips.iter().next().copied();
        }
        self.mark_dirty();
        self.playback.sync_project(&self.project);
    }

    fn execute_command(&mut self, cmd: Box<dyn Command>) {
        let label = cmd.label().to_string();
        let props_only = cmd.is_clip_props_only();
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
                self.set_status(format!(
                    "{label} {}: {e}",
                    self.lang.t("blocked", "заблокировано")
                ));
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
        self.set_status(format!(
            "{} {}...",
            self.lang.t("Importing", "Импорт"),
            paths.len()
        ));
        for path in paths.iter().cloned() {
            self.media_workers.enqueue_import(ctx.clone(), path);
        }
    }

    fn generate_proxy_for(&mut self, ctx: &egui::Context, media_id: MediaId, res: ProxyResolution) {
        let Some(asset) = self.project.media.get(media_id).cloned() else {
            return;
        };
        if asset.video.is_none() || asset.is_image || self.missing_media.contains(&media_id) {
            return;
        }
        let name = asset.name.clone();
        self.proxy_statuses.insert(
            media_id,
            ProxyStatus::Generating {
                progress: 0.0,
                resolution: res,
            },
        );
        self.media_workers
            .enqueue_proxy(ctx.clone(), asset, res, self.hw_proxy_encode);
        self.set_status(format!(
            "{} ({}) — {name}...",
            self.lang.t("Generating proxy", "Создание прокси"),
            res.label()
        ));
    }

    fn delete_proxy_for(&mut self, media_id: MediaId) {
        if let Some(path) = self.project.media.get(media_id).map(|a| a.path.clone()) {
            // Cancel any in-flight or queued proxy transcode for this asset FIRST so the worker
            // cannot recreate or re-enable the proxy after deletion.
            self.media_workers.cancel_proxy_for(media_id);
            self.proxy_statuses.remove(&media_id);
            self.playback.set_proxy_path(media_id, None);
            let _ = std::thread::Builder::new()
                .name("kadr-proxy-del".into())
                .spawn(move || delete_proxies_for(&path));
            self.set_status(self.lang.t("Proxy deleted", "Прокси удалён"));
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

        let mut next_selected: Option<ClipId> = None;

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
                next_selected = Some(vc.id);
                placements.push((v_trk, vc));
                placements.push((chosen_a_trk, ac));
            }
            (Some(v), Some(v_trk), _, _) => {
                let start_t = compute_start(v_trk, at_time);
                let mut vc = Clip::new(asset.id, v.stream_index, start_t, Time::ZERO, dur);
                vc.link = link;
                next_selected = Some(vc.id);
                placements.push((v_trk, vc));
            }
            (_, _, Some(a), Some(a_trk)) => {
                let start_t = compute_start(a_trk, at_time);
                let mut ac = Clip::new(asset.id, a.stream_index, start_t, Time::ZERO, dur);
                ac.link = link;
                next_selected = Some(ac.id);
                placements.push((a_trk, ac));
            }
            _ => {}
        }

        if !placements.is_empty() {
            let before_rev = self.history.revision();
            self.execute_command(Box::new(AddClips::new(placements)));
            if self.history.revision() != before_rev {
                self.selected_clips.clear();
                if let Some(id) = next_selected {
                    self.selected_clips.insert(id);
                }
                self.primary_selected = next_selected;
                self.selected_transition = None;
            }
        }
    }

    fn split_selected_or_under_playhead(&mut self) {
        let t = self.playback.playhead();
        let target = self
            .selected_clips
            .iter()
            .copied()
            .find(|&id| {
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
            self.set_status(self.lang.t(
                "Move playhead inside a clip to split",
                "Поставьте курсор внутрь клипа для разреза",
            ));
        }
    }

    fn delete_selected(&mut self) {
        if let Some((trk_id, tr_id)) = self.selected_transition {
            let before_rev = self.history.revision();
            self.execute_command(Box::new(RemoveTransition::new(trk_id, tr_id)));
            if self.history.revision() != before_rev {
                self.selected_transition = None;
            }
            return;
        }
        if !self.selected_clips.is_empty() {
            let ids: Vec<ClipId> = self.selected_clips.iter().copied().collect();
            let before_rev = self.history.revision();
            self.execute_command(Box::new(RemoveClips::new(ids, false)));
            if self.history.revision() != before_rev {
                self.selected_clips.clear();
                self.primary_selected = None;
            }
        }
    }

    fn ripple_delete_selected(&mut self) {
        if self.selected_clips.is_empty() {
            return;
        }
        let ids: Vec<ClipId> = self.selected_clips.iter().copied().collect();
        let before_rev = self.history.revision();
        self.execute_command(Box::new(RippleDelete::new(ids, false)));
        if self.history.revision() != before_rev {
            self.selected_clips.clear();
            self.primary_selected = None;
        }
    }

    fn copy_selected_clips(&mut self) {
        if self.selected_clips.is_empty() {
            return;
        }
        let mut expanded = self.selected_clips.clone();
        for &cid in &self.selected_clips {
            if let Some((_, c)) = self.project.timeline.find_clip(cid)
                && let Some(link) = c.link
            {
                for (_, sib) in self.project.timeline.linked_clip_ids(link) {
                    expanded.insert(sib);
                }
            }
        }
        let mut copied: Vec<(TrackKind, usize, Clip)> = Vec::new();
        for (idx, trk) in self.project.timeline.video_tracks.iter().enumerate() {
            for c in &trk.clips {
                if expanded.contains(&c.id) {
                    copied.push((TrackKind::Video, idx, c.clone()));
                }
            }
        }
        for (idx, trk) in self.project.timeline.audio_tracks.iter().enumerate() {
            for c in &trk.clips {
                if expanded.contains(&c.id) {
                    copied.push((TrackKind::Audio, idx, c.clone()));
                }
            }
        }
        let count = copied.len();
        self.clipboard = copied;
        self.set_status(format!(
            "{} {count}",
            self.lang.t("Copied clips:", "Скопировано клипов:")
        ));
    }

    fn paste_clips_at(&mut self, at_time: Option<Time>) {
        if self.clipboard.is_empty() {
            return;
        }
        let paste_t = at_time.unwrap_or_else(|| self.playback.playhead());
        let min_start = self
            .clipboard
            .iter()
            .map(|(_, _, c)| c.timeline_start)
            .min()
            .unwrap_or(Time::ZERO);

        let mut link_remap: HashMap<LinkId, LinkId> = HashMap::new();
        let mut placements: Vec<(TrackId, Clip)> = Vec::new();
        let mut placed_spans: Vec<(TrackId, Time, Time)> = Vec::new();
        let mut new_selection = BTreeSet::new();
        let mut new_primary: Option<ClipId> = None;

        for (kind, pref_idx, orig) in &self.clipboard {
            let offset = orig.timeline_start - min_start;
            let mut new_clip = orig.clone();
            new_clip.id = ClipId::new();
            new_clip.timeline_start = paste_t + offset;
            if let Some(old_link) = orig.link {
                let new_link = *link_remap.entry(old_link).or_default();
                new_clip.link = Some(new_link);
            }
            let tracks = match kind {
                TrackKind::Video => &self.project.timeline.video_tracks,
                TrackKind::Audio => &self.project.timeline.audio_tracks,
            };
            let is_free = |trk: &Track, start: Time, dur: Time| -> bool {
                !trk.locked
                    && !trk
                        .clips
                        .iter()
                        .any(|c| !(start + dur <= c.timeline_start || start >= c.timeline_end()))
                    && !placed_spans
                        .iter()
                        .filter(|(tid, _, _)| *tid == trk.id)
                        .any(|(_, s, e)| !(start + dur <= *s || start >= *e))
            };
            let chosen_trk = tracks
                .get(*pref_idx)
                .filter(|t| is_free(t, new_clip.timeline_start, new_clip.duration))
                .or_else(|| {
                    tracks
                        .iter()
                        .find(|t| is_free(t, new_clip.timeline_start, new_clip.duration))
                });
            if let Some(trk) = chosen_trk {
                if new_primary.is_none() {
                    new_primary = Some(new_clip.id);
                }
                new_selection.insert(new_clip.id);
                placed_spans.push((trk.id, new_clip.timeline_start, new_clip.timeline_end()));
                placements.push((trk.id, new_clip));
            }
        }

        if placements.is_empty() {
            self.set_status(self.lang.t(
                "No free track space at paste position",
                "Нет свободного места на дорожках для вставки",
            ));
            return;
        }
        let before_rev = self.history.revision();
        self.execute_command(Box::new(AddClips::new(placements)));
        if self.history.revision() != before_rev {
            self.selected_clips = new_selection;
            self.primary_selected = new_primary;
            self.selected_transition = None;
        }
    }

    fn add_marker_at(&mut self, time: Time, clip_id: Option<ClipId>) {
        let idx = self.project.timeline.markers.len() + 1;
        let label = format!("M{idx}");
        let marker = match clip_id {
            Some(cid) => Marker::on_clip(cid, time, label, MarkerColor::Yellow),
            None => Marker::timeline(time, label, MarkerColor::Cyan),
        };
        self.execute_command(Box::new(AddMarker::new(marker)));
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
                    self.set_status(format!(
                        "{} {}",
                        self.lang.t("Saved", "Сохранено"),
                        path.display()
                    ));
                    return true;
                }
                Err(e) => self.set_status(format!(
                    "{}: {e}",
                    self.lang.t("Save error", "Ошибка сохранения")
                )),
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
        self.selected_clips.clear();
        self.primary_selected = None;
        self.selected_transition = None;
        self.clipboard.clear();
        self.marker_edit = None;
        self.gizmo_state.clear();
        self.command_palette.open = false;
        self.command_palette.query.clear();
        self.timeline_state = TimelineViewState::default();
        self.thumbnails.clear();
        self.scrub_strips.clear();
        self.proxy_statuses.clear();
        self.waveforms.entries.clear();
        self.unsaved_changes = false;
        self.autosave_dirty = false;
        self.edit_revision = self.edit_revision.wrapping_add(1);
        self.last_autosave = Instant::now();
        self.refresh_missing_media();
        self.playback.pause();
        self.scan_cached_proxies();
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
                    Err(e) => self.set_status(format!(
                        "{}: {e}",
                        self.lang.t("Open failed", "Не удалось открыть")
                    )),
                }
            } else {
                match load_project(&path) {
                    Ok(proj) => {
                        self.reset_project_state(ctx, proj, Some(path.clone()));
                        self.set_status(format!(
                            "{} {}",
                            self.lang.t("Loaded", "Открыто"),
                            path.display()
                        ));
                    }
                    Err(e) => self.set_status(format!(
                        "{}: {e}",
                        self.lang.t("Open failed", "Не удалось открыть")
                    )),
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
            .set_title(format!(
                "{}: {existing_name}",
                self.lang.t("Locate missing file", "Укажите пропавший файл")
            ))
            .pick_file()
        {
            self.set_status(format!(
                "{} {existing_name}...",
                self.lang
                    .t("Probing relocated file for", "Анализ файла для")
            ));
            self.media_workers
                .enqueue_relocate(ctx.clone(), media_id, new_path);
        }
    }

    fn apply_memory_preset(&mut self, preset: MemoryBudgetPreset) {
        self.memory_preset = preset;
        let budget = preset.budget();
        self.playback.set_memory_budget(budget);
        self.set_compact_vram(budget.compact_vram);
        self.set_status(format!(
            "{}: {}",
            self.lang.t("Memory preset", "Пресет памяти"),
            preset.label()
        ));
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

    fn set_hw_decode(&mut self, enabled: bool) {
        self.hw_decode_enabled = enabled;
        self.playback.set_hw_decode_enabled(enabled);
        let backend = self.playback.active_hw_backend().label();
        self.set_status(format!(
            "{}: {backend}",
            self.lang.t("Video decoder", "Видеодекодер")
        ));
    }

    fn set_hw_proxy_encode(&mut self, enabled: bool) {
        self.hw_proxy_encode = enabled;
        self.set_status(if enabled {
            self.lang.t(
                "Hardware proxy encoding ON",
                "Аппаратное кодирование прокси ВКЛ",
            )
        } else {
            self.lang.t(
                "Hardware proxy encoding OFF (CPU)",
                "Аппаратное кодирование прокси ВЫКЛ (CPU)",
            )
        });
    }

    fn set_use_proxies(&mut self, enabled: bool) {
        self.use_proxies = enabled;
        self.playback.set_use_proxies(enabled);
        self.set_status(if enabled {
            self.lang.t(
                "Proxy playback ON (export still uses originals)",
                "Прокси включены (экспорт всегда использует оригиналы)",
            )
        } else {
            self.lang.t("Proxy playback OFF", "Прокси выключены")
        });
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
            ShortcutAction::CommandPalette => self.command_palette.toggle(),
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
            ShortcutAction::RippleDeleteSelected => self.ripple_delete_selected(),
            ShortcutAction::Copy => self.copy_selected_clips(),
            ShortcutAction::Paste => self.paste_clips_at(None),
            ShortcutAction::AddMarker => {
                let ph = self.playback.playhead();
                self.add_marker_at(ph, None);
            }
            ShortcutAction::ToolSelect => self.edit_tool = EditTool::Select,
            ShortcutAction::ToolRipple => self.edit_tool = EditTool::Ripple,
            ShortcutAction::ToolRolling => self.edit_tool = EditTool::Rolling,
            ShortcutAction::ToolSlip => self.edit_tool = EditTool::Slip,
            ShortcutAction::ToolSlide => self.edit_tool = EditTool::Slide,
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
                    self.open_export_dialog();
                }
            }
            ShortcutAction::Import => self.open_import_dialog(ctx),
        }
    }

    fn execute_palette_command(&mut self, ctx: &egui::Context, cmd: PaletteCommand) {
        match cmd {
            PaletteCommand::NewProject => {
                remove_autosave(self.project_path.as_deref());
                self.reset_project_state(ctx, Project::new("Untitled"), None);
                self.set_status(self.lang.t("New project created", "Создан новый проект"));
            }
            PaletteCommand::OpenProject => self.open_project_dialog(ctx),
            PaletteCommand::SaveProject => {
                let _ = self.save_current_project(false);
            }
            PaletteCommand::ImportMedia => self.open_import_dialog(ctx),
            PaletteCommand::ExportMp4 => {
                if !self.export_is_running() {
                    self.open_export_dialog();
                }
            }
            PaletteCommand::Undo => {
                if self.history.undo(&mut self.project) {
                    self.sync_after_project_change();
                }
            }
            PaletteCommand::Redo => {
                if let Ok(true) = self.history.redo(&mut self.project) {
                    self.sync_after_project_change();
                }
            }
            PaletteCommand::SplitAtPlayhead => self.split_selected_or_under_playhead(),
            PaletteCommand::DeleteSelected => self.delete_selected(),
            PaletteCommand::RippleDeleteSelected => self.ripple_delete_selected(),
            PaletteCommand::CopyClips => self.copy_selected_clips(),
            PaletteCommand::PasteClips => self.paste_clips_at(None),
            PaletteCommand::AddMarker => {
                let ph = self.playback.playhead();
                self.add_marker_at(ph, None);
            }
            PaletteCommand::AddVideoTrack => {
                let n = self.project.timeline.video_tracks.len() + 1;
                self.execute_command(Box::new(AddTrack::new(TrackKind::Video, format!("V{n}"))));
            }
            PaletteCommand::AddAudioTrack => {
                let n = self.project.timeline.audio_tracks.len() + 1;
                self.execute_command(Box::new(AddTrack::new(TrackKind::Audio, format!("A{n}"))));
            }
            PaletteCommand::ToggleUseProxies => self.set_use_proxies(!self.use_proxies),
            PaletteCommand::ToggleHwDecode => self.set_hw_decode(!self.hw_decode_enabled),
            PaletteCommand::ToggleHwProxyEncode => {
                self.set_hw_proxy_encode(!self.hw_proxy_encode);
            }
            PaletteCommand::ToggleSafeMargins => self.show_safe_margins = !self.show_safe_margins,
            PaletteCommand::TogglePreviewGizmos => self.show_gizmos = !self.show_gizmos,
            PaletteCommand::ResetAudioClipLed => self.playback.audio_meter().reset_clip(),
            PaletteCommand::ToolSelect => self.edit_tool = EditTool::Select,
            PaletteCommand::ToolRipple => self.edit_tool = EditTool::Ripple,
            PaletteCommand::ToolRolling => self.edit_tool = EditTool::Rolling,
            PaletteCommand::ToolSlip => self.edit_tool = EditTool::Slip,
            PaletteCommand::ToolSlide => self.edit_tool = EditTool::Slide,
            PaletteCommand::WorkspaceEdit => self.workspace = WorkspacePreset::Edit,
            PaletteCommand::WorkspaceColor => self.workspace = WorkspacePreset::Color,
            PaletteCommand::WorkspaceAudio => self.workspace = WorkspacePreset::Audio,
            PaletteCommand::WorkspaceExport => {
                self.workspace = WorkspacePreset::Export;
                if !self.export_is_running() && self.export_dialog.is_none() {
                    self.open_export_dialog();
                }
            }
            PaletteCommand::ToggleLanguage => {
                self.lang = self.lang.toggle();
            }
        }
    }

    fn open_export_dialog(&mut self) {
        self.export_dialog = Some(ExportDialogState::new(
            &self.project,
            self.compact_vram,
            self.hw_decode_enabled,
        ));
    }

    /// Drains background autosave completions; clears `autosave_dirty` (NOT `unsaved_changes`)
    /// only if the write succeeded and no newer edits occurred.
    fn drain_autosave_results(&mut self) {
        while let Ok((rev, res)) = self.autosave_result_rx.try_recv() {
            match res {
                Ok(()) => {
                    if rev == self.edit_revision {
                        self.autosave_dirty = false;
                    }
                }
                Err(err) => {
                    self.autosave_dirty = true;
                    self.set_status(format!(
                        "{}: {err}",
                        self.lang.t("Autosave failed", "Ошибка автосохранения")
                    ));
                }
            }
        }
    }

    /// Drains bounded async thumbnail, scrub-strip, waveform, proxy, import, and relocate
    /// completions while not locked by an active export or recovery modal.
    fn drain_media_workers(&mut self, ctx: &egui::Context) {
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
        let mut strips_uploaded = 0usize;
        while strips_uploaded < 2
            && let Ok((id, strip)) = self.media_workers.try_recv_scrub()
        {
            if self.project.media.assets.contains_key(&id) {
                let img = ColorImage::from_rgba_unmultiplied(
                    [strip.total_width() as usize, strip.frame_height as usize],
                    &strip.rgba8,
                );
                let tex = ctx.load_texture(format!("scrub_{}", id.0), img, TextureOptions::LINEAR);
                self.scrub_strips.insert(id, (tex, strip.frame_count));
                strips_uploaded += 1;
            }
        }
        if thumbs_uploaded == MAX_THUMBS_PER_FRAME || strips_uploaded == 2 {
            ctx.request_repaint();
        }
        while let Ok((id, peaks)) = self.media_workers.try_recv_wave() {
            if self.project.media.assets.contains_key(&id) {
                self.waveforms.entries.insert(id, peaks);
            }
        }
        while let Ok(ev) = self.media_workers.try_recv_proxy() {
            match ev {
                ProxyWorkerEvent::Progress {
                    media_id,
                    resolution,
                    progress,
                } => {
                    if self.project.media.assets.contains_key(&media_id) {
                        self.proxy_statuses.insert(
                            media_id,
                            ProxyStatus::Generating {
                                progress,
                                resolution,
                            },
                        );
                    }
                }
                ProxyWorkerEvent::Ready {
                    media_id,
                    resolution,
                    path,
                } => {
                    if self.project.media.assets.contains_key(&media_id) {
                        self.playback.set_proxy_path(media_id, Some(path.clone()));
                        self.proxy_statuses
                            .insert(media_id, ProxyStatus::Ready { path, resolution });
                        let name = self
                            .project
                            .media
                            .get(media_id)
                            .map(|a| a.name.clone())
                            .unwrap_or_default();
                        self.set_status(format!(
                            "{} ({}) — {name}",
                            self.lang.t("Proxy ready", "Прокси готов"),
                            resolution.label()
                        ));
                    }
                }
                ProxyWorkerEvent::Failed { media_id, error } => {
                    if self.project.media.assets.contains_key(&media_id) {
                        self.proxy_statuses
                            .insert(media_id, ProxyStatus::Failed(error.clone()));
                        self.set_status(format!(
                            "{}: {error}",
                            self.lang.t("Proxy failed", "Ошибка прокси")
                        ));
                    }
                }
            }
        }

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
                            self.scan_proxy_for_asset(&asset_copy);
                            self.spawn_asset_analysis(ctx.clone(), asset_copy);
                            imported_count += 1;
                            last_imported_name = Some(name);
                        }
                        Err(e) => {
                            self.set_status(format!(
                                "{}: {e}",
                                self.lang.t("Import blocked", "Импорт заблокирован")
                            ));
                        }
                    }
                }
                Err((path, err)) => {
                    self.set_status(format!(
                        "{} {}: {err}",
                        self.lang.t("Failed to import", "Не удалось импортировать"),
                        path.display()
                    ));
                }
            }
        }
        if imported_count > 0 {
            self.sync_after_project_change();
            if imported_count == 1
                && let Some(name) = last_imported_name
            {
                self.set_status(format!(
                    "{} {name}",
                    self.lang.t("Imported", "Импортирован")
                ));
            } else {
                self.set_status(format!(
                    "{} {imported_count}",
                    self.lang.t("Imported files:", "Импортировано файлов:")
                ));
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
                        self.scan_proxy_for_asset(&probed_copy);
                        self.spawn_asset_analysis(ctx.clone(), probed_copy);
                        self.set_status(format!(
                            "{} {new_name}",
                            self.lang.t("Relocated", "Восстановлен")
                        ));
                    }
                }
                Err((_media_id, path, err)) => {
                    self.set_status(format!(
                        "{} {}: {err}",
                        self.lang
                            .t("Relocate failed for", "Не удалось восстановить"),
                        path.display()
                    ));
                }
            }
        }
    }

    fn handle_os_file_drops_and_shortcuts(&mut self, ctx: &egui::Context, ui_locked: bool) {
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
                self.import_paths(ctx, &dropped);
            }
        }

        // Keyboard shortcuts (blocked while export dialog, recovery, close, or marker modal is
        // active; Command Palette itself still accepts Ctrl+Shift+P to toggle closed).
        if !ui_locked
            && self.export_dialog.is_none()
            && !self.close_confirm_open
            && self.marker_edit.is_none()
            && let Some(act) = shortcuts::poll_shortcuts(ctx)
            && (act == ShortcutAction::CommandPalette || !self.command_palette.open)
        {
            self.handle_shortcut(ctx, act);
        }
    }

    fn update_playback_and_autosave(&mut self, ctx: &egui::Context) -> ResolvedFrameSet {
        // Advance playback clock & maintain smooth FPS repaint while playing or VU meter decaying
        let (_, resolved) = self.playback.tick_and_snapshot();
        if matches!(self.playback.state(), PlaybackState::Playing { .. }) {
            let interval =
                Duration::from_secs_f64(1.0 / self.project.settings.fps.as_f64().max(1.0));
            ctx.request_repaint_after(interval);
        } else if self.workspace.show_vu_meter() {
            let meter = self.playback.audio_meter();
            let meter_snap = meter.snapshot();
            if meter_snap.peak_l > 0.0
                || meter_snap.peak_r > 0.0
                || meter_snap.rms_l > 0.0
                || meter_snap.rms_r > 0.0
                || meter_snap.hold_l > 0.0
                || meter_snap.hold_r > 0.0
            {
                let dt = ctx.input(|i| i.stable_dt).clamp(0.008, 0.1);
                meter.decay_silence_dt(dt);
                ctx.request_repaint_after(Duration::from_millis(33));
            }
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

        resolved
    }

    fn show_top_toolbar(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        ui_locked: bool,
        export_running: bool,
        actions: &mut Vec<AppAction>,
    ) {
        let lang = self.lang;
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
                        if ui.button(lang.t("New", "Новый")).clicked() {
                            remove_autosave(self.project_path.as_deref());
                            self.reset_project_state(ctx, Project::new("Untitled"), None);
                            self.set_status(lang.t("New project created", "Создан новый проект"));
                        }
                        if ui.button(lang.t("Open", "Открыть")).clicked() {
                            self.open_project_dialog(ctx);
                        }
                        if ui.button(lang.t("Save", "Сохранить")).clicked() {
                            let _ = self.save_current_project(false);
                        }
                        if ui.button(lang.t("Import", "Импорт")).clicked() {
                            actions.push(AppAction::OpenImportDialog);
                        }
                        ui.separator();
                        if ui
                            .add_enabled(
                                self.history.can_undo(),
                                egui::Button::new(lang.t("Undo", "Отмена")),
                            )
                            .on_hover_text(
                                self.history
                                    .undo_label()
                                    .unwrap_or(lang.t("Nothing to undo", "Нечего отменять")),
                            )
                            .clicked()
                            && self.history.undo(&mut self.project)
                        {
                            self.sync_after_project_change();
                        }
                        if ui
                            .add_enabled(
                                self.history.can_redo(),
                                egui::Button::new(lang.t("Redo", "Повтор")),
                            )
                            .on_hover_text(
                                self.history
                                    .redo_label()
                                    .unwrap_or(lang.t("Nothing to redo", "Нечего повторять")),
                            )
                            .clicked()
                            && let Ok(true) = self.history.redo(&mut self.project)
                        {
                            self.sync_after_project_change();
                        }
                        if ui
                            .button(lang.t("Split", "Разрез"))
                            .on_hover_text(
                                lang.t("Split at Playhead (S)", "Разрезать под курсором (S)"),
                            )
                            .clicked()
                        {
                            self.split_selected_or_under_playhead();
                        }
                        ui.separator();

                        // Workspace presets: Edit / Color / Audio / Export
                        for preset in WorkspacePreset::ALL {
                            if ui
                                .selectable_label(self.workspace == preset, preset.label(lang))
                                .clicked()
                            {
                                self.workspace = preset;
                                if preset == WorkspacePreset::Export
                                    && !export_running
                                    && self.export_dialog.is_none()
                                {
                                    self.open_export_dialog();
                                }
                            }
                        }
                        ui.separator();

                        let seq_label = format!(
                            "{}x{} · {:.0}fps",
                            self.project.settings.width,
                            self.project.settings.height,
                            self.project.settings.fps.as_f64()
                        );
                        egui::ComboBox::from_id_salt("seq_preset")
                            .width(116.0)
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
                            .width(96.0)
                            .selected_text(format!("RAM: {}", self.memory_preset.short_label()))
                            .show_ui(ui, |ui| {
                                for p in MemoryBudgetPreset::all() {
                                    ui.selectable_value(&mut chosen_preset, p, p.label());
                                }
                            })
                            .response
                            .on_hover_text(lang.t(
                                "Cache & decoder worker memory budget",
                                "Лимит памяти кэша и декодеров",
                            ));
                        if chosen_preset != self.memory_preset {
                            self.apply_memory_preset(chosen_preset);
                        }

                        let mut vram_8bit = self.compact_vram;
                        let supports_16f = self.compositor.context().supports_rgba16float;
                        if ui
                            .add_enabled(
                                supports_16f,
                                egui::Checkbox::new(&mut vram_8bit, "8-bit"),
                            )
                            .on_hover_text(if supports_16f {
                                lang.t(
                                    "Use Rgba8UnormSrgb render targets (halves VRAM for <=2 GB iGPUs)",
                                    "8-битный рендер (вдвое меньше VRAM для iGPU <=2 ГБ)",
                                )
                            } else {
                                lang.t(
                                    "Adapter lacks float16 filtering; 8-bit VRAM mode active",
                                    "GPU не поддерживает float16; активен режим 8-bit VRAM",
                                )
                            })
                            .changed()
                        {
                            self.set_compact_vram(vram_8bit);
                        }

                        if ui
                            .selectable_label(
                                self.use_proxies,
                                lang.t("Proxies", "Прокси"),
                            )
                            .on_hover_text(lang.t(
                                "Use generated editing proxies during playback (export always uses originals)",
                                "Использовать прокси при монтаже (экспорт всегда рендерит оригиналы)",
                            ))
                            .clicked()
                        {
                            self.set_use_proxies(!self.use_proxies);
                        }

                        let hw_label = format!("HW: {}", self.playback.active_hw_backend().label());
                        if ui
                            .selectable_label(self.hw_decode_enabled, hw_label)
                            .on_hover_text(lang.t(
                                "Toggle hardware video decoding (D3D11VA / VAAPI / CUDA / VideoToolbox with CPU fallback)",
                                "Аппаратное декодирование видео (D3D11VA / VAAPI / CUDA / VideoToolbox с откатом на CPU)",
                            ))
                            .clicked()
                        {
                            self.set_hw_decode(!self.hw_decode_enabled);
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .button(
                                    egui::RichText::new(lang.t("Export MP4", "Экспорт MP4"))
                                        .strong(),
                                )
                                .clicked()
                                && !export_running
                            {
                                self.open_export_dialog();
                            }
                            if ui
                                .button(lang.short_label())
                                .on_hover_text(format!(
                                    "{}: {} — {}",
                                    lang.t("Language", "Язык"),
                                    lang.display_name(),
                                    lang.t(
                                        "click to switch EN / RU",
                                        "нажмите для переключения EN / RU"
                                    )
                                ))
                                .clicked()
                            {
                                self.lang = self.lang.toggle();
                            }
                            if ui
                                .button("Cmd")
                                .on_hover_text(lang.t(
                                    "Command Palette (Ctrl+Shift+P)",
                                    "Палитра команд (Ctrl+Shift+P)",
                                ))
                                .clicked()
                            {
                                self.command_palette.open_fresh();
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
    }

    fn show_workspace_panels(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        ui_locked: bool,
        actions: &mut Vec<AppAction>,
    ) {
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
                        &self.selected_clips,
                        self.selected_transition,
                        self.edit_tool,
                        self.lang,
                        &mut self.timeline_state,
                        actions,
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

        // Left Media Pool / Transitions (shown per workspace preset)
        if self.workspace.show_media_pool() {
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
                            &self.scrub_strips,
                            &self.proxy_statuses,
                            &self.missing_media,
                            &mut self.pool_tab,
                            self.lang,
                            actions,
                        );
                    });
                });
        }

        let primary_selected = self.primary_selected_clip();

        // Right Inspector (shown per workspace preset)
        if self.workspace.show_inspector() {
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
                            &self.selected_clips,
                            primary_selected,
                            self.selected_transition,
                            self.workspace,
                            self.lang,
                            actions,
                        );
                    });
                });
        }

        // Real-Time Stereo VU / Peak Meter panel next to the preview
        if self.workspace.show_vu_meter() {
            let meter_w = if self.workspace.wide_vu_meter() {
                88.0
            } else {
                52.0
            };
            let meter = self.playback.audio_meter();
            egui::Panel::right("vu_meter_panel")
                .resizable(false)
                .exact_size(meter_w)
                .frame(
                    egui::Frame::side_top_panel(&ctx.global_style())
                        .fill(Color32::from_rgb(18, 20, 25))
                        .inner_margin(egui::Margin::symmetric(4, 6)),
                )
                .show(ui, |ui| {
                    panels::vu_meter::show(ui, &meter, self.workspace.wide_vu_meter(), self.lang);
                });
        }

        // Center GPU Preview (with interactive Transform Gizmos & Safe Margins)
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
                        primary_selected,
                        &mut self.show_gizmos,
                        &mut self.show_safe_margins,
                        &mut self.gizmo_state,
                        self.lang,
                        actions,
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

    fn process_panel_actions(&mut self, ctx: &egui::Context, actions: Vec<AppAction>) {
        for action in actions {
            match action {
                AppAction::OpenImportDialog => self.open_import_dialog(ctx),
                AppAction::RelocateAsset(media_id) => self.relocate_asset(ctx, media_id),
                AppAction::GenerateProxy(media_id, res) => {
                    self.generate_proxy_for(ctx, media_id, res)
                }
                AppAction::DeleteProxy(media_id) => self.delete_proxy_for(media_id),
                AppAction::AddAssetToTimeline {
                    asset_id,
                    target_track,
                    at_time,
                } => self.add_asset_to_timeline(asset_id, target_track, at_time),
                AppAction::ExecuteCommand(cmd) => self.execute_command(cmd),
                AppAction::SelectClip(cid) => {
                    self.selected_clips.clear();
                    if let Some(id) = cid {
                        self.selected_clips.insert(id);
                    }
                    self.primary_selected = cid;
                    self.selected_transition = None;
                }
                AppAction::SelectClips(ids) => {
                    self.primary_selected = ids.first().copied();
                    self.selected_clips = ids.into_iter().collect();
                    self.selected_transition = None;
                }
                AppAction::ToggleSelectClip(cid) => {
                    if self.selected_clips.remove(&cid) {
                        if self.primary_selected == Some(cid) {
                            self.primary_selected = self.selected_clips.iter().next().copied();
                        }
                    } else {
                        self.selected_clips.insert(cid);
                        self.primary_selected = Some(cid);
                    }
                    self.selected_transition = None;
                }
                AppAction::AddSelectClip(cid) => {
                    self.selected_clips.insert(cid);
                    self.primary_selected = Some(cid);
                    self.selected_transition = None;
                }
                AppAction::SelectTransition(tid) => {
                    self.selected_transition = tid;
                    self.selected_clips.clear();
                    self.primary_selected = None;
                }
                AppAction::SetEditTool(tool) => self.edit_tool = tool,
                AppAction::SplitAtPlayhead => self.split_selected_or_under_playhead(),
                AppAction::CopySelected => self.copy_selected_clips(),
                AppAction::PasteAt(at) => self.paste_clips_at(at),
                AppAction::DeleteSelected => self.delete_selected(),
                AppAction::RippleDeleteSelected => self.ripple_delete_selected(),
                AppAction::AddMarkerAt { time, clip_id } => self.add_marker_at(time, clip_id),
                AppAction::EditMarkerPrompt(marker_id) => {
                    if let Some(m) = self.project.timeline.find_marker(marker_id) {
                        self.marker_edit = Some(MarkerEditPrompt {
                            marker_id,
                            label: m.label.clone(),
                            color: m.color,
                            focus_input: true,
                        });
                    }
                }
                AppAction::SetStatus(msg) => self.set_status(msg),
            }
        }
    }

    fn show_modals(&mut self, ctx: &egui::Context, ui_locked: bool) {
        // Export modal: release playback caches & wait for background proxy/media workers BEFORE
        // spawning the export thread so export never hits double RAM/VRAM peaks on 4-8 GB systems.
        match export::show(ctx, &mut self.export_dialog, self.lang) {
            ExportDialogEvent::RequestStart => {
                self.playback.release_caches_for_export();
                self.media_workers
                    .cancel_for_export_and_wait(Duration::from_millis(500));
                self.proxy_statuses
                    .retain(|_, st| !matches!(st, ProxyStatus::Generating { .. }));
                self.marker_edit = None;
                self.command_palette.open = false;
                self.timeline_state.clear_interaction();
                self.gizmo_state.clear();
                if let Some(dlg) = &mut self.export_dialog {
                    dlg.start_export(&self.project, ctx.clone());
                }
            }
            ExportDialogEvent::Finished(enc_name) => {
                self.playback.sync_project(&self.project);
                if let Some(enc) = enc_name {
                    self.set_status(format!(
                        "{} ({enc})",
                        self.lang.t("Export finished", "Экспорт завершён")
                    ));
                }
            }
            ExportDialogEvent::None => {}
        }

        // Command Palette modal (Ctrl+Shift+P)
        if !ui_locked && let Some(cmd) = self.command_palette.show(ctx, self.lang) {
            self.execute_palette_command(ctx, cmd);
        }

        // Marker edit modal (label & color; blocked while export/recovery lock is active)
        if !ui_locked && let Some(mut prompt) = self.marker_edit.take() {
            let mut save_marker = false;
            let mut cancel_marker = false;
            let lang = self.lang;
            egui::Window::new(lang.t("Edit Marker", "Редактировать маркер"))
                .order(egui::Order::Foreground)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.set_min_width(300.0);
                    ui.horizontal(|ui| {
                        ui.label(lang.t("Label:", "Подпись:"));
                        let resp = ui.text_edit_singleline(&mut prompt.label);
                        if prompt.focus_input {
                            resp.request_focus();
                            prompt.focus_input = false;
                        }
                        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            cancel_marker = true;
                        } else if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))
                        {
                            save_marker = true;
                        }
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(lang.t("Color:", "Цвет:"));
                        for color in MarkerColor::ALL {
                            let [r, g, b] = color.rgb();
                            let swatch = Color32::from_rgb(r, g, b);
                            let selected = prompt.color == color;
                            let btn = egui::Button::new(if selected { "●" } else { " " })
                                .fill(swatch)
                                .min_size(egui::vec2(22.0, 20.0));
                            if ui.add(btn).on_hover_text(color.name()).clicked() {
                                prompt.color = color;
                            }
                        }
                    });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button(lang.t("Save", "Сохранить")).clicked() {
                            save_marker = true;
                        }
                        if ui.button(lang.t("Cancel", "Отмена")).clicked() {
                            cancel_marker = true;
                        }
                    });
                });
            if save_marker {
                self.execute_command(Box::new(UpdateMarker::new(
                    prompt.marker_id,
                    None,
                    Some(prompt.label),
                    Some(prompt.color),
                )));
            } else if !cancel_marker {
                self.marker_edit = Some(prompt);
            }
        }

        // Close confirmation modal (unsaved edits or active export)
        if self.close_confirm_open {
            let mut close_now = false;
            let mut dismiss = false;
            let is_exporting = self.export_is_running();
            let lang = self.lang;
            egui::Window::new(if is_exporting {
                lang.t("Export In Progress", "Идёт экспорт")
            } else {
                lang.t("Unsaved Changes", "Несохранённые изменения")
            })
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_min_width(340.0);
                if is_exporting {
                    ui.label(lang.t(
                        "An export is currently running. Cancel it and quit?",
                        "Сейчас выполняется экспорт. Отменить его и выйти?",
                    ));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui
                            .button(lang.t("Cancel Export & Quit", "Отменить экспорт и выйти"))
                            .clicked()
                        {
                            if let Some(dlg) = &mut self.export_dialog {
                                dlg.cancel_and_join();
                            }
                            close_now = true;
                        }
                        if ui
                            .button(lang.t("Keep Exporting", "Продолжить экспорт"))
                            .clicked()
                        {
                            dismiss = true;
                        }
                    });
                } else {
                    ui.label(lang.t(
                        "You have unsaved changes. Save before closing?",
                        "Есть несохранённые изменения. Сохранить перед выходом?",
                    ));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui
                            .button(lang.t("Save & Quit", "Сохранить и выйти"))
                            .clicked()
                            && self.save_current_project(false)
                        {
                            close_now = true;
                        }
                        if ui
                            .button(lang.t("Discard & Quit", "Выйти без сохранения"))
                            .clicked()
                        {
                            self.unsaved_changes = false;
                            self.autosave_dirty = false;
                            remove_autosave(self.project_path.as_deref());
                            close_now = true;
                        }
                        if ui.button(lang.t("Cancel", "Отмена")).clicked() {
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
            let lang = self.lang;
            egui::Window::new(lang.t("Recover Autosave", "Восстановление автосохранения"))
                .order(egui::Order::Foreground)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.set_min_width(360.0);
                    ui.label(lang.t(
                        "A newer autosave file was found:",
                        "Найден более новый файл автосохранения:",
                    ));
                    ui.monospace(prompt.autosave_path.display().to_string());
                    ui.add_space(6.0);
                    ui.label(lang.t(
                        "Restore unsaved edits or discard the autosave?",
                        "Восстановить несохранённые правки или удалить автосохранение?",
                    ));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui
                            .button(lang.t("Recover Autosave", "Восстановить"))
                            .clicked()
                        {
                            decision = Some(true);
                        }
                        if ui.button(lang.t("Discard", "Отклонить")).clicked() {
                            decision = Some(false);
                        }
                    });
                });
            match decision {
                Some(true) => match load_project(&prompt.autosave_path) {
                    Ok(proj) => {
                        self.reset_project_state(ctx, proj, prompt.main_path);
                        self.mark_dirty();
                        self.set_status(self.lang.t(
                            "Recovered autosave — save project to keep changes",
                            "Автосохранение восстановлено — сохраните проект",
                        ));
                    }
                    Err(e) => self.set_status(format!(
                        "{}: {e}",
                        self.lang.t(
                            "Autosave load failed",
                            "Не удалось загрузить автосохранение"
                        )
                    )),
                },
                Some(false) => {
                    remove_autosave(prompt.main_path.as_deref());
                }
                None => {
                    self.recovery_prompt = Some(prompt);
                }
            }
        }
    }

    fn handle_screenshot_runner(&mut self, ctx: &egui::Context, resolved: &ResolvedFrameSet) {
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

        self.drain_autosave_results();
        if !ui_locked {
            self.drain_media_workers(&ctx);
        }
        self.handle_os_file_drops_and_shortcuts(&ctx, ui_locked);

        let resolved = self.update_playback_and_autosave(&ctx);
        self.ensure_preview_updated(&resolved);

        let mut actions: Vec<AppAction> = Vec::new();
        self.show_top_toolbar(ui, &ctx, ui_locked, export_running, &mut actions);
        self.show_workspace_panels(ui, &ctx, ui_locked, &mut actions);
        if !ui_locked {
            self.process_panel_actions(&ctx, actions);
        }

        self.show_modals(&ctx, ui_locked);
        self.handle_screenshot_runner(&ctx, &resolved);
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
        storage.set_string(
            "kadr_hw_decode",
            if self.hw_decode_enabled { "1" } else { "0" }.to_string(),
        );
        storage.set_string(
            "kadr_hw_proxy_encode",
            if self.hw_proxy_encode { "1" } else { "0" }.to_string(),
        );
        storage.set_string(
            "kadr_use_proxies",
            if self.use_proxies { "1" } else { "0" }.to_string(),
        );
        storage.set_string(
            "kadr_show_gizmos",
            if self.show_gizmos { "1" } else { "0" }.to_string(),
        );
        storage.set_string(
            "kadr_safe_margins",
            if self.show_safe_margins { "1" } else { "0" }.to_string(),
        );
        storage.set_string("kadr_workspace", self.workspace.as_key().to_string());
        storage.set_string("kadr_language", self.lang.as_key().to_string());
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

mod editing;
mod media_actions;
mod project_io;
mod state;
mod ui;

pub use state::CliOptions;

use self::state::{
    DialogState, MediaUiCaches, PerformanceSettings, ProjectSession, RecoveryPrompt,
    ScreenshotRunner, UiPanelState, ViewportState,
};
use crate::dialogs::ai::AiDialogState;
use crate::dialogs::command_palette::CommandPaletteState;
use crate::dialogs::export::ExportDialogState;
use crate::i18n::Language;
use crate::media_workers::MediaWorkerPool;
use crate::panels::{
    self, AppAction, EditTool, PoolTab,
    inspector::InspectorTab,
    preview::{PreviewGizmoState, PreviewQuality},
    scopes::ScopesState,
    timeline::TimelineViewState,
};
use crate::theme;
use crate::workspace::WorkspacePreset;
use eframe::egui_wgpu;
use egui::ColorImage;
use kadr_core::{
    CaptionId, Clip, ClipAttributesClipboard, ClipId, Command, History, MemoryBudgetPreset,
    Project, Time, TitleId, TrackId, TrackKind, TransitionId, has_newer_autosave, load_project,
    remove_autosave,
};
use kadr_playback::{PlaybackEngine, ResolvedFrameSet, ResolvedLayer};
use kadr_render::{Compositor, CompositorPrecision, GpuContext, wgpu};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub struct KadrApp {
    project: Project,
    history: History,
    playback: PlaybackEngine,
    compositor: Compositor,
    render_state: egui_wgpu::RenderState,
    media_workers: MediaWorkerPool,

    session: ProjectSession,
    perf: PerformanceSettings,
    viewport: ViewportState,
    ui_panels: UiPanelState,
    media_caches: MediaUiCaches,
    dialogs: DialogState,

    workspace: WorkspacePreset,
    lang: Language,
    edit_tool: EditTool,
    pool_tab: PoolTab,
    selected_clips: BTreeSet<ClipId>,
    primary_selected: Option<ClipId>,
    selected_transition: Option<(TrackId, TransitionId)>,
    selected_title: Option<TitleId>,
    selected_caption: Option<CaptionId>,
    clipboard: Vec<(TrackKind, usize, Clip)>,
    attr_clipboard: Option<ClipAttributesClipboard>,
    timeline_state: TimelineViewState,
}

impl KadrApp {
    pub fn new(cc: &eframe::CreationContext<'_>, cli: CliOptions) -> Self {
        theme::apply_kadr_theme(&cc.egui_ctx);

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
        let show_rule_of_thirds = cc
            .storage
            .and_then(|s| s.get_string("kadr_rule_of_thirds"))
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
            project
                .timeline
                .video_tracks
                .push(kadr_core::timeline::Track::new(
                    "V1",
                    kadr_core::timeline::TrackKind::Video,
                ));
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

        let initial_inspector_tab = match workspace {
            WorkspacePreset::Color => InspectorTab::Color,
            WorkspacePreset::Audio => InspectorTab::Audio,
            WorkspacePreset::TitlesAi => InspectorTab::Subtitles,
            WorkspacePreset::Edit => InspectorTab::Transform,
        };

        let mut app = Self {
            project,
            history: History::new(),
            playback,
            compositor,
            render_state,
            media_workers: MediaWorkerPool::new(),
            session: ProjectSession::new(opened_path),
            perf: PerformanceSettings {
                memory_preset,
                compact_vram_pref,
                compact_vram,
                hw_decode_enabled,
                hw_proxy_encode,
                use_proxies,
            },
            viewport: ViewportState {
                preview_tex_id,
                preview_dims,
                preview_target_dims: init_dims,
                preview_quality,
                preview_zoom: None,
                preview_muted: false,
                show_gizmos,
                show_safe_margins,
                show_rule_of_thirds,
                scopes: ScopesState::default(),
                gizmo_state: PreviewGizmoState::default(),
                last_rendered_hash: u64::MAX,
                last_rendered_rev: u64::MAX,
                status_msg: init_status,
                screenshot: cli.screenshot_path.map(|out_path| ScreenshotRunner {
                    out_path,
                    frames_seen: 0,
                    requested: false,
                    done: Arc::new(AtomicBool::new(false)),
                }),
            },
            ui_panels: UiPanelState {
                inspector_tab: initial_inspector_tab,
                captions_editor: Default::default(),
            },
            media_caches: MediaUiCaches::default(),
            dialogs: DialogState {
                command_palette: CommandPaletteState::default(),
                marker_edit: None,
                export_dialog: None,
                ai_dialog: AiDialogState::default(),
                recovery_prompt,
                close_confirm_open: false,
            },
            workspace,
            lang,
            edit_tool: EditTool::Select,
            pool_tab: PoolTab::Media,
            selected_clips: initial_selected,
            primary_selected: initial_primary,
            selected_transition: None,
            selected_title: None,
            selected_caption: None,
            clipboard: Vec::new(),
            attr_clipboard: None,
            timeline_state: TimelineViewState::default(),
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
            if !app.media_caches.missing_media.contains(&asset.id) {
                app.spawn_asset_analysis(cc.egui_ctx.clone(), asset);
            }
        }
        app
    }

    pub(super) fn set_workspace(&mut self, preset: WorkspacePreset) {
        self.workspace = preset;
        match preset {
            WorkspacePreset::Edit => {
                self.ui_panels.inspector_tab = InspectorTab::Transform;
            }
            WorkspacePreset::Color => {
                self.viewport.scopes.open = true;
                self.ui_panels.inspector_tab = InspectorTab::Color;
            }
            WorkspacePreset::Audio => {
                self.ui_panels.inspector_tab = InspectorTab::Audio;
            }
            WorkspacePreset::TitlesAi => {
                self.ui_panels.inspector_tab = InspectorTab::Subtitles;
                self.ui_panels.captions_editor.ai_expanded = true;
            }
        }
    }

    fn primary_selected_clip(&self) -> Option<ClipId> {
        self.primary_selected
            .filter(|id| self.selected_clips.contains(id))
            .or_else(|| self.selected_clips.iter().next().copied())
    }

    fn set_status(&mut self, msg: impl Into<String>) {
        self.viewport.status_msg = Some((msg.into(), Instant::now()));
    }

    fn mark_dirty(&mut self) {
        self.session.unsaved_changes = true;
        self.session.autosave_dirty = true;
        self.session.edit_revision = self.session.edit_revision.wrapping_add(1);
    }

    fn export_is_running(&self) -> bool {
        self.dialogs
            .export_dialog
            .as_ref()
            .is_some_and(ExportDialogState::is_running)
    }

    fn sync_after_project_change(&mut self) {
        let removed_proxy_ids: Vec<_> = self
            .media_caches
            .proxy_statuses
            .keys()
            .copied()
            .filter(|id| !self.project.media.assets.contains_key(id))
            .collect();
        for id in removed_proxy_ids {
            self.media_workers.cancel_proxy_for(id);
        }
        self.media_workers
            .retain_media_gens(|id| self.project.media.assets.contains_key(id));
        self.media_caches.retain_for_project(&self.project);
        self.media_caches.waveforms.enforce_cap(256);
        self.clipboard
            .retain(|(_, _, c)| self.project.media.assets.contains_key(&c.source));
        self.selected_clips
            .retain(|cid| self.project.timeline.find_clip(*cid).is_some());
        if self
            .primary_selected
            .is_some_and(|cid| !self.selected_clips.contains(&cid))
        {
            self.primary_selected = self.selected_clips.iter().next().copied();
        }
        if let Some(tid) = self.selected_title
            && !self.project.timeline.titles.iter().any(|t| t.id == tid)
        {
            self.selected_title = None;
        }
        if let Some(cid) = self.selected_caption
            && self.project.timeline.find_caption(cid).is_none()
        {
            self.selected_caption = None;
        }
        if let Some((trk_id, tr_id)) = self.selected_transition
            && !self
                .project
                .timeline
                .find_track(trk_id)
                .is_some_and(|t| t.transitions.iter().any(|tr| tr.id == tr_id))
        {
            self.selected_transition = None;
        }
        self.mark_dirty();
        self.playback.sync_project(&self.project);
    }

    fn execute_command(&mut self, cmd: Box<dyn Command>) {
        let label = cmd.label().to_string();
        let props_only = cmd.is_clip_props_only();
        let captions_only = cmd.is_captions_only();
        match self.history.execute(&mut self.project, cmd) {
            Ok(()) => {
                if captions_only {
                    if let Some(cid) = self.selected_caption
                        && self.project.timeline.find_caption(cid).is_none()
                    {
                        self.selected_caption = None;
                    }
                    self.mark_dirty();
                } else if props_only {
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

    fn ensure_preview_updated(&mut self, snap: &ResolvedFrameSet) {
        let w = self
            .viewport
            .preview_target_dims
            .0
            .clamp(2, self.project.settings.width.max(2));
        let h = self
            .viewport
            .preview_target_dims
            .1
            .clamp(2, self.project.settings.height.max(2));
        let rev = self.history.revision();

        if snap.content_hash == self.viewport.last_rendered_hash
            && rev == self.viewport.last_rendered_rev
            && (w, h) == self.viewport.preview_dims
        {
            return;
        }

        let layers = snap.as_render_layers();
        self.compositor.render_to_preview(w, h, &layers);
        if (w, h) != self.viewport.preview_dims {
            self.render_state
                .renderer
                .write()
                .update_egui_texture_from_wgpu_texture(
                    &self.render_state.device,
                    self.compositor.preview_view(),
                    wgpu::FilterMode::Linear,
                    self.viewport.preview_tex_id,
                );
            self.viewport.preview_dims = (w, h);
        }
        self.viewport.last_rendered_hash = snap.content_hash;
        self.viewport.last_rendered_rev = rev;
    }

    fn handle_screenshot_runner(&mut self, ctx: &egui::Context, resolved: &ResolvedFrameSet) {
        if let Some(shot) = &mut self.viewport.screenshot {
            shot.frames_seen += 1;
            if shot.done.load(Ordering::Acquire) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else if !shot.requested {
                let expected_assets = self.project.media.assets.len();
                let ready = shot.frames_seen >= 25
                    || (shot.frames_seen >= 8
                        && !resolved.layers.is_empty()
                        && self.media_caches.thumbnails.len() >= expected_assets);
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
        let ui_locked = export_running || self.dialogs.recovery_prompt.is_some();

        // Intercept window close when there are unsaved changes or an active export
        if ctx.input(|i| i.viewport().close_requested())
            && !self.session.allow_close
            && self.viewport.screenshot.is_none()
            && (self.session.unsaved_changes || export_running)
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.dialogs.close_confirm_open = true;
        }

        self.drain_autosave_results();
        if !ui_locked {
            self.drain_media_workers(&ctx);
        }
        self.handle_os_file_drops_and_shortcuts(&ctx, ui_locked);

        let resolved = self.update_playback_and_autosave(&ctx);
        self.ensure_preview_updated(&resolved);

        // Update zero-allocation real-time video scopes from top decoded CPU frame when open
        if self.viewport.scopes.open {
            let top_frame = resolved.layers.last().map(|layer| match layer {
                ResolvedLayer::Single(c) => c.frame.as_ref(),
                ResolvedLayer::Transition {
                    left,
                    right,
                    progress,
                    ..
                } => {
                    if *progress >= 0.5 {
                        right.frame.as_ref()
                    } else {
                        left.frame.as_ref()
                    }
                }
            });
            self.viewport
                .scopes
                .update_from_frame(resolved.content_hash, top_frame);
        }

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
        storage.set_string(
            "kadr_ram_preset",
            self.perf.memory_preset.as_key().to_string(),
        );
        storage.set_string(
            "kadr_compact_vram",
            if self.perf.compact_vram_pref {
                "1"
            } else {
                "0"
            }
            .to_string(),
        );
        storage.set_string(
            "kadr_preview_quality",
            self.viewport.preview_quality.as_key().to_string(),
        );
        storage.set_string(
            "kadr_hw_decode",
            if self.perf.hw_decode_enabled {
                "1"
            } else {
                "0"
            }
            .to_string(),
        );
        storage.set_string(
            "kadr_hw_proxy_encode",
            if self.perf.hw_proxy_encode { "1" } else { "0" }.to_string(),
        );
        storage.set_string(
            "kadr_use_proxies",
            if self.perf.use_proxies { "1" } else { "0" }.to_string(),
        );
        storage.set_string(
            "kadr_show_gizmos",
            if self.viewport.show_gizmos { "1" } else { "0" }.to_string(),
        );
        storage.set_string(
            "kadr_safe_margins",
            if self.viewport.show_safe_margins {
                "1"
            } else {
                "0"
            }
            .to_string(),
        );
        storage.set_string(
            "kadr_rule_of_thirds",
            if self.viewport.show_rule_of_thirds {
                "1"
            } else {
                "0"
            }
            .to_string(),
        );
        storage.set_string("kadr_workspace", self.workspace.as_key().to_string());
        storage.set_string("kadr_language", self.lang.as_key().to_string());
    }

    fn on_exit(&mut self) {
        if let Some(dlg) = &mut self.dialogs.export_dialog {
            dlg.cancel_and_join();
        }
        self.dialogs.ai_dialog.cancel_and_join();
        self.session.join_autosave();
        if !self.session.unsaved_changes && self.dialogs.recovery_prompt.is_none() {
            remove_autosave(self.session.project_path.as_deref());
        }
        self.render_state
            .renderer
            .write()
            .free_texture(&self.viewport.preview_tex_id);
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

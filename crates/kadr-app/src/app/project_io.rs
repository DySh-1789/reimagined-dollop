use super::KadrApp;
use super::state::RecoveryPrompt;
use crate::dialogs::export::ExportDialogState;
use crate::panels::timeline::TimelineViewState;
use kadr_core::{
    MemoryBudgetPreset, Project, Time, has_newer_autosave, load_project, remove_autosave,
    save_project, write_autosave,
};
use kadr_playback::{PlaybackState, ResolvedFrameSet};
use kadr_render::CompositorPrecision;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

impl KadrApp {
    pub(super) fn save_current_project(&mut self, force_dialog: bool) -> bool {
        let dest = if force_dialog || self.session.project_path.is_none() {
            rfd::FileDialog::new()
                .add_filter("Kadr Project", &["kadr"])
                .set_file_name(format!("{}.kadr", self.project.name))
                .save_file()
        } else {
            self.session.project_path.clone()
        };
        if let Some(path) = dest {
            self.session.join_autosave();
            let prev_path = self.session.project_path.clone();
            match save_project(&self.project, &path) {
                Ok(()) => {
                    self.session.project_path = Some(path.clone());
                    self.session.unsaved_changes = false;
                    self.session.autosave_dirty = false;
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

    pub(super) fn reset_project_state(
        &mut self,
        ctx: &egui::Context,
        project: Project,
        path: Option<PathBuf>,
    ) {
        self.session.join_autosave();
        self.dialogs.ai_dialog.reset_for_project();
        self.media_workers.cancel_pending_tasks();
        self.project = project;
        self.session.project_path = path;
        self.history.clear();
        self.selected_clips.clear();
        self.primary_selected = None;
        self.selected_transition = None;
        self.selected_title = None;
        self.selected_caption = None;
        self.clipboard.clear();
        self.attr_clipboard = None;
        self.dialogs.marker_edit = None;
        self.dialogs.recovery_prompt = None;
        self.viewport.gizmo_state.clear();
        self.viewport.last_rendered_hash = u64::MAX;
        self.viewport.last_rendered_rev = u64::MAX;
        self.dialogs.command_palette.open = false;
        self.dialogs.command_palette.query.clear();
        self.timeline_state = TimelineViewState::default();
        self.ui_panels.captions_editor = Default::default();
        self.compositor.clear_caches();
        self.media_caches.clear_media_caches();
        self.session.unsaved_changes = false;
        self.session.autosave_dirty = false;
        self.session.edit_revision = self.session.edit_revision.wrapping_add(1);
        self.session.last_autosave = Instant::now();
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
            if !self.media_caches.missing_media.contains(&asset.id) {
                self.spawn_asset_analysis(ctx.clone(), asset);
            }
        }
    }

    pub(super) fn open_project_dialog(&mut self, ctx: &egui::Context) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("Kadr Project", &["kadr"])
            .pick_file()
        {
            if let Some(auto) = has_newer_autosave(Some(&path)) {
                match load_project(&path) {
                    Ok(proj) => {
                        self.reset_project_state(ctx, proj, Some(path.clone()));
                        self.dialogs.recovery_prompt = Some(RecoveryPrompt {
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

    pub(super) fn open_export_dialog(&mut self) {
        self.dialogs.export_dialog = Some(ExportDialogState::new(
            &self.project,
            self.perf.compact_vram,
            self.perf.hw_decode_enabled,
        ));
    }

    pub(super) fn apply_memory_preset(&mut self, ctx: &egui::Context, preset: MemoryBudgetPreset) {
        self.perf.memory_preset = preset;
        let budget = preset.budget();
        self.playback.set_memory_budget(budget);
        self.set_compact_vram(ctx, budget.compact_vram);
        self.set_status(format!(
            "{}: {}",
            self.lang.t("Memory preset", "Пресет памяти"),
            preset.label()
        ));
    }

    pub(super) fn set_compact_vram(&mut self, ctx: &egui::Context, compact: bool) {
        self.perf.compact_vram_pref = compact;
        let effective = compact || !self.compositor.context().supports_rgba16float;
        let changed = self.perf.compact_vram != effective;
        self.perf.compact_vram = effective;
        let precision = if effective {
            CompositorPrecision::Compact8Unorm
        } else {
            CompositorPrecision::Linear16Float
        };
        self.compositor.set_precision(precision);
        if changed {
            // Force egui_wgpu texture rebind since Compact8Unorm uses canvas_unorm_view directly.
            self.viewport.preview_dims = (0, 0);
            ctx.request_repaint();
        }
        self.viewport.last_rendered_hash = u64::MAX;
    }

    pub(super) fn set_hw_decode(&mut self, enabled: bool) {
        self.perf.hw_decode_enabled = enabled;
        self.playback.set_hw_decode_enabled(enabled);
        let backend = self.playback.active_hw_backend().label();
        self.set_status(format!(
            "{}: {backend}",
            self.lang.t("Video decoder", "Видеодекодер")
        ));
    }

    pub(super) fn set_hw_proxy_encode(&mut self, enabled: bool) {
        self.perf.hw_proxy_encode = enabled;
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

    pub(super) fn set_use_proxies(&mut self, enabled: bool) {
        self.perf.use_proxies = enabled;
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

    /// Drains background autosave completions; clears `autosave_dirty` (NOT `unsaved_changes`)
    /// only if the write succeeded and no newer edits occurred.
    pub(super) fn drain_autosave_results(&mut self) {
        while let Ok((rev, res)) = self.session.autosave_result_rx.try_recv() {
            match res {
                Ok(()) => {
                    if rev == self.session.edit_revision {
                        self.session.autosave_dirty = false;
                    }
                }
                Err(err) => {
                    if rev == self.session.edit_revision {
                        self.session.autosave_dirty = true;
                    }
                    self.set_status(format!(
                        "{}: {err}",
                        self.lang.t("Autosave failed", "Ошибка автосохранения")
                    ));
                }
            }
        }
    }

    pub(super) fn update_playback_and_autosave(&mut self, ctx: &egui::Context) -> ResolvedFrameSet {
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
        if self.session.autosave_dirty {
            let elapsed = self.session.last_autosave.elapsed();
            let interval = Duration::from_secs(60);
            if elapsed >= interval {
                if self
                    .session
                    .autosave_in_flight
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    self.session.join_autosave();
                    let rev = self.session.edit_revision;
                    let proj_snapshot = self.project.clone();
                    let path_snapshot = self.session.project_path.clone();
                    let flag = Arc::clone(&self.session.autosave_in_flight);
                    let res_tx = self.session.autosave_result_tx.clone();
                    let cb_ctx = ctx.clone();
                    match std::thread::Builder::new()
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
                        }) {
                        Ok(handle) => {
                            self.session.last_autosave = Instant::now();
                            self.session.autosave_handle = Some(handle);
                        }
                        Err(err) => {
                            tracing::warn!("failed to spawn autosave thread: {err}");
                            self.session
                                .autosave_in_flight
                                .store(false, Ordering::Release);
                        }
                    }
                }
            } else {
                // Ensure idle UI still wakes up to trigger periodic autosave after 60s
                ctx.request_repaint_after(interval.saturating_sub(elapsed));
            }
        }

        resolved
    }
}

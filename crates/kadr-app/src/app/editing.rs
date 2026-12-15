use super::KadrApp;
use super::state::MarkerEditPrompt;
use crate::panels::{AppAction, EditTool};
use crate::shortcuts::{self, ShortcutAction};
use crate::workspace::{PaletteCommand, WorkspacePreset};
use kadr_core::{
    AddClips, AddMarker, AddTrack, ClearKeyframes, Clip, ClipId, LinkId, Marker, MarkerColor,
    MediaId, Project, RemoveClips, RemoveKeyframe, RemoveTransition, RippleDelete, SetClipEffects,
    SetKeyframe, SplitAt, Time, Track, TrackId, TrackKind, remove_autosave,
};
use kadr_playback::PlaybackState;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

impl KadrApp {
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

    pub(super) fn split_selected_or_under_playhead(&mut self) {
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

    fn handle_shortcut(&mut self, ctx: &egui::Context, act: ShortcutAction) {
        match act {
            ShortcutAction::CommandPalette => self.dialogs.command_palette.toggle(),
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

    pub(super) fn execute_palette_command(&mut self, ctx: &egui::Context, cmd: PaletteCommand) {
        match cmd {
            PaletteCommand::NewProject => {
                self.session.join_autosave();
                remove_autosave(self.session.project_path.as_deref());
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
            PaletteCommand::ToggleUseProxies => self.set_use_proxies(!self.perf.use_proxies),
            PaletteCommand::ToggleHwDecode => self.set_hw_decode(!self.perf.hw_decode_enabled),
            PaletteCommand::ToggleHwProxyEncode => {
                self.set_hw_proxy_encode(!self.perf.hw_proxy_encode);
            }
            PaletteCommand::ToggleSafeMargins => {
                self.viewport.show_safe_margins = !self.viewport.show_safe_margins;
            }
            PaletteCommand::TogglePreviewGizmos => {
                self.viewport.show_gizmos = !self.viewport.show_gizmos;
            }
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
                if !self.export_is_running() && self.dialogs.export_dialog.is_none() {
                    self.open_export_dialog();
                }
            }
            PaletteCommand::OpenAiDialog => {
                self.dialogs.ai_dialog.open = true;
            }
            PaletteCommand::ToggleLanguage => {
                self.lang = self.lang.toggle();
            }
        }
    }

    pub(super) fn handle_os_file_drops_and_shortcuts(
        &mut self,
        ctx: &egui::Context,
        ui_locked: bool,
    ) {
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
            && self.dialogs.export_dialog.is_none()
            && !self.dialogs.ai_dialog.open
            && !self.dialogs.close_confirm_open
            && self.dialogs.marker_edit.is_none()
            && let Some(act) = shortcuts::poll_shortcuts(ctx)
            && (act == ShortcutAction::CommandPalette || !self.dialogs.command_palette.open)
        {
            self.handle_shortcut(ctx, act);
        }
    }

    pub(super) fn process_panel_actions(&mut self, ctx: &egui::Context, actions: Vec<AppAction>) {
        for action in actions {
            match action {
                AppAction::OpenImportDialog => self.open_import_dialog(ctx),
                AppAction::OpenAiDialog => {
                    self.dialogs.ai_dialog.open = true;
                }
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
                AppAction::SetKeyframe {
                    clip_id,
                    param,
                    time,
                    value,
                    easing,
                } => self.execute_command(Box::new(SetKeyframe::new(
                    clip_id, param, time, value, easing,
                ))),
                AppAction::RemoveKeyframe {
                    clip_id,
                    param,
                    time,
                } => self.execute_command(Box::new(RemoveKeyframe::new(clip_id, param, time))),
                AppAction::ClearKeyframes { clip_id, param } => {
                    self.execute_command(Box::new(ClearKeyframes::new(clip_id, param)))
                }
                AppAction::SetClipEffects { clip_id, effects } => {
                    self.execute_command(Box::new(SetClipEffects::new(clip_id, effects)))
                }
                AppAction::SeekTo(t) => self.playback.seek(t),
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
                        self.dialogs.marker_edit = Some(MarkerEditPrompt {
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
}

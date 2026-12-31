use super::KadrApp;
use super::state::MarkerEditPrompt;
use crate::dialogs::ai::AiWorkbenchTab;
use crate::dialogs::command_palette::PaletteCommand;
use crate::panels::inspector::InspectorTab;
use crate::panels::{AppAction, EditTool};
use crate::shortcuts::{self, ShortcutAction};
use crate::workspace::WorkspacePreset;
use kadr_core::{
    AddCaption, AddClips, AddMarker, AddTitle, AddTrack, AspectPreset, CaptionCue, CaptionStyle,
    ClearKeyframes, Clip, ClipAttributesClipboard, ClipId, ClipPropsSnapshot, ColorPreset, Command,
    CompoundCommand, EditError, InsertFreezeFrame, LinkId, LutGradeParams, Marker, MarkerColor,
    MediaId, PasteClipAttributes, Project, Rational, RemoveAudioOnly, RemoveCaption, RemoveClips,
    RemoveKeyframe, RemoveTitle, RemoveTransition, ReplaceClipAudio, RippleDelete,
    SetCaptionAppearance, SetCaptionStyle, SetCaptionsTrackFlags, SetClipAudioDsp, SetClipEffects,
    SetClipProps, SetKeyframe, SetSequenceSettings, SetTransitionKind, SplitAt, Time, TitlePreset,
    Track, TrackId, TrackKind, UnlinkClips, UpdateTitle, format_youtube_chapters, remove_autosave,
};
use kadr_playback::PlaybackState;
use std::any::Any;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

/// Local undoable command for Quick Speed Presets (updates clip speed + linked sibling speed
/// while scaling timeline duration inversely to preserve source media range).
#[derive(Debug)]
struct SetClipSpeedCmd {
    clip_id: ClipId,
    new_speed: Rational,
    prev: Vec<(TrackId, ClipId, Rational, Time)>,
}

impl SetClipSpeedCmd {
    fn new(clip_id: ClipId, new_speed: Rational) -> Self {
        Self {
            clip_id,
            new_speed,
            prev: Vec::new(),
        }
    }
}

impl Command for SetClipSpeedCmd {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        let new_rate = self.new_speed.as_f64();
        if new_rate <= 0.0 || !new_rate.is_finite() {
            return Err(EditError::InvalidEdit("speed must be positive"));
        }
        let (_, main_clip) = project
            .timeline
            .find_clip(self.clip_id)
            .ok_or(EditError::ClipNotFound(self.clip_id))?;
        let mut targets = vec![self.clip_id];
        if let Some(link) = main_clip.link {
            for (_, sib) in project.timeline.linked_clip_ids(link) {
                if !targets.contains(&sib) {
                    targets.push(sib);
                }
            }
        }
        let mut updates: Vec<(TrackId, ClipId, Rational, Time, Time)> = Vec::new();
        for &cid in &targets {
            if let Some((trk, clip)) = project.timeline.find_clip(cid) {
                if trk.locked {
                    return Err(EditError::TrackLocked(trk.id));
                }
                let old_rate = clip.speed.as_f64().max(1e-4);
                let src_span_ticks = (clip.duration.0 as f64 * old_rate).round();
                let next_dur = Time((src_span_ticks / new_rate).round().max(40_000.0) as i64);
                let new_end = clip.timeline_start + next_dur;
                if trk.clips.iter().any(|other| {
                    other.id != cid
                        && other.timeline_start < new_end
                        && other.timeline_end() > clip.timeline_start
                }) {
                    return Err(EditError::InvalidEdit(
                        "speed change would overlap adjacent clip",
                    ));
                }
                updates.push((trk.id, cid, clip.speed, clip.duration, next_dur));
            }
        }
        self.prev.clear();
        for (trk_id, cid, old_spd, old_dur, next_dur) in updates {
            if let Some(trk) = project.timeline.find_track_mut(trk_id)
                && let Some(c) = trk.find_clip_mut(cid)
            {
                c.speed = self.new_speed;
                c.duration = next_dur;
                self.prev.push((trk_id, cid, old_spd, old_dur));
            }
        }
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        for &(trk_id, cid, old_spd, old_dur) in &self.prev {
            if let Some(trk) = project.timeline.find_track_mut(trk_id)
                && let Some(c) = trk.find_clip_mut(cid)
            {
                c.speed = old_spd;
                c.duration = old_dur;
            }
        }
    }

    fn label(&self) -> &str {
        "Set Clip Speed"
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

/// Single-step undoable command applying both basic color adjustments and 3-way color wheels
/// from a `.cube` LUT or built-in cinema LUT preset.
#[derive(Debug)]
struct ApplyLutGradeCmd {
    props_cmd: SetClipProps,
    effects_cmd: SetClipEffects,
}

impl ApplyLutGradeCmd {
    fn new(clip: &Clip, grade: LutGradeParams) -> Self {
        let mut snap = ClipPropsSnapshot::from_clip(clip);
        snap.color_adjust = (grade.brightness, grade.contrast, grade.saturation);
        let mut next_fx = clip.effects_params();
        next_fx.temperature = grade.temperature;
        next_fx.tint = grade.tint;
        next_fx.lift = grade.lift;
        next_fx.gamma = [
            (1.0 + grade.gamma[0]).clamp(0.1, 4.0),
            (1.0 + grade.gamma[1]).clamp(0.1, 4.0),
            (1.0 + grade.gamma[2]).clamp(0.1, 4.0),
        ];
        next_fx.gain = [
            (1.0 + grade.gain[0]).clamp(0.0, 4.0),
            (1.0 + grade.gain[1]).clamp(0.0, 4.0),
            (1.0 + grade.gain[2]).clamp(0.0, 4.0),
        ];
        Self {
            props_cmd: SetClipProps::new(clip.id, snap, None),
            effects_cmd: SetClipEffects::new(clip.id, next_fx),
        }
    }
}

impl Command for ApplyLutGradeCmd {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        self.props_cmd.apply(project)?;
        if let Err(err) = self.effects_cmd.apply(project) {
            self.props_cmd.revert(project);
            return Err(err);
        }
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        self.effects_cmd.revert(project);
        self.props_cmd.revert(project);
    }

    fn label(&self) -> &str {
        "Apply 3D LUT Grade"
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

/// Single-step undoable command applying both basic color adjustments and effect parameters
/// for a color preset so a single Undo reverts both.
#[derive(Debug)]
struct ApplyColorGradeCmd {
    props_cmd: SetClipProps,
    effects_cmd: SetClipEffects,
}

impl ApplyColorGradeCmd {
    fn new(
        clip_id: ClipId,
        props: ClipPropsSnapshot,
        effects: kadr_core::ClipEffectsParams,
    ) -> Self {
        Self {
            props_cmd: SetClipProps::new(clip_id, props, None),
            effects_cmd: SetClipEffects::new(clip_id, effects),
        }
    }
}

impl Command for ApplyColorGradeCmd {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        self.props_cmd.apply(project)?;
        if let Err(err) = self.effects_cmd.apply(project) {
            self.props_cmd.revert(project);
            return Err(err);
        }
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        self.effects_cmd.revert(project);
        self.props_cmd.revert(project);
    }

    fn label(&self) -> &str {
        "Apply Color Preset"
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

/// Atomic undoable command updating audio gain on a clip and its linked siblings together.
#[derive(Debug)]
struct SetClipsGainCmd {
    cmds: Vec<SetClipProps>,
}

impl Command for SetClipsGainCmd {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        for i in 0..self.cmds.len() {
            if let Err(err) = self.cmds[i].apply(project) {
                for j in (0..i).rev() {
                    self.cmds[j].revert(project);
                }
                return Err(err);
            }
        }
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        for cmd in self.cmds.iter_mut().rev() {
            cmd.revert(project);
        }
    }

    fn label(&self) -> &str {
        "Adjust Clip Gain"
    }

    fn is_clip_props_only(&self) -> bool {
        true
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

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
                self.selected_title = None;
                self.selected_caption = None;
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
        if let Some(caption_id) = self.selected_caption {
            let before_rev = self.history.revision();
            self.execute_command(Box::new(RemoveCaption::new(caption_id)));
            if self.history.revision() != before_rev {
                self.selected_caption = None;
            }
            return;
        }
        if let Some(title_id) = self.selected_title {
            let before_rev = self.history.revision();
            self.execute_command(Box::new(RemoveTitle::new(title_id)));
            if self.history.revision() != before_rev {
                self.selected_title = None;
            }
            return;
        }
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

    fn copy_clip_attributes(&mut self, clip_id: Option<ClipId>) {
        let Some(cid) = clip_id.or_else(|| self.primary_selected_clip()) else {
            self.set_status(self.lang.t(
                "Select a clip to copy attributes",
                "Выберите клип для копирования атрибутов",
            ));
            return;
        };
        if let Some((_, clip)) = self.project.timeline.find_clip(cid) {
            self.attr_clipboard = Some(ClipAttributesClipboard::from_clip(clip));
            self.set_status(
                self.lang
                    .t("Clip attributes copied", "Атрибуты клипа скопированы"),
            );
        }
    }

    fn paste_clip_attributes(&mut self) {
        let Some(cb) = self.attr_clipboard.clone() else {
            self.set_status(self.lang.t(
                "No copied clip attributes in clipboard",
                "В буфере нет скопированных атрибутов клипа",
            ));
            return;
        };
        let mut targets: Vec<(TrackId, ClipId)> = Vec::new();
        for &cid in &self.selected_clips {
            if let Some((trk, _)) = self.project.timeline.find_clip(cid) {
                targets.push((trk.id, cid));
            }
        }
        if targets.is_empty() {
            self.set_status(self.lang.t(
                "Select target clip(s) to paste attributes",
                "Выберите клипы для вставки атрибутов",
            ));
            return;
        }
        let count = targets.len();
        self.execute_command(Box::new(PasteClipAttributes::new(
            targets, cb, true, true, true, true,
        )));
        self.set_status(format!(
            "{} ({count})",
            self.lang.t("Pasted clip attributes", "Атрибуты применены")
        ));
    }

    pub(super) fn insert_freeze_frame_at(
        &mut self,
        track_id: Option<TrackId>,
        clip_id: Option<ClipId>,
        split_time: Option<Time>,
        hold_duration: Time,
    ) {
        let ph = split_time.unwrap_or_else(|| self.playback.playhead());
        let resolved = if let (Some(tid), Some(cid)) = (track_id, clip_id) {
            Some((tid, cid))
        } else if let Some(cid) = clip_id.or_else(|| self.primary_selected_clip()) {
            self.project
                .timeline
                .find_clip(cid)
                .filter(|(t, _)| t.kind == TrackKind::Video)
                .map(|(t, c)| (t.id, c.id))
        } else {
            self.project.timeline.video_tracks.iter().find_map(|t| {
                t.clips
                    .iter()
                    .find(|c| ph >= c.timeline_start && ph <= c.timeline_end())
                    .map(|c| (t.id, c.id))
            })
        };
        let Some((tid, cid)) = resolved else {
            self.set_status(self.lang.t(
                "Select a video clip or move playhead over one for Freeze Frame",
                "Выберите видеоклип или поставьте курсор на него для стоп-кадра",
            ));
            return;
        };
        self.execute_command(Box::new(InsertFreezeFrame::new(
            tid,
            cid,
            ph,
            hold_duration,
        )));
    }

    fn apply_color_preset(&mut self, clip_id: Option<ClipId>, preset: ColorPreset) {
        let Some(cid) = clip_id.or_else(|| self.primary_selected_clip()) else {
            self.set_status(self.lang.t(
                "Select a video clip to apply color preset",
                "Выберите видеоклип для применения цветового пресета",
            ));
            return;
        };
        let Some((_, clip)) = self.project.timeline.find_clip(cid) else {
            return;
        };
        let (color_adjust, mut next_fx) = preset.to_grade();
        // Preserve non-color geometric & keying effects while applying color preset
        let cur_fx = clip.effects_params();
        next_fx.chroma_key_enabled = cur_fx.chroma_key_enabled;
        next_fx.chroma_key_rgb = cur_fx.chroma_key_rgb;
        next_fx.chroma_key_similarity = cur_fx.chroma_key_similarity;
        next_fx.chroma_key_smoothness = cur_fx.chroma_key_smoothness;
        next_fx.crop_left = cur_fx.crop_left;
        next_fx.crop_right = cur_fx.crop_right;
        next_fx.crop_top = cur_fx.crop_top;
        next_fx.crop_bottom = cur_fx.crop_bottom;
        next_fx.flip_h = cur_fx.flip_h;
        next_fx.flip_v = cur_fx.flip_v;
        next_fx.blend_mode = cur_fx.blend_mode;

        let mut props = ClipPropsSnapshot::from_clip(clip);
        props.color_adjust = color_adjust;
        self.execute_command(Box::new(ApplyColorGradeCmd::new(cid, props, next_fx)));
        self.set_status(format!(
            "{}: {}",
            self.lang.t("Color preset", "Цветовой пресет"),
            preset.name()
        ));
    }

    fn apply_aspect_preset(&mut self, preset: AspectPreset) {
        let (w, h) = preset.dimensions();
        let mut next = self.project.settings.clone();
        next.width = w;
        next.height = h;
        self.execute_command(Box::new(SetSequenceSettings::new(next)));
        self.viewport.last_rendered_hash = u64::MAX;
        self.viewport.last_rendered_rev = u64::MAX;
        self.set_status(format!(
            "{}: {}",
            self.lang.t("Aspect ratio", "Формат кадра"),
            preset.name()
        ));
    }

    fn add_title_preset(&mut self, preset: TitlePreset, at_time: Option<Time>) {
        let start = at_time.unwrap_or_else(|| self.playback.playhead());
        let dur = Time::from_secs_f64(4.0);
        let default_text = match preset {
            TitlePreset::LowerThird => self.lang.t(
                "Speaker Name\nRole / Subtitle",
                "Имя спикера\nДолжность / подпись",
            ),
            TitlePreset::CenterTitle => self.lang.t("CHAPTER TITLE", "ЗАГОЛОВОК ГЛАВЫ"),
            TitlePreset::CornerTag => self.lang.t("LIVE • KADR", "ЭФИР • KADR"),
            TitlePreset::CinematicCredits => self
                .lang
                .t("Directed by\nKADR Studio", "Режиссёр\nKADR Studio"),
        };
        let overlay = preset.build(start, dur, default_text);
        let title_id = overlay.id;
        let before_rev = self.history.revision();
        self.execute_command(Box::new(AddTitle::new(overlay)));
        if self.history.revision() != before_rev {
            self.selected_title = Some(title_id);
            self.selected_clips.clear();
            self.primary_selected = None;
            self.selected_transition = None;
            self.selected_caption = None;
        }
    }

    pub(super) fn apply_clip_gain(&mut self, clip_id: ClipId, gain_db: f32) {
        let mut target_ids = vec![clip_id];
        if let Some((_, clip)) = self.project.timeline.find_clip(clip_id)
            && let Some(link) = clip.link
        {
            for (_, sib) in self.project.timeline.linked_clip_ids(link) {
                if !target_ids.contains(&sib) {
                    target_ids.push(sib);
                }
            }
        }
        let mut cmds = Vec::with_capacity(target_ids.len());
        for cid in target_ids {
            if let Some((_, clip)) = self.project.timeline.find_clip(cid) {
                let mut snap = ClipPropsSnapshot::from_clip(clip);
                snap.audio.gain_db = (snap.audio.gain_db + gain_db).clamp(-60.0, 24.0);
                cmds.push(SetClipProps::new(cid, snap, None));
            }
        }
        if !cmds.is_empty() {
            self.execute_command(Box::new(SetClipsGainCmd { cmds }));
        }
    }

    pub(super) fn cut_clip_silences(&mut self, clip_id: ClipId, intervals: Vec<(Time, Time)>) {
        let Some((trk, clip)) = self.project.timeline.find_clip(clip_id) else {
            return;
        };
        let trk_id = trk.id;
        let clip_start = clip.timeline_start;
        let clip_end = clip.timeline_end();
        let speed = clip.speed.as_f64().max(1e-4);

        // Map relative source offsets to timeline range, clamp strictly to [clip_start, clip_end],
        // sort ascending and merge overlapping/touching intervals before reverse iteration.
        let mut clamped: Vec<(Time, Time)> = intervals
            .into_iter()
            .filter_map(|(rel_s, rel_e)| {
                let raw_s = Time(clip_start.0 + ((rel_s.0 as f64) / speed).round() as i64);
                let raw_e = Time(clip_start.0 + ((rel_e.0 as f64) / speed).round() as i64);
                let tl_s = raw_s.max(clip_start).min(clip_end);
                let tl_e = raw_e.max(clip_start).min(clip_end);
                (tl_e > tl_s).then_some((tl_s, tl_e))
            })
            .collect();
        clamped.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

        let mut merged: Vec<(Time, Time)> = Vec::with_capacity(clamped.len());
        for (s, e) in clamped {
            if let Some(last) = merged.last_mut()
                && s <= last.1
            {
                if e > last.1 {
                    last.1 = e;
                }
            } else {
                merged.push((s, e));
            }
        }

        // Stage all split/ripple-delete commands strictly from end to start (.rev()) on a scratch
        // project clone so earlier timestamps never shift and every generated SplitAt ClipId is
        // captured inside one atomic CompoundCommand undo step.
        const BOUNDARY_SNAP_TICKS: i64 = 10_000; // 10 ms tolerance against degenerate sliver splits
        let mut staging = self.project.clone();
        let mut cmds: Vec<Box<dyn Command>> = Vec::new();
        let mut cut_count = 0usize;
        for (mut tl_s, mut tl_e) in merged.into_iter().rev() {
            // Find the clip covering this silence span on the same track
            let Some(cur_id) = staging.timeline.find_track(trk_id).and_then(|t| {
                t.clips
                    .iter()
                    .find(|c| tl_s >= c.timeline_start && tl_e <= c.timeline_end())
                    .map(|c| c.id)
            }) else {
                continue;
            };
            let Some((_, cur_clip)) = staging.timeline.find_clip(cur_id) else {
                continue;
            };
            let cur_start = cur_clip.timeline_start;
            let cur_end = cur_clip.timeline_end();

            // Snap near-boundary cuts to clip edges to avoid InvalidSplitTime / sliver clips
            if tl_s.0 - cur_start.0 <= BOUNDARY_SNAP_TICKS {
                tl_s = cur_start;
            }
            if cur_end.0 - tl_e.0 <= BOUNDARY_SNAP_TICKS {
                tl_e = cur_end;
            }
            if tl_e <= tl_s {
                continue;
            }

            // If the entire remaining clip is silent, ripple-delete it directly without splitting
            if tl_s <= cur_start && tl_e >= cur_end {
                let mut del_cmd: Box<dyn Command> =
                    Box::new(RippleDelete::new(vec![cur_id], false));
                if del_cmd.apply(&mut staging).is_ok() {
                    cmds.push(del_cmd);
                    cut_count += 1;
                }
                continue;
            }

            let interval_start_len = cmds.len();
            let mut interval_ok = true;

            // Split right boundary first if strictly inside (leaves left piece with cur_id)
            if tl_e < cur_end {
                let mut split_right: Box<dyn Command> = Box::new(SplitAt::new(cur_id, tl_e, false));
                if split_right.apply(&mut staging).is_ok() {
                    cmds.push(split_right);
                } else {
                    interval_ok = false;
                }
            }
            // Split left boundary if strictly inside
            if interval_ok && tl_s > cur_start {
                let mut split_left: Box<dyn Command> = Box::new(SplitAt::new(cur_id, tl_s, false));
                if split_left.apply(&mut staging).is_ok() {
                    cmds.push(split_left);
                } else {
                    interval_ok = false;
                }
            }

            // Locate the exact silent segment starting at tl_s and ripple-delete it
            if interval_ok
                && let Some(seg_id) = staging.timeline.find_track(trk_id).and_then(|t| {
                    t.clips
                        .iter()
                        .find(|c| {
                            (c.timeline_start.0 - tl_s.0).abs() <= BOUNDARY_SNAP_TICKS
                                && (c.timeline_end().0 - tl_e.0).abs() <= BOUNDARY_SNAP_TICKS
                        })
                        .map(|c| c.id)
                })
            {
                let mut del_cmd: Box<dyn Command> =
                    Box::new(RippleDelete::new(vec![seg_id], false));
                if del_cmd.apply(&mut staging).is_ok() {
                    cmds.push(del_cmd);
                    cut_count += 1;
                } else {
                    interval_ok = false;
                }
            } else {
                interval_ok = false;
            }

            if !interval_ok {
                while cmds.len() > interval_start_len {
                    if let Some(mut prev) = cmds.pop() {
                        prev.revert(&mut staging);
                    }
                }
            }
        }

        if !cmds.is_empty() {
            let before_rev = self.history.revision();
            self.execute_command(Box::new(CompoundCommand::new("Cut Silences", cmds)));
            if self.history.revision() != before_rev {
                self.set_status(format!(
                    "{}: {cut_count}",
                    self.lang
                        .t("Removed silent segments", "Удалено пауз тишины")
                ));
                return;
            }
        }
        self.set_status(format!(
            "{}: 0",
            self.lang
                .t("Removed silent segments", "Удалено пауз тишины")
        ));
    }

    fn auto_reframe_selected_clip(&mut self) {
        let Some(cid) = self.primary_selected_clip() else {
            self.set_status(self.lang.t(
                "Select a video clip first to auto-reframe",
                "Сначала выберите видеоклип для авто-кадрирования",
            ));
            return;
        };
        let Some((trk, clip)) = self.project.timeline.find_clip(cid) else {
            return;
        };
        if trk.kind != TrackKind::Video {
            self.set_status(self.lang.t(
                "Auto-reframe applies to video clips only",
                "Авто-кадрирование применимо только к видеоклипам",
            ));
            return;
        }
        let (src_w, src_h, src_rot) = self
            .project
            .media
            .get(clip.source)
            .and_then(|a| a.video.as_ref())
            .map(|v| (v.width, v.height, v.rotation_deg as i16))
            .unwrap_or((self.project.settings.width, self.project.settings.height, 0));
        let cover = crate::panels::inspector::compute_cover_scale(
            self.project.settings.width,
            self.project.settings.height,
            src_w,
            src_h,
            src_rot,
        );
        let mut next_t = clip.transform;
        next_t.scale_x = cover;
        next_t.scale_y = cover;
        next_t.y = 0.0;
        let snap = ClipPropsSnapshot {
            transform: next_t,
            opacity: clip.opacity,
            audio: clip.audio,
            color_adjust: clip.color_adjust(),
        };
        let before_rev = self.history.revision();
        self.execute_command(Box::new(SetClipProps::new(cid, snap, None)));
        if self.history.revision() != before_rev {
            self.set_status(format!(
                "{} ({cover:.2}x)",
                self.lang.t(
                    "Auto-reframed clip to fill frame",
                    "Клип масштабирован под кадр"
                )
            ));
        }
    }

    fn copy_youtube_chapters(&mut self, ctx: &egui::Context) {
        let text = format_youtube_chapters(&self.project.timeline);
        if text.trim().is_empty() {
            self.set_status(self.lang.t(
                "No timeline markers to copy as YouTube chapters",
                "Нет маркеров таймлайна для глав YouTube",
            ));
        } else {
            ctx.copy_text(text);
            self.set_status(self.lang.t(
                "YouTube chapters copied to clipboard",
                "Главы YouTube скопированы в буфер обмена",
            ));
        }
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
            self.selected_title = None;
            self.selected_caption = None;
        }
    }

    pub(super) fn remove_audio_only(&mut self, clip_id: Option<ClipId>) {
        let Some(cid) = clip_id.or_else(|| self.primary_selected_clip()) else {
            self.set_status(self.lang.t(
                "Select a clip first to remove its audio",
                "Сначала выберите клип, чтобы удалить звук",
            ));
            return;
        };
        let before_rev = self.history.revision();
        self.execute_command(Box::new(RemoveAudioOnly::new(cid)));
        if self.history.revision() != before_rev {
            self.selected_clips
                .retain(|id| self.project.timeline.find_clip(*id).is_some());
            if self
                .primary_selected
                .is_some_and(|id| !self.selected_clips.contains(&id))
            {
                self.primary_selected = self.selected_clips.iter().next().copied();
            }
            self.set_status(self.lang.t(
                "Audio removed (video kept)",
                "Звук удалён (видео сохранено)",
            ));
        }
    }

    pub(super) fn detach_audio(&mut self, clip_id: Option<ClipId>) {
        let Some(cid) = clip_id.or_else(|| self.primary_selected_clip()) else {
            self.set_status(self.lang.t(
                "Select a linked clip to detach audio",
                "Выберите связанный клип, чтобы отделить звук",
            ));
            return;
        };
        let is_linked = self
            .project
            .timeline
            .find_clip(cid)
            .is_some_and(|(_, c)| c.link.is_some());
        if !is_linked {
            self.set_status(
                self.lang
                    .t("Clip audio is already detached", "Звук клипа уже отделён"),
            );
            return;
        }
        let before_rev = self.history.revision();
        self.execute_command(Box::new(UnlinkClips::new(vec![cid])));
        if self.history.revision() != before_rev {
            self.set_status(
                self.lang
                    .t("Audio detached from video", "Звук отделён от видео"),
            );
        }
    }

    pub(super) fn replace_clip_audio_with_asset(&mut self, clip_id: ClipId, media_id: MediaId) {
        let asset_name = self
            .project
            .media
            .get(media_id)
            .map(|a| a.name.clone())
            .unwrap_or_default();
        let before_rev = self.history.revision();
        self.execute_command(Box::new(ReplaceClipAudio::new(clip_id, media_id)));
        if self.history.revision() != before_rev {
            self.set_status(format!(
                "{}: {asset_name}",
                self.lang.t("Audio replaced", "Звук заменён")
            ));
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
            ShortcutAction::CopyAttributes => self.copy_clip_attributes(None),
            ShortcutAction::PasteAttributes => self.paste_clip_attributes(),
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
            ShortcutAction::OpenAiStudio => {
                self.ui_panels.inspector_tab = InspectorTab::Subtitles;
                self.ui_panels.captions_editor.ai_expanded = true;
            }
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
            PaletteCommand::OpenAiDialog => {
                self.ui_panels.inspector_tab = InspectorTab::Subtitles;
                self.ui_panels.captions_editor.ai_expanded = true;
            }
            PaletteCommand::AutoCutSilence => {
                self.ui_panels.inspector_tab = InspectorTab::Subtitles;
                self.ui_panels.captions_editor.ai_expanded = true;
                self.ui_panels.captions_editor.ai_sub_tab = AiWorkbenchTab::SmartAudio;
                let primary = self.primary_selected_clip();
                self.dialogs.ai_dialog.trigger_auto_cut_silence(
                    ctx,
                    &self.project,
                    primary,
                    self.lang,
                );
            }
            PaletteCommand::AddCaptionAtPlayhead => {
                let ph = self.playback.playhead();
                let cue = CaptionCue::new(
                    ph,
                    ph + Time::from_secs_f64(2.0),
                    self.lang.t("New caption", "Новый субтитр"),
                );
                let cid = cue.id;
                let before_rev = self.history.revision();
                self.execute_command(Box::new(AddCaption::new(cue)));
                if self.history.revision() != before_rev {
                    self.selected_caption = Some(cid);
                    self.selected_clips.clear();
                    self.primary_selected = None;
                    self.selected_transition = None;
                    self.selected_title = None;
                    ctx.request_repaint();
                }
            }
            PaletteCommand::CycleCaptionStyle => {
                let all = CaptionStyle::ALL;
                let cur_idx = all
                    .iter()
                    .position(|&s| s == self.project.timeline.caption_style)
                    .unwrap_or(0);
                let next = all[(cur_idx + 1) % all.len()];
                self.execute_command(Box::new(SetCaptionStyle::new(next)));
                self.set_status(format!(
                    "{}: {}",
                    self.lang.t("Caption style", "Стиль субтитров"),
                    self.lang.t(next.label(), next.label_ru())
                ));
                ctx.request_repaint();
            }
            PaletteCommand::ToggleCaptionsVisibility => {
                let next_hidden = !self.project.timeline.captions_hidden;
                self.execute_command(Box::new(SetCaptionsTrackFlags::new(
                    Some(next_hidden),
                    None,
                )));
                self.set_status(if next_hidden {
                    self.lang.t("Captions hidden", "Субтитры скрыты")
                } else {
                    self.lang.t("Captions visible", "Субтитры показаны")
                });
                ctx.request_repaint();
            }
            PaletteCommand::ToggleFollowPlayhead => {
                self.timeline_state.follow_playhead = !self.timeline_state.follow_playhead;
                self.set_status(if self.timeline_state.follow_playhead {
                    self.lang.t(
                        "Timeline auto-scroll enabled",
                        "Автоскролл таймлайна включён",
                    )
                } else {
                    self.lang.t(
                        "Timeline auto-scroll disabled",
                        "Автоскролл таймлайна выключен",
                    )
                });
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
            PaletteCommand::InsertFreezeFrame => {
                self.insert_freeze_frame_at(None, None, None, Time::from_secs_f64(2.0));
            }
            PaletteCommand::DeleteSelected => self.delete_selected(),
            PaletteCommand::RippleDeleteSelected => self.ripple_delete_selected(),
            PaletteCommand::RemoveAudioOnly => self.remove_audio_only(None),
            PaletteCommand::DetachAudio => self.detach_audio(None),
            PaletteCommand::ReplaceAudioFromFile => {
                if let Some(cid) = self.primary_selected_clip() {
                    self.open_replace_audio_dialog(ctx, cid);
                } else {
                    self.set_status(self.lang.t(
                        "Select a clip first to replace its audio",
                        "Сначала выберите клип, чтобы заменить звук",
                    ));
                }
            }
            PaletteCommand::CopyClips => self.copy_selected_clips(),
            PaletteCommand::PasteClips => self.paste_clips_at(None),
            PaletteCommand::CopyAttributes => self.copy_clip_attributes(None),
            PaletteCommand::PasteAttributes => self.paste_clip_attributes(),
            PaletteCommand::CopyYouTubeChapters => self.copy_youtube_chapters(ctx),
            PaletteCommand::AddMarker => {
                let ph = self.playback.playhead();
                self.add_marker_at(ph, None);
            }
            PaletteCommand::AddTitlePreset(preset) => self.add_title_preset(preset, None),
            PaletteCommand::ApplyColorPreset(preset) => self.apply_color_preset(None, preset),
            PaletteCommand::ApplyAspectPreset(preset) => self.apply_aspect_preset(preset),
            PaletteCommand::AutoReframeVertical => self.auto_reframe_selected_clip(),
            PaletteCommand::AddVideoTrack => {
                let n = self.project.timeline.video_tracks.len() + 1;
                self.execute_command(Box::new(AddTrack::new(TrackKind::Video, format!("V{n}"))));
            }
            PaletteCommand::AddAudioTrack => {
                let n = self.project.timeline.audio_tracks.len() + 1;
                self.execute_command(Box::new(AddTrack::new(TrackKind::Audio, format!("A{n}"))));
            }
            PaletteCommand::ToggleScopes => {
                self.viewport.scopes.open = !self.viewport.scopes.open;
            }
            PaletteCommand::ToggleSafeMargins => {
                self.viewport.show_safe_margins = !self.viewport.show_safe_margins;
            }
            PaletteCommand::ToggleRuleOfThirds => {
                self.viewport.show_rule_of_thirds = !self.viewport.show_rule_of_thirds;
            }
            PaletteCommand::ToggleEffectsBypass => {
                let next = !self.playback.effects_bypass();
                self.playback.set_effects_bypass(next);
                self.viewport.last_rendered_hash = u64::MAX;
            }
            PaletteCommand::ToggleUseProxies => self.set_use_proxies(!self.perf.use_proxies),
            PaletteCommand::ToggleHwDecode => self.set_hw_decode(!self.perf.hw_decode_enabled),
            PaletteCommand::ToggleHwProxyEncode => {
                self.set_hw_proxy_encode(!self.perf.hw_proxy_encode);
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
            PaletteCommand::WorkspaceEdit => self.set_workspace(WorkspacePreset::Edit),
            PaletteCommand::WorkspaceColor => self.set_workspace(WorkspacePreset::Color),
            PaletteCommand::WorkspaceAudio => self.set_workspace(WorkspacePreset::Audio),
            PaletteCommand::WorkspaceTitlesAi => self.set_workspace(WorkspacePreset::TitlesAi),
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
        let modal_open = ui_locked
            || self.dialogs.export_dialog.is_some()
            || self.dialogs.close_confirm_open
            || self.dialogs.marker_edit.is_some();

        // OS drag-and-drop file import (blocked while export, recovery, close, or marker modal is active)
        if !modal_open {
            let dropped: Vec<PathBuf> = ctx.input(|i| {
                i.raw
                    .dropped_files
                    .iter()
                    .map(|f| f.path().to_path_buf())
                    .filter(|p| !p.as_os_str().is_empty())
                    .collect()
            });
            if !dropped.is_empty() {
                self.import_paths(ctx, &dropped);
            }
        }

        // Keyboard shortcuts (blocked while export dialog, recovery, close, or marker modal is
        // active; Command Palette itself still accepts Ctrl+K to toggle closed).
        if !modal_open
            && let Some(act) =
                shortcuts::poll_shortcuts_with_palette(ctx, self.dialogs.command_palette.open)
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
                    self.ui_panels.inspector_tab = InspectorTab::Subtitles;
                    self.ui_panels.captions_editor.ai_expanded = true;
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
                AppAction::ExecuteCommand(cmd) => {
                    let is_cap = cmd.is_captions_only();
                    self.execute_command(cmd);
                    if is_cap {
                        ctx.request_repaint();
                    }
                }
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
                AppAction::SetClipAudioDsp {
                    track_id,
                    clip_id,
                    dsp,
                } => self.execute_command(Box::new(SetClipAudioDsp::new(track_id, clip_id, dsp))),
                AppAction::SetClipSpeed { clip_id, speed } => {
                    self.execute_command(Box::new(SetClipSpeedCmd::new(clip_id, speed)));
                }
                AppAction::ApplyColorPreset(preset) => {
                    self.apply_color_preset(None, preset);
                }
                AppAction::ApplyLutGrade { clip_id, grade } => {
                    if let Some(clip) = self
                        .project
                        .timeline
                        .find_clip(clip_id)
                        .map(|(_, c)| c.clone())
                    {
                        self.execute_command(Box::new(ApplyLutGradeCmd::new(&clip, grade)));
                    }
                }
                AppAction::ApplyAspectPreset(preset) => self.apply_aspect_preset(preset),
                AppAction::CopyClipAttributes => self.copy_clip_attributes(None),
                AppAction::PasteClipAttributes => self.paste_clip_attributes(),
                AppAction::InsertFreezeFrame { track_id, clip_id } => {
                    self.insert_freeze_frame_at(
                        Some(track_id),
                        Some(clip_id),
                        None,
                        Time::from_secs_f64(2.0),
                    );
                }
                AppAction::SetTransitionKind {
                    track_id,
                    transition_id,
                    kind,
                } => self.execute_command(Box::new(SetTransitionKind::new(
                    track_id,
                    transition_id,
                    kind,
                ))),
                AppAction::SelectTitle(tid) => {
                    self.selected_title = tid;
                    if tid.is_some() {
                        self.selected_clips.clear();
                        self.primary_selected = None;
                        self.selected_transition = None;
                        self.selected_caption = None;
                    }
                }
                AppAction::SelectCaption(cid) => {
                    self.selected_caption = cid;
                    if cid.is_some() {
                        self.selected_clips.clear();
                        self.primary_selected = None;
                        self.selected_transition = None;
                        self.selected_title = None;
                        self.ui_panels.inspector_tab = InspectorTab::Subtitles;
                    }
                }
                AppAction::FocusCaptionEditor(cid) => {
                    self.selected_caption = Some(cid);
                    self.selected_clips.clear();
                    self.primary_selected = None;
                    self.selected_transition = None;
                    self.selected_title = None;
                    self.ui_panels.inspector_tab = InspectorTab::Subtitles;
                    self.ui_panels.captions_editor.focus_cue = Some(cid);
                }
                AppAction::AddTitlePreset(preset) => {
                    self.add_title_preset(preset, None);
                }
                AppAction::UpdateTitle(overlay) => {
                    self.execute_command(Box::new(UpdateTitle::new(overlay)));
                }
                AppAction::RemoveTitle(tid) => {
                    let before_rev = self.history.revision();
                    self.execute_command(Box::new(RemoveTitle::new(tid)));
                    if self.history.revision() != before_rev && self.selected_title == Some(tid) {
                        self.selected_title = None;
                    }
                }
                AppAction::SetCaptionAppearance(appearance) => {
                    let before_rev = self.history.revision();
                    self.execute_command(Box::new(SetCaptionAppearance::new(appearance)));
                    if self.history.revision() != before_rev {
                        ctx.request_repaint();
                    }
                }
                AppAction::ToggleScopes => {
                    self.viewport.scopes.open = !self.viewport.scopes.open;
                }
                AppAction::ToggleEffectsBypass => {
                    let next = !self.playback.effects_bypass();
                    self.playback.set_effects_bypass(next);
                    self.viewport.last_rendered_hash = u64::MAX;
                }
                AppAction::CopyYouTubeChapters => self.copy_youtube_chapters(ctx),
                AppAction::SeekTo(t) => self.playback.seek(t),
                AppAction::SelectClip(cid) => {
                    self.selected_clips.clear();
                    if let Some(id) = cid {
                        self.selected_clips.insert(id);
                    }
                    self.primary_selected = cid;
                    self.selected_transition = None;
                    self.selected_title = None;
                    self.selected_caption = None;
                }
                AppAction::SelectClips(ids) => {
                    self.primary_selected = ids.first().copied();
                    self.selected_clips = ids.into_iter().collect();
                    self.selected_transition = None;
                    if !self.selected_clips.is_empty() {
                        self.selected_title = None;
                        self.selected_caption = None;
                    }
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
                    self.selected_title = None;
                    self.selected_caption = None;
                }
                AppAction::AddSelectClip(cid) => {
                    self.selected_clips.insert(cid);
                    self.primary_selected = Some(cid);
                    self.selected_transition = None;
                    self.selected_title = None;
                    self.selected_caption = None;
                }
                AppAction::SelectTransition(tid) => {
                    self.selected_transition = tid;
                    self.selected_clips.clear();
                    self.primary_selected = None;
                    self.selected_title = None;
                    self.selected_caption = None;
                }
                AppAction::SetEditTool(tool) => self.edit_tool = tool,
                AppAction::SplitAtPlayhead => self.split_selected_or_under_playhead(),
                AppAction::CopySelected => self.copy_selected_clips(),
                AppAction::PasteAt(at) => self.paste_clips_at(at),
                AppAction::DeleteSelected => self.delete_selected(),
                AppAction::RippleDeleteSelected => self.ripple_delete_selected(),
                AppAction::RemoveAudioOnly(cid) => self.remove_audio_only(Some(cid)),
                AppAction::ReplaceClipAudioFromFile(cid) => {
                    self.open_replace_audio_dialog(ctx, cid);
                }
                AppAction::ReplaceClipAudioWithAsset { clip_id, media_id } => {
                    self.replace_clip_audio_with_asset(clip_id, media_id);
                }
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

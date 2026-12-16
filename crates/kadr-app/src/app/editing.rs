use super::KadrApp;
use super::state::MarkerEditPrompt;
use crate::dialogs::command_palette::PaletteCommand;
use crate::panels::{AppAction, EditTool};
use crate::shortcuts::{self, ShortcutAction};
use crate::workspace::WorkspacePreset;
use kadr_core::{
    AddClips, AddMarker, AddTitle, AddTrack, AspectPreset, ClearKeyframes, Clip,
    ClipAttributesClipboard, ClipId, ClipPropsSnapshot, ColorPreset, Command, EditError,
    InsertFreezeFrame, LinkId, Marker, MarkerColor, MediaId, PasteClipAttributes, Project,
    Rational, RemoveAudioOnly, RemoveClips, RemoveKeyframe, RemoveTitle, RemoveTransition,
    ReplaceClipAudio, RippleDelete, SetClipAudioDsp, SetClipEffects, SetClipProps, SetKeyframe,
    SetSequenceSettings, SetTransitionKind, SplitAt, Time, TitlePreset, Track, TrackId, TrackKind,
    UnlinkClips, UpdateTitle, format_youtube_chapters, remove_autosave,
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

    fn insert_freeze_frame_at(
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
        self.execute_command(Box::new(SetClipProps::new(cid, props, None)));
        self.execute_command(Box::new(SetClipEffects::new(cid, next_fx)));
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
        for cid in target_ids {
            if let Some((_, clip)) = self.project.timeline.find_clip(cid) {
                let mut snap = ClipPropsSnapshot::from_clip(clip);
                snap.audio.gain_db = (snap.audio.gain_db + gain_db).clamp(-60.0, 24.0);
                self.execute_command(Box::new(SetClipProps::new(cid, snap, None)));
            }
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

        // Process strictly from end to start (.rev()) so each RippleDelete never shifts earlier timestamps.
        const BOUNDARY_SNAP_TICKS: i64 = 10_000; // 10 ms tolerance against degenerate sliver splits
        let mut cut_count = 0usize;
        for (mut tl_s, mut tl_e) in merged.into_iter().rev() {
            // Find the clip covering this silence span on the same track
            let Some(cur_id) = self.project.timeline.find_track(trk_id).and_then(|t| {
                t.clips
                    .iter()
                    .find(|c| tl_s >= c.timeline_start && tl_e <= c.timeline_end())
                    .map(|c| c.id)
            }) else {
                continue;
            };
            let Some((_, cur_clip)) = self.project.timeline.find_clip(cur_id) else {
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
                let before_rev = self.history.revision();
                self.execute_command(Box::new(RippleDelete::new(vec![cur_id], false)));
                if self.history.revision() != before_rev {
                    cut_count += 1;
                }
                continue;
            }

            // Split right boundary first if strictly inside (leaves left piece with cur_id)
            if tl_e < cur_end {
                let before_rev = self.history.revision();
                self.execute_command(Box::new(SplitAt::new(cur_id, tl_e, false)));
                if self.history.revision() == before_rev {
                    continue;
                }
            }
            // Split left boundary if strictly inside
            if tl_s > cur_start {
                let before_rev = self.history.revision();
                self.execute_command(Box::new(SplitAt::new(cur_id, tl_s, false)));
                if self.history.revision() == before_rev {
                    continue;
                }
            }

            // Locate the exact silent segment starting at tl_s and ripple-delete it
            if let Some(seg_id) = self.project.timeline.find_track(trk_id).and_then(|t| {
                t.clips
                    .iter()
                    .find(|c| {
                        (c.timeline_start.0 - tl_s.0).abs() <= BOUNDARY_SNAP_TICKS
                            && (c.timeline_end().0 - tl_e.0).abs() <= BOUNDARY_SNAP_TICKS
                    })
                    .map(|c| c.id)
            }) {
                let before_rev = self.history.revision();
                self.execute_command(Box::new(RippleDelete::new(vec![seg_id], false)));
                if self.history.revision() != before_rev {
                    cut_count += 1;
                }
            }
        }
        self.set_status(format!(
            "{}: {cut_count}",
            self.lang
                .t("Removed silent segments", "Удалено пауз тишины")
        ));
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
            PaletteCommand::OpenAiDialog | PaletteCommand::AutoCutSilence => {
                self.dialogs.ai_dialog.open = true;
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
        // active; Command Palette itself still accepts Ctrl+K to toggle closed).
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
                    }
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
                    if cid.is_some() {
                        self.selected_title = None;
                    }
                }
                AppAction::SelectClips(ids) => {
                    self.primary_selected = ids.first().copied();
                    self.selected_clips = ids.into_iter().collect();
                    self.selected_transition = None;
                    if !self.selected_clips.is_empty() {
                        self.selected_title = None;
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
                }
                AppAction::AddSelectClip(cid) => {
                    self.selected_clips.insert(cid);
                    self.primary_selected = Some(cid);
                    self.selected_transition = None;
                    self.selected_title = None;
                }
                AppAction::SelectTransition(tid) => {
                    self.selected_transition = tid;
                    self.selected_clips.clear();
                    self.primary_selected = None;
                    self.selected_title = None;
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

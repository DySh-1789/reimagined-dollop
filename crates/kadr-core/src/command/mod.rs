mod caption;
mod clip;
mod keyframe;
mod marker;
mod ripple;
mod title;
mod track;
mod transition;

pub use caption::{
    AddCaption, MergeCaptions, RemoveCaption, ReplaceCaptions, SetCaptionAppearance,
    SetCaptionStyle, SetCaptionsTrackFlags, SplitCaption, UpdateCaption,
};
pub use clip::{
    AddClips, ClipMove, ClipPropsSnapshot, ImportMedia, InsertFreezeFrame, LinkClips, MoveClips,
    RelocateMedia, RemoveAudioOnly, RemoveClips, ReplaceClipAudio, SetClipProps, SplitAt, TrimClip,
    TrimEdge, UnlinkClips,
};
pub use keyframe::{
    ClearKeyframes, ClipAttributesClipboard, PasteClipAttributes, RemoveKeyframe, SetClipAudioDsp,
    SetClipEffects, SetKeyframe,
};
pub use marker::{AddMarker, RemoveMarker, UpdateMarker};
pub use ripple::{RippleDelete, RippleTrim, RollingEdit, SlideClip, SlipClip};
pub use title::{AddTitle, RemoveTitle, UpdateTitle};
pub use track::{AddTrack, RemoveTrack, SetSequenceSettings, SetTrackFlags};
pub use transition::{AddTransition, RemoveTransition, SetTransitionDuration, SetTransitionKind};

use crate::captions::{CaptionAppearance, CaptionCue, CaptionId, CaptionStyle};
use crate::clip::ClipId;
use crate::marker::{Marker, MarkerId};
use crate::media::MediaId;
use crate::project::Project;
use crate::timeline::{Timeline, Track, TrackId, ValidationError};
use crate::titles::{TitleId, TitleOverlay};
use crate::transition::TransitionId;
use std::collections::{BTreeSet, VecDeque};
use thiserror::Error;

pub const MAX_HISTORY: usize = 200;

#[derive(Debug, Error)]
pub enum EditError {
    #[error("track {0:?} not found")]
    TrackNotFound(TrackId),
    #[error("track {0:?} is locked")]
    TrackLocked(TrackId),
    #[error("clip {0:?} not found")]
    ClipNotFound(ClipId),
    #[error("transition {0:?} not found")]
    TransitionNotFound(TransitionId),
    #[error("marker {0:?} not found")]
    MarkerNotFound(MarkerId),
    #[error("caption {0:?} not found")]
    CaptionNotFound(CaptionId),
    #[error("title {0:?} not found")]
    TitleNotFound(TitleId),
    #[error("media asset {0:?} not found")]
    MediaNotFound(MediaId),
    #[error("cannot remove the last track of this kind")]
    CannotRemoveLastTrack,
    #[error("invalid split time (must lie strictly inside clip)")]
    InvalidSplitTime,
    #[error("insufficient source handles for transition")]
    InsufficientHandles,
    #[error("incompatible track kind for move")]
    IncompatibleTrackKind,
    #[error("invalid edit: {0}")]
    InvalidEdit(&'static str),
    #[error("validation failed: {0}")]
    Validation(#[from] ValidationError),
    #[error("project validation failed: {0}")]
    ProjectValidation(String),
}

pub trait Command: Send + std::fmt::Debug {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError>;
    fn revert(&mut self, project: &mut Project);
    fn label(&self) -> &str;
    /// Returns `true` for commands that only mutate clip visual/audio properties without
    /// altering timeline structure or clip timing (enables fast playback property sync).
    fn is_clip_props_only(&self) -> bool {
        false
    }
    /// Returns `true` for commands that only mutate captions/subtitles or their track flags
    /// without altering video/audio tracks, allowing callers to skip playback decoder resync.
    fn is_captions_only(&self) -> bool {
        false
    }
    /// Optional coalescing for continuous UI drags (e.g. inspector sliders).
    fn try_merge(&mut self, _next: &mut dyn Command) -> bool {
        false
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any;
}

/// Transactional batch command that executes sub-commands sequentially and reverts
/// already-applied sub-commands in reverse order if any step fails.
#[derive(Debug)]
pub struct CompoundCommand {
    label: String,
    commands: Vec<Box<dyn Command>>,
}

impl CompoundCommand {
    pub fn new(label: impl Into<String>, commands: Vec<Box<dyn Command>>) -> Self {
        Self {
            label: label.into(),
            commands,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    pub fn len(&self) -> usize {
        self.commands.len()
    }
}

impl Command for CompoundCommand {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        for i in 0..self.commands.len() {
            if let Err(e) = self.commands[i].apply(project) {
                for cmd in self.commands[..i].iter_mut().rev() {
                    cmd.revert(project);
                }
                return Err(e);
            }
        }
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        for cmd in self.commands.iter_mut().rev() {
            cmd.revert(project);
        }
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn is_clip_props_only(&self) -> bool {
        !self.commands.is_empty() && self.commands.iter().all(|c| c.is_clip_props_only())
    }

    fn is_captions_only(&self) -> bool {
        !self.commands.is_empty() && self.commands.iter().all(|c| c.is_captions_only())
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

/// Compact per-track undo delta storing only the tracks, markers, and captions actually modified
/// by a command, avoiding full `Timeline::clone()` memory amplification across `MAX_HISTORY` entries.
#[derive(Debug, Clone)]
struct TimelineDelta {
    video_tracks: Vec<(usize, Track)>,
    audio_tracks: Vec<(usize, Track)>,
    markers: Option<Vec<Marker>>,
    captions: Option<Vec<CaptionCue>>,
    titles: Option<Vec<TitleOverlay>>,
    caption_style: Option<CaptionStyle>,
    caption_appearance: Option<CaptionAppearance>,
    captions_hidden: Option<bool>,
    captions_locked: Option<bool>,
}

impl TimelineDelta {
    /// Captures only the tracks, markers, captions, and titles from `before` that differ from `after`.
    fn from_diff(before: Timeline, after: &Timeline) -> Self {
        let video_tracks = before
            .video_tracks
            .into_iter()
            .enumerate()
            .filter(|(i, t)| after.video_tracks.get(*i) != Some(t))
            .collect();
        let audio_tracks = before
            .audio_tracks
            .into_iter()
            .enumerate()
            .filter(|(i, t)| after.audio_tracks.get(*i) != Some(t))
            .collect();
        let markers = (before.markers != after.markers).then_some(before.markers);
        let captions = (before.captions != after.captions).then_some(before.captions);
        let titles = (before.titles != after.titles).then_some(before.titles);
        let caption_style =
            (before.caption_style != after.caption_style).then_some(before.caption_style);
        let caption_appearance = (before.caption_appearance != after.caption_appearance)
            .then_some(before.caption_appearance);
        let captions_hidden =
            (before.captions_hidden != after.captions_hidden).then_some(before.captions_hidden);
        let captions_locked =
            (before.captions_locked != after.captions_locked).then_some(before.captions_locked);
        Self {
            video_tracks,
            audio_tracks,
            markers,
            captions,
            titles,
            caption_style,
            caption_appearance,
            captions_hidden,
            captions_locked,
        }
    }

    /// Captures the subset of `source` matching the track/marker/caption/title slots touched by `mask`.
    fn capture_matching(source: &Timeline, mask: &TimelineDelta) -> Self {
        let video_tracks = mask
            .video_tracks
            .iter()
            .filter_map(|(i, masked)| {
                let found = source
                    .video_tracks
                    .get(*i)
                    .filter(|t| t.id == masked.id)
                    .or_else(|| source.video_tracks.iter().find(|t| t.id == masked.id));
                found.cloned().map(|t| (*i, t))
            })
            .collect();
        let audio_tracks = mask
            .audio_tracks
            .iter()
            .filter_map(|(i, masked)| {
                let found = source
                    .audio_tracks
                    .get(*i)
                    .filter(|t| t.id == masked.id)
                    .or_else(|| source.audio_tracks.iter().find(|t| t.id == masked.id));
                found.cloned().map(|t| (*i, t))
            })
            .collect();
        let markers = mask.markers.as_ref().map(|_| source.markers.clone());
        let captions = mask.captions.as_ref().map(|_| source.captions.clone());
        let titles = mask.titles.as_ref().map(|_| source.titles.clone());
        let caption_style = mask.caption_style.map(|_| source.caption_style);
        let caption_appearance = mask.caption_appearance.map(|_| source.caption_appearance);
        let captions_hidden = mask.captions_hidden.map(|_| source.captions_hidden);
        let captions_locked = mask.captions_locked.map(|_| source.captions_locked);
        Self {
            video_tracks,
            audio_tracks,
            markers,
            captions,
            titles,
            caption_style,
            caption_appearance,
            captions_hidden,
            captions_locked,
        }
    }

    /// Applies saved tracks, markers, captions, and titles back onto `timeline`.
    fn restore(self, timeline: &mut Timeline) {
        for (i, t) in self.video_tracks {
            if let Some(slot) = timeline.video_tracks.get_mut(i)
                && slot.id == t.id
            {
                *slot = t;
            } else if let Some(slot) = timeline.video_tracks.iter_mut().find(|s| s.id == t.id) {
                *slot = t;
            }
        }
        for (i, t) in self.audio_tracks {
            if let Some(slot) = timeline.audio_tracks.get_mut(i)
                && slot.id == t.id
            {
                *slot = t;
            } else if let Some(slot) = timeline.audio_tracks.iter_mut().find(|s| s.id == t.id) {
                *slot = t;
            }
        }
        if let Some(markers) = self.markers {
            timeline.markers = markers;
        }
        if let Some(captions) = self.captions {
            timeline.captions = captions;
        }
        if let Some(titles) = self.titles {
            timeline.titles = titles;
        }
        if let Some(style) = self.caption_style {
            timeline.caption_style = style;
        }
        if let Some(appearance) = self.caption_appearance {
            timeline.caption_appearance = appearance;
        }
        if let Some(hidden) = self.captions_hidden {
            timeline.captions_hidden = hidden;
        }
        if let Some(locked) = self.captions_locked {
            timeline.captions_locked = locked;
        }
    }
}

#[derive(Debug, Default)]
pub struct History {
    undo_stack: VecDeque<Box<dyn Command>>,
    redo_stack: Vec<Box<dyn Command>>,
    revision: u64,
}

impl History {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.undo_stack.back().map(|c| c.label())
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.redo_stack.last().map(|c| c.label())
    }

    pub fn undo_labels(&self) -> Vec<&str> {
        self.undo_stack.iter().rev().map(|c| c.label()).collect()
    }

    pub fn redo_labels(&self) -> Vec<&str> {
        self.redo_stack.iter().rev().map(|c| c.label()).collect()
    }

    pub fn execute(
        &mut self,
        project: &mut Project,
        mut cmd: Box<dyn Command>,
    ) -> Result<(), EditError> {
        cmd.apply(project)?;
        self.redo_stack.clear();
        self.revision += 1;
        if let Some(prev) = self.undo_stack.back_mut()
            && prev.try_merge(cmd.as_mut())
        {
            return Ok(());
        }
        self.undo_stack.push_back(cmd);
        while self.undo_stack.len() > MAX_HISTORY {
            self.undo_stack.pop_front();
        }
        Ok(())
    }

    pub fn undo(&mut self, project: &mut Project) -> bool {
        let Some(mut cmd) = self.undo_stack.pop_back() else {
            return false;
        };
        cmd.revert(project);
        self.redo_stack.push(cmd);
        self.revision += 1;
        true
    }

    pub fn redo(&mut self, project: &mut Project) -> Result<bool, EditError> {
        let Some(mut cmd) = self.redo_stack.pop() else {
            return Ok(false);
        };
        if let Err(e) = cmd.apply(project) {
            self.redo_stack.push(cmd);
            return Err(e);
        }
        self.undo_stack.push_back(cmd);
        while self.undo_stack.len() > MAX_HISTORY {
            self.undo_stack.pop_front();
        }
        self.revision += 1;
        Ok(true)
    }

    pub fn clear(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.revision = self.revision.wrapping_add(1);
    }
}

pub(super) fn ensure_unlocked(timeline: &Timeline, track_id: TrackId) -> Result<(), EditError> {
    let trk = timeline
        .find_track(track_id)
        .ok_or(EditError::TrackNotFound(track_id))?;
    if trk.locked {
        return Err(EditError::TrackLocked(track_id));
    }
    Ok(())
}

pub(super) fn expand_linked(
    timeline: &Timeline,
    ids: &[ClipId],
    unlinked: bool,
) -> Result<Vec<ClipId>, EditError> {
    let mut set = BTreeSet::new();
    for &id in ids {
        let (_, clip) = timeline.find_clip(id).ok_or(EditError::ClipNotFound(id))?;
        set.insert(id);
        if !unlinked && let Some(link) = clip.link {
            for (_, linked_id) in timeline.linked_clip_ids(link) {
                set.insert(linked_id);
            }
        }
    }
    Ok(set.into_iter().collect())
}

pub(super) fn prune_invalid_transitions_on_track(
    track: &mut Track,
    pool: &crate::media::MediaPool,
) {
    track.remove_broken_transitions();
    track.transitions.retain(|tr| {
        let Some(li) = track.clips.iter().position(|c| c.id == tr.left) else {
            return false;
        };
        let Some(right) = track.clips.get(li + 1) else {
            return false;
        };
        if right.id != tr.right || tr.duration.0 <= 0 {
            return false;
        }
        let left = &track.clips[li];
        let Some(la) = pool.get(left.source) else {
            return false;
        };
        let Some(ra) = pool.get(right.source) else {
            return false;
        };
        let lh = tr.left_half();
        let rh = tr.right_half();
        if lh > left.duration || rh > right.duration {
            return false;
        }
        if !la.is_image && left.source_end().saturating_add(rh.scale(left.speed)) > la.duration {
            return false;
        }
        if !ra.is_image && right.source_in < lh.scale(right.speed) {
            return false;
        }
        true
    });

    if track.transitions.len() > 1 {
        let clips = &track.clips;
        let mut with_spans: Vec<_> = track
            .transitions
            .drain(..)
            .filter_map(|tr| {
                let li = clips.iter().position(|c| c.id == tr.left)?;
                let (start, end) = tr.span_at_junction(clips[li].timeline_end());
                Some((start, end, tr))
            })
            .collect();
        with_spans.sort_by_key(|(start, _, _)| *start);
        let mut prev: Option<(crate::time::Time, crate::time::Time)> = None;
        for (cur_start, cur_end, tr) in with_spans {
            if let Some((prev_start, prev_end)) = prev
                && (cur_start < prev_end || cur_start == prev_start)
            {
                continue;
            }
            prev = Some((cur_start, cur_end));
            track.transitions.push(tr);
        }
    }
}

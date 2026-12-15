use crate::clip::{Clip, ClipAudio, ClipId, LinkId, Transform};
use crate::marker::{Marker, MarkerColor, MarkerId};
use crate::media::{MediaAsset, MediaId};
use crate::project::Project;
use crate::time::Time;
use crate::timeline::{Timeline, Track, TrackId, TrackKind, ValidationError};
use crate::transition::{Transition, TransitionId, TransitionKind};
use std::collections::{BTreeSet, HashMap, VecDeque};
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
    /// Optional coalescing for continuous UI drags (e.g. inspector sliders).
    fn try_merge(&mut self, _next: &mut dyn Command) -> bool {
        false
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any;
}

/// Compact per-track undo delta storing only the tracks and markers actually modified by a command,
/// avoiding full `Timeline::clone()` memory amplification across `MAX_HISTORY` entries.
#[derive(Debug, Clone)]
struct TimelineDelta {
    video_tracks: Vec<(usize, Track)>,
    audio_tracks: Vec<(usize, Track)>,
    markers: Option<Vec<Marker>>,
}

impl TimelineDelta {
    /// Captures only the tracks and markers from `before` that differ from `after`.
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
        Self {
            video_tracks,
            audio_tracks,
            markers,
        }
    }

    /// Captures the subset of `source` matching the track/marker slots touched by `mask`.
    fn capture_matching(source: &Timeline, mask: &TimelineDelta) -> Self {
        let video_tracks = mask
            .video_tracks
            .iter()
            .filter_map(|(i, _)| source.video_tracks.get(*i).cloned().map(|t| (*i, t)))
            .collect();
        let audio_tracks = mask
            .audio_tracks
            .iter()
            .filter_map(|(i, _)| source.audio_tracks.get(*i).cloned().map(|t| (*i, t)))
            .collect();
        let markers = mask.markers.as_ref().map(|_| source.markers.clone());
        Self {
            video_tracks,
            audio_tracks,
            markers,
        }
    }

    /// Applies saved tracks and markers back onto `timeline`.
    fn restore(self, timeline: &mut Timeline) {
        for (i, t) in self.video_tracks {
            if let Some(slot) = timeline.video_tracks.get_mut(i) {
                *slot = t;
            }
        }
        for (i, t) in self.audio_tracks {
            if let Some(slot) = timeline.audio_tracks.get_mut(i) {
                *slot = t;
            }
        }
        if let Some(markers) = self.markers {
            timeline.markers = markers;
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
    }
}

fn ensure_unlocked(timeline: &Timeline, track_id: TrackId) -> Result<(), EditError> {
    let trk = timeline
        .find_track(track_id)
        .ok_or(EditError::TrackNotFound(track_id))?;
    if trk.locked {
        return Err(EditError::TrackLocked(track_id));
    }
    Ok(())
}

fn expand_linked(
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

fn prune_invalid_transitions_on_track(track: &mut Track, pool: &crate::media::MediaPool) {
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
        if !la.is_image && left.source_end() + rh.scale(left.speed) > la.duration {
            return false;
        }
        if !ra.is_image && right.source_in < lh.scale(right.speed) {
            return false;
        }
        true
    });
}

// ---------------------------------------------------------------------------
// ImportMedia
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct ImportMedia {
    pub asset: MediaAsset,
    prev_asset: Option<MediaAsset>,
    applied: bool,
}

impl ImportMedia {
    pub fn new(asset: MediaAsset) -> Self {
        Self {
            asset,
            prev_asset: None,
            applied: false,
        }
    }
}

impl Command for ImportMedia {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        let prev = project.media.get(self.asset.id).cloned();
        project.media.insert(self.asset.clone());
        if let Err(msg) = project.validate() {
            if let Some(old) = prev {
                project.media.insert(old);
            } else {
                project.media.remove(self.asset.id);
            }
            return Err(EditError::ProjectValidation(msg));
        }
        self.prev_asset = prev;
        self.applied = true;
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if !self.applied {
            return;
        }
        if let Some(prev) = self.prev_asset.clone() {
            project.media.insert(prev);
        } else {
            project.media.remove(self.asset.id);
        }
    }

    fn label(&self) -> &str {
        "Import Media"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// AddClips
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct AddClips {
    pub placements: Vec<(TrackId, Clip)>,
    prev_delta: Option<TimelineDelta>,
}

impl AddClips {
    pub fn new(placements: Vec<(TrackId, Clip)>) -> Self {
        Self {
            placements,
            prev_delta: None,
        }
    }
}

impl Command for AddClips {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        for (track_id, _) in &self.placements {
            ensure_unlocked(&project.timeline, *track_id)?;
        }
        let backup = project.timeline.clone();
        for (track_id, clip) in &self.placements {
            let trk = project
                .timeline
                .find_track_mut(*track_id)
                .ok_or(EditError::TrackNotFound(*track_id))?;
            trk.clips.push(clip.clone());
            trk.sort_clips();
        }
        if let Err(e) = project.timeline.validate(&project.media) {
            project.timeline = backup;
            return Err(e.into());
        }
        if let Err(msg) = project.validate() {
            project.timeline = backup;
            return Err(EditError::ProjectValidation(msg));
        }
        self.prev_delta = Some(TimelineDelta::from_diff(backup, &project.timeline));
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(delta) = self.prev_delta.take() {
            delta.restore(&mut project.timeline);
        }
    }

    fn label(&self) -> &str {
        "Add Clips"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// RemoveClips
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct RemoveClips {
    pub clip_ids: Vec<ClipId>,
    pub unlinked: bool,
    prev_delta: Option<TimelineDelta>,
}

impl RemoveClips {
    pub fn new(clip_ids: Vec<ClipId>, unlinked: bool) -> Self {
        Self {
            clip_ids,
            unlinked,
            prev_delta: None,
        }
    }
}

impl Command for RemoveClips {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        let targets: BTreeSet<ClipId> =
            expand_linked(&project.timeline, &self.clip_ids, self.unlinked)?
                .into_iter()
                .collect();
        for trk in project.timeline.all_tracks() {
            if trk.locked && trk.clips.iter().any(|c| targets.contains(&c.id)) {
                return Err(EditError::TrackLocked(trk.id));
            }
        }
        let backup = project.timeline.clone();

        for trk in project.timeline.all_tracks_mut() {
            if trk.clips.iter().any(|c| targets.contains(&c.id)) {
                trk.clips.retain(|c| !targets.contains(&c.id));
                trk.remove_broken_transitions();
            }
        }
        project.timeline.prune_orphan_clip_markers();
        if let Err(e) = project.timeline.validate(&project.media) {
            project.timeline = backup;
            return Err(e.into());
        }
        self.prev_delta = Some(TimelineDelta::from_diff(backup, &project.timeline));
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(delta) = self.prev_delta.take() {
            delta.restore(&mut project.timeline);
        }
    }

    fn label(&self) -> &str {
        "Remove Clips"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// MoveClips
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ClipMove {
    pub clip_id: ClipId,
    pub new_track: TrackId,
    pub new_start: Time,
}

#[derive(Debug)]
pub struct MoveClips {
    pub moves: Vec<ClipMove>,
    pub unlinked: bool,
    prev_delta: Option<TimelineDelta>,
}

impl MoveClips {
    pub fn new(moves: Vec<ClipMove>, unlinked: bool) -> Self {
        Self {
            moves,
            unlinked,
            prev_delta: None,
        }
    }
}

impl Command for MoveClips {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        if self.moves.is_empty() {
            return Ok(());
        }
        let backup = project.timeline.clone();

        // Build complete map of ClipId -> (target_track, new_start)
        let mut plan: HashMap<ClipId, (TrackId, Time)> = HashMap::new();
        let mut delta_by_link: HashMap<LinkId, Time> = HashMap::new();
        let mut primary_delta = Time::ZERO;
        if let Some(first) = self.moves.first() {
            let (_, c) = project
                .timeline
                .find_clip(first.clip_id)
                .ok_or(EditError::ClipNotFound(first.clip_id))?;
            primary_delta = first.new_start - c.timeline_start;
        }

        for mv in &self.moves {
            let (src_trk, src_clip) = project
                .timeline
                .find_clip(mv.clip_id)
                .ok_or(EditError::ClipNotFound(mv.clip_id))?;
            let dst_trk = project
                .timeline
                .find_track(mv.new_track)
                .ok_or(EditError::TrackNotFound(mv.new_track))?;
            if src_trk.kind != dst_trk.kind {
                return Err(EditError::IncompatibleTrackKind);
            }
            if src_trk.locked {
                return Err(EditError::TrackLocked(src_trk.id));
            }
            if dst_trk.locked {
                return Err(EditError::TrackLocked(dst_trk.id));
            }
            if let Some(link) = src_clip.link {
                delta_by_link
                    .entry(link)
                    .or_insert(mv.new_start - src_clip.timeline_start);
            }
            plan.insert(mv.clip_id, (mv.new_track, mv.new_start));
        }

        if !self.unlinked {
            let explicit_ids: Vec<ClipId> = self.moves.iter().map(|m| m.clip_id).collect();
            for sibling_id in expand_linked(&project.timeline, &explicit_ids, false)? {
                if let std::collections::hash_map::Entry::Vacant(entry) = plan.entry(sibling_id) {
                    let (trk, clip) = project
                        .timeline
                        .find_clip(sibling_id)
                        .ok_or(EditError::ClipNotFound(sibling_id))?;
                    if trk.locked {
                        return Err(EditError::TrackLocked(trk.id));
                    }
                    let delta = clip
                        .link
                        .and_then(|l| delta_by_link.get(&l).copied())
                        .unwrap_or(primary_delta);
                    let new_start = clip.timeline_start + delta;
                    entry.insert((trk.id, new_start));
                }
            }
        }

        let mut moved_clips: Vec<(TrackId, Clip)> = Vec::new();
        let mut moved_transitions: Vec<(TrackId, Transition)> = Vec::new();
        for trk in project.timeline.all_tracks_mut() {
            let src_track = trk.id;
            let mut i = 0;
            while i < trk.clips.len() {
                if let Some(&(dst_track, new_start)) = plan.get(&trk.clips[i].id) {
                    let mut c = trk.clips.remove(i);
                    c.timeline_start = new_start;
                    moved_clips.push((dst_track, c));
                } else {
                    i += 1;
                }
            }
            // Carry internal transitions along when both clips move together to another track.
            let mut ti = 0;
            while ti < trk.transitions.len() {
                let tr = &trk.transitions[ti];
                if let (Some(&(dst_l, _)), Some(&(dst_r, _))) =
                    (plan.get(&tr.left), plan.get(&tr.right))
                    && dst_l == dst_r
                    && dst_l != src_track
                {
                    let moved_tr = trk.transitions.remove(ti);
                    moved_transitions.push((dst_l, moved_tr));
                } else {
                    ti += 1;
                }
            }
        }

        for (dst_track, c) in moved_clips {
            let trk = project
                .timeline
                .find_track_mut(dst_track)
                .ok_or(EditError::TrackNotFound(dst_track))?;
            trk.clips.push(c);
        }
        for (dst_track, tr) in moved_transitions {
            let trk = project
                .timeline
                .find_track_mut(dst_track)
                .ok_or(EditError::TrackNotFound(dst_track))?;
            trk.transitions.push(tr);
        }

        for trk in project.timeline.all_tracks_mut() {
            trk.sort_clips();
            prune_invalid_transitions_on_track(trk, &project.media);
        }

        if let Err(e) = project.timeline.validate(&project.media) {
            project.timeline = backup;
            return Err(e.into());
        }
        self.prev_delta = Some(TimelineDelta::from_diff(backup, &project.timeline));
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(delta) = self.prev_delta.take() {
            delta.restore(&mut project.timeline);
        }
    }

    fn label(&self) -> &str {
        "Move Clips"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// TrimClip
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TrimEdge {
    Left,
    Right,
}

#[derive(Debug)]
pub struct TrimClip {
    pub clip_id: ClipId,
    pub edge: TrimEdge,
    pub delta: Time,
    pub unlinked: bool,
    prev_delta: Option<TimelineDelta>,
}

impl TrimClip {
    pub fn new(clip_id: ClipId, edge: TrimEdge, delta: Time, unlinked: bool) -> Self {
        Self {
            clip_id,
            edge,
            delta,
            unlinked,
            prev_delta: None,
        }
    }
}

impl Command for TrimClip {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        let targets: BTreeSet<ClipId> =
            expand_linked(&project.timeline, &[self.clip_id], self.unlinked)?
                .into_iter()
                .collect();
        for trk in project.timeline.all_tracks() {
            if trk.locked && trk.clips.iter().any(|c| targets.contains(&c.id)) {
                return Err(EditError::TrackLocked(trk.id));
            }
        }
        let backup = project.timeline.clone();

        for trk in project.timeline.all_tracks_mut() {
            let mut touched = false;
            for c in &mut trk.clips {
                if targets.contains(&c.id) {
                    touched = true;
                    match self.edge {
                        TrimEdge::Left => {
                            c.timeline_start += self.delta;
                            c.source_in += self.delta.scale(c.speed);
                            c.duration -= self.delta;
                        }
                        TrimEdge::Right => {
                            c.duration += self.delta;
                        }
                    }
                }
            }
            if touched {
                prune_invalid_transitions_on_track(trk, &project.media);
            }
        }

        if let Err(e) = project.timeline.validate(&project.media) {
            project.timeline = backup;
            return Err(e.into());
        }
        self.prev_delta = Some(TimelineDelta::from_diff(backup, &project.timeline));
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(delta) = self.prev_delta.take() {
            delta.restore(&mut project.timeline);
        }
    }

    fn label(&self) -> &str {
        "Trim Clip"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// SplitAt
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct SplitAt {
    pub clip_id: ClipId,
    pub at: Time,
    pub unlinked: bool,
    prev_delta: Option<TimelineDelta>,
    after_delta: Option<TimelineDelta>,
}

impl SplitAt {
    pub fn new(clip_id: ClipId, at: Time, unlinked: bool) -> Self {
        Self {
            clip_id,
            at,
            unlinked,
            prev_delta: None,
            after_delta: None,
        }
    }
}

impl Command for SplitAt {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        if let Some(after) = &self.after_delta {
            self.prev_delta = Some(TimelineDelta::capture_matching(&project.timeline, after));
            after.clone().restore(&mut project.timeline);
            return Ok(());
        }

        let (_, primary) = project
            .timeline
            .find_clip(self.clip_id)
            .ok_or(EditError::ClipNotFound(self.clip_id))?;
        if self.at <= primary.timeline_start || self.at >= primary.timeline_end() {
            return Err(EditError::InvalidSplitTime);
        }

        let targets = expand_linked(&project.timeline, &[self.clip_id], self.unlinked)?;
        for trk in project.timeline.all_tracks() {
            if trk.locked
                && trk.clips.iter().any(|c| {
                    targets.contains(&c.id)
                        && self.at > c.timeline_start
                        && self.at < c.timeline_end()
                })
            {
                return Err(EditError::TrackLocked(trk.id));
            }
        }
        let backup = project.timeline.clone();
        let splittable_count = project
            .timeline
            .all_tracks()
            .flat_map(|t| t.clips.iter())
            .filter(|c| {
                targets.contains(&c.id) && self.at > c.timeline_start && self.at < c.timeline_end()
            })
            .count();
        let multi_split = splittable_count > 1;
        let left_link = multi_split.then(LinkId::new);
        let right_link = multi_split.then(LinkId::new);

        let mut marker_migrations: Vec<(ClipId, Time, ClipId)> = Vec::new();
        for target_id in targets {
            for trk in project.timeline.all_tracks_mut() {
                if let Some(idx) = trk.clips.iter().position(|c| c.id == target_id) {
                    let clip = &trk.clips[idx];
                    if self.at <= clip.timeline_start || self.at >= clip.timeline_end() {
                        continue;
                    }
                    let orig_id = clip.id;
                    let left_dur = self.at - clip.timeline_start;
                    let right_dur = clip.timeline_end() - self.at;
                    let right_source_in = clip.timeline_to_source(self.at);

                    let mut left = clip.clone();
                    left.duration = left_dur;
                    if multi_split {
                        left.link = left_link;
                    }

                    let mut right = clip.clone();
                    right.id = ClipId::new();
                    right.timeline_start = self.at;
                    right.source_in = right_source_in;
                    right.duration = right_dur;
                    right.link = if multi_split { right_link } else { None };

                    let right_id = right.id;
                    trk.clips[idx] = left;
                    trk.clips.insert(idx + 1, right);
                    marker_migrations.push((orig_id, right_source_in, right_id));

                    // Any transition whose left was the original clip now connects from the right half.
                    for tr in &mut trk.transitions {
                        if tr.left == orig_id {
                            tr.left = right_id;
                        }
                    }
                    prune_invalid_transitions_on_track(trk, &project.media);
                    break;
                }
            }
        }
        // Migrate clip-attached markers that fall into the right half onto the new clip ID.
        for (orig_id, split_src_t, right_id) in marker_migrations {
            for m in &mut project.timeline.markers {
                if m.clip_id == Some(orig_id) && m.time >= split_src_t {
                    m.clip_id = Some(right_id);
                }
            }
        }

        if let Err(e) = project.timeline.validate(&project.media) {
            project.timeline = backup;
            return Err(e.into());
        }
        let prev_delta = TimelineDelta::from_diff(backup, &project.timeline);
        self.after_delta = Some(TimelineDelta::capture_matching(
            &project.timeline,
            &prev_delta,
        ));
        self.prev_delta = Some(prev_delta);
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(delta) = self.prev_delta.take() {
            delta.restore(&mut project.timeline);
        }
    }

    fn label(&self) -> &str {
        "Split Clip"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// AddTransition / RemoveTransition / SetTransitionDuration
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct AddTransition {
    pub track_id: TrackId,
    pub left: ClipId,
    pub right: ClipId,
    pub kind: TransitionKind,
    pub duration: Time,
    prev_delta: Option<TimelineDelta>,
    pub created_id: Option<TransitionId>,
}

impl AddTransition {
    pub fn new(
        track_id: TrackId,
        left: ClipId,
        right: ClipId,
        kind: TransitionKind,
        duration: Time,
    ) -> Self {
        Self {
            track_id,
            left,
            right,
            kind,
            duration,
            prev_delta: None,
            created_id: None,
        }
    }
}

impl Command for AddTransition {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        ensure_unlocked(&project.timeline, self.track_id)?;
        let backup = project.timeline.clone();

        let trk = project
            .timeline
            .find_track_mut(self.track_id)
            .ok_or(EditError::TrackNotFound(self.track_id))?;
        let left_idx = trk
            .clips
            .iter()
            .position(|c| c.id == self.left)
            .ok_or(EditError::ClipNotFound(self.left))?;
        let max_dur = trk
            .max_transition_duration(left_idx, &project.media)
            .ok_or(EditError::InsufficientHandles)?;
        if trk.clips.get(left_idx + 1).map(|c| c.id) != Some(self.right) {
            return Err(EditError::Validation(
                ValidationError::TransitionNotAdjacent(TransitionId::new()),
            ));
        }

        let clamped = self.duration.min(max_dur);
        if clamped.0 <= 0 {
            return Err(EditError::InsufficientHandles);
        }

        // Replace existing transition on the same junction if any.
        trk.transitions
            .retain(|t| !(t.left == self.left && t.right == self.right));

        let mut tr = Transition::new(self.left, self.right, clamped);
        tr.kind = self.kind;
        if let Some(id) = self.created_id {
            tr.id = id;
        } else {
            self.created_id = Some(tr.id);
        }
        trk.transitions.push(tr);

        if let Err(e) = project.timeline.validate(&project.media) {
            project.timeline = backup;
            return Err(e.into());
        }
        self.prev_delta = Some(TimelineDelta::from_diff(backup, &project.timeline));
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(delta) = self.prev_delta.take() {
            delta.restore(&mut project.timeline);
        }
    }

    fn label(&self) -> &str {
        "Add Transition"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

#[derive(Debug)]
pub struct RemoveTransition {
    pub track_id: TrackId,
    pub transition_id: TransitionId,
    prev_delta: Option<TimelineDelta>,
}

impl RemoveTransition {
    pub fn new(track_id: TrackId, transition_id: TransitionId) -> Self {
        Self {
            track_id,
            transition_id,
            prev_delta: None,
        }
    }
}

impl Command for RemoveTransition {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        ensure_unlocked(&project.timeline, self.track_id)?;
        let backup = project.timeline.clone();
        let trk = project
            .timeline
            .find_track_mut(self.track_id)
            .ok_or(EditError::TrackNotFound(self.track_id))?;
        let before = trk.transitions.len();
        trk.transitions.retain(|t| t.id != self.transition_id);
        if trk.transitions.len() == before {
            return Err(EditError::TransitionNotFound(self.transition_id));
        }
        self.prev_delta = Some(TimelineDelta::from_diff(backup, &project.timeline));
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(delta) = self.prev_delta.take() {
            delta.restore(&mut project.timeline);
        }
    }

    fn label(&self) -> &str {
        "Remove Transition"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

#[derive(Debug)]
pub struct SetTransitionDuration {
    pub track_id: TrackId,
    pub transition_id: TransitionId,
    pub duration: Time,
    pub merge_key: Option<u64>,
    prev_duration: Option<Time>,
}

impl SetTransitionDuration {
    pub fn new(
        track_id: TrackId,
        transition_id: TransitionId,
        duration: Time,
        merge_key: Option<u64>,
    ) -> Self {
        Self {
            track_id,
            transition_id,
            duration,
            merge_key,
            prev_duration: None,
        }
    }
}

impl Command for SetTransitionDuration {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        ensure_unlocked(&project.timeline, self.track_id)?;
        let backup = project.timeline.clone();
        let trk = project
            .timeline
            .find_track_mut(self.track_id)
            .ok_or(EditError::TrackNotFound(self.track_id))?;
        let tr = trk
            .transitions
            .iter_mut()
            .find(|t| t.id == self.transition_id)
            .ok_or(EditError::TransitionNotFound(self.transition_id))?;
        if self.prev_duration.is_none() {
            self.prev_duration = Some(tr.duration);
        }
        tr.duration = self.duration;
        if let Err(e) = project.timeline.validate(&project.media) {
            project.timeline = backup;
            return Err(e.into());
        }
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(prev) = self.prev_duration
            && let Some(trk) = project.timeline.find_track_mut(self.track_id)
            && let Some(tr) = trk
                .transitions
                .iter_mut()
                .find(|t| t.id == self.transition_id)
        {
            tr.duration = prev;
        }
    }

    fn label(&self) -> &str {
        "Set Transition Duration"
    }

    fn try_merge(&mut self, next: &mut dyn Command) -> bool {
        let Some(k) = self.merge_key else {
            return false;
        };
        if let Some(other) = next.as_any_mut().downcast_mut::<Self>()
            && other.merge_key == Some(k)
            && other.transition_id == self.transition_id
        {
            self.duration = other.duration;
            return true;
        }
        false
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// SetClipProps
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ClipPropsSnapshot {
    pub transform: Transform,
    pub opacity: f32,
    pub audio: ClipAudio,
    pub color_adjust: (f32, f32, f32),
}

#[derive(Debug)]
pub struct SetClipProps {
    pub clip_id: ClipId,
    pub props: ClipPropsSnapshot,
    pub merge_key: Option<u64>,
    prev_props: Option<ClipPropsSnapshot>,
    prev_effects: Option<Vec<crate::clip::EffectInstance>>,
    applied_effects: Option<Vec<crate::clip::EffectInstance>>,
}

impl SetClipProps {
    pub fn new(clip_id: ClipId, props: ClipPropsSnapshot, merge_key: Option<u64>) -> Self {
        Self {
            clip_id,
            props,
            merge_key,
            prev_props: None,
            prev_effects: None,
            applied_effects: None,
        }
    }
}

impl Command for SetClipProps {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        for trk in project.timeline.all_tracks_mut() {
            let locked = trk.locked;
            let trk_id = trk.id;
            if let Some(c) = trk.find_clip_mut(self.clip_id) {
                if locked {
                    return Err(EditError::TrackLocked(trk_id));
                }
                if self.prev_props.is_none() {
                    self.prev_props = Some(ClipPropsSnapshot {
                        transform: c.transform,
                        opacity: c.opacity,
                        audio: c.audio,
                        color_adjust: c.color_adjust(),
                    });
                    self.prev_effects = Some(c.effects.clone());
                }
                let sanitize = |v: f32, fallback: f32| if v.is_finite() { v } else { fallback };
                let mut tr = self.props.transform;
                tr.x = sanitize(tr.x, c.transform.x);
                tr.y = sanitize(tr.y, c.transform.y);
                tr.scale_x = sanitize(tr.scale_x, c.transform.scale_x);
                tr.scale_y = sanitize(tr.scale_y, c.transform.scale_y);
                tr.rotation_deg = sanitize(tr.rotation_deg, c.transform.rotation_deg);
                c.transform = tr;
                c.opacity = sanitize(self.props.opacity, c.opacity).clamp(0.0, 1.0);
                let mut aud = self.props.audio;
                aud.gain_db = sanitize(aud.gain_db, c.audio.gain_db).clamp(-96.0, 24.0);
                aud.pan = sanitize(aud.pan, c.audio.pan).clamp(-1.0, 1.0);
                c.audio = aud;
                if let Some(cached) = &self.applied_effects {
                    c.effects = cached.clone();
                } else {
                    let (b, con, sat) = self.props.color_adjust;
                    let cur = c.color_adjust();
                    c.set_color_adjust(
                        sanitize(b, cur.0),
                        sanitize(con, cur.1),
                        sanitize(sat, cur.2),
                    );
                    self.applied_effects = Some(c.effects.clone());
                }
                return Ok(());
            }
        }
        Err(EditError::ClipNotFound(self.clip_id))
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(prev) = &self.prev_props {
            for trk in project.timeline.all_tracks_mut() {
                if let Some(c) = trk.find_clip_mut(self.clip_id) {
                    c.transform = prev.transform;
                    c.opacity = prev.opacity;
                    c.audio = prev.audio;
                    if let Some(effects) = &self.prev_effects {
                        c.effects = effects.clone();
                    }
                    return;
                }
            }
        }
    }

    fn label(&self) -> &str {
        "Edit Clip Properties"
    }

    fn is_clip_props_only(&self) -> bool {
        true
    }

    fn try_merge(&mut self, next: &mut dyn Command) -> bool {
        let Some(k) = self.merge_key else {
            return false;
        };
        if let Some(other) = next.as_any_mut().downcast_mut::<Self>()
            && other.merge_key == Some(k)
            && other.clip_id == self.clip_id
        {
            self.props = other.props.clone();
            self.applied_effects = other.applied_effects.clone();
            return true;
        }
        false
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// AddTrack / RemoveTrack / SetTrackFlags
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct AddTrack {
    pub kind: TrackKind,
    pub name: String,
    pub created_id: Option<TrackId>,
}

impl AddTrack {
    pub fn new(kind: TrackKind, name: impl Into<String>) -> Self {
        Self {
            kind,
            name: name.into(),
            created_id: None,
        }
    }
}

impl Command for AddTrack {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        let mut trk = Track::new(self.name.clone(), self.kind);
        if let Some(id) = self.created_id {
            trk.id = id;
        } else {
            self.created_id = Some(trk.id);
        }
        match self.kind {
            TrackKind::Video => project.timeline.video_tracks.push(trk),
            TrackKind::Audio => project.timeline.audio_tracks.push(trk),
        }
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(id) = self.created_id {
            project.timeline.video_tracks.retain(|t| t.id != id);
            project.timeline.audio_tracks.retain(|t| t.id != id);
        }
    }

    fn label(&self) -> &str {
        "Add Track"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

#[derive(Debug)]
pub struct RemoveTrack {
    pub track_id: TrackId,
    removed: Option<(TrackKind, usize, Track)>,
    removed_markers: Vec<(usize, Marker)>,
}

impl RemoveTrack {
    pub fn new(track_id: TrackId) -> Self {
        Self {
            track_id,
            removed: None,
            removed_markers: Vec::new(),
        }
    }
}

impl Command for RemoveTrack {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        let removed_entry = if let Some(idx) = project
            .timeline
            .video_tracks
            .iter()
            .position(|t| t.id == self.track_id)
        {
            if project.timeline.video_tracks[idx].locked {
                return Err(EditError::TrackLocked(self.track_id));
            }
            if project.timeline.video_tracks.len() <= 1 {
                return Err(EditError::CannotRemoveLastTrack);
            }
            let trk = project.timeline.video_tracks.remove(idx);
            (TrackKind::Video, idx, trk)
        } else if let Some(idx) = project
            .timeline
            .audio_tracks
            .iter()
            .position(|t| t.id == self.track_id)
        {
            if project.timeline.audio_tracks[idx].locked {
                return Err(EditError::TrackLocked(self.track_id));
            }
            if project.timeline.audio_tracks.len() <= 1 {
                return Err(EditError::CannotRemoveLastTrack);
            }
            let trk = project.timeline.audio_tracks.remove(idx);
            (TrackKind::Audio, idx, trk)
        } else {
            return Err(EditError::TrackNotFound(self.track_id));
        };

        let removed_clip_ids: BTreeSet<ClipId> =
            removed_entry.2.clips.iter().map(|c| c.id).collect();
        self.removed_markers = project
            .timeline
            .markers
            .iter()
            .enumerate()
            .filter(|(_, m)| m.clip_id.is_some_and(|cid| removed_clip_ids.contains(&cid)))
            .map(|(i, m)| (i, m.clone()))
            .collect();
        project.timeline.prune_orphan_clip_markers();
        self.removed = Some(removed_entry);
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some((kind, idx, trk)) = self.removed.take() {
            match kind {
                TrackKind::Video => project.timeline.video_tracks.insert(idx, trk),
                TrackKind::Audio => project.timeline.audio_tracks.insert(idx, trk),
            }
            for (orig_idx, marker) in self.removed_markers.drain(..) {
                let pos = orig_idx.min(project.timeline.markers.len());
                project.timeline.markers.insert(pos, marker);
            }
        }
    }

    fn label(&self) -> &str {
        "Remove Track"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

#[derive(Debug)]
pub struct SetTrackFlags {
    pub track_id: TrackId,
    pub muted: Option<bool>,
    pub locked: Option<bool>,
    pub solo: Option<bool>,
    prev_flags: Option<(bool, bool, bool)>,
}

impl SetTrackFlags {
    pub fn new(
        track_id: TrackId,
        muted: Option<bool>,
        locked: Option<bool>,
        solo: Option<bool>,
    ) -> Self {
        Self {
            track_id,
            muted,
            locked,
            solo,
            prev_flags: None,
        }
    }
}

impl Command for SetTrackFlags {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        let trk = project
            .timeline
            .find_track_mut(self.track_id)
            .ok_or(EditError::TrackNotFound(self.track_id))?;
        if self.prev_flags.is_none() {
            self.prev_flags = Some((trk.muted, trk.locked, trk.solo));
        }
        if let Some(m) = self.muted {
            trk.muted = m;
        }
        if let Some(l) = self.locked {
            trk.locked = l;
        }
        if let Some(s) = self.solo {
            trk.solo = s;
        }
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some((m, l, s)) = self.prev_flags
            && let Some(trk) = project.timeline.find_track_mut(self.track_id)
        {
            trk.muted = m;
            trk.locked = l;
            trk.solo = s;
        }
    }

    fn label(&self) -> &str {
        "Update Track Flags"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// LinkClips / UnlinkClips
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct LinkClips {
    pub clip_ids: Vec<ClipId>,
    link_id: LinkId,
    prev_links: Vec<(ClipId, Option<LinkId>)>,
}

impl LinkClips {
    pub fn new(clip_ids: Vec<ClipId>) -> Self {
        Self {
            clip_ids,
            link_id: LinkId::new(),
            prev_links: Vec::new(),
        }
    }
}

impl Command for LinkClips {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        self.prev_links.clear();
        for &id in &self.clip_ids {
            let (trk, _) = project
                .timeline
                .find_clip(id)
                .ok_or(EditError::ClipNotFound(id))?;
            if trk.locked {
                return Err(EditError::TrackLocked(trk.id));
            }
        }
        for trk in project.timeline.all_tracks_mut() {
            for c in &mut trk.clips {
                if self.clip_ids.contains(&c.id) {
                    self.prev_links.push((c.id, c.link));
                    c.link = Some(self.link_id);
                }
            }
        }
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        for trk in project.timeline.all_tracks_mut() {
            for c in &mut trk.clips {
                if let Some((_, old)) = self.prev_links.iter().find(|(id, _)| *id == c.id) {
                    c.link = *old;
                }
            }
        }
    }

    fn label(&self) -> &str {
        "Link Clips"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

#[derive(Debug)]
pub struct UnlinkClips {
    pub clip_ids: Vec<ClipId>,
    prev_links: Vec<(ClipId, Option<LinkId>)>,
}

impl UnlinkClips {
    pub fn new(clip_ids: Vec<ClipId>) -> Self {
        Self {
            clip_ids,
            prev_links: Vec::new(),
        }
    }
}

impl Command for UnlinkClips {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        self.prev_links.clear();
        for &id in &self.clip_ids {
            if project.timeline.find_clip(id).is_none() {
                return Err(EditError::ClipNotFound(id));
            }
        }
        let expanded: BTreeSet<ClipId> = expand_linked(&project.timeline, &self.clip_ids, false)?
            .into_iter()
            .collect();
        for trk in project.timeline.all_tracks() {
            if trk.locked && trk.clips.iter().any(|c| expanded.contains(&c.id)) {
                return Err(EditError::TrackLocked(trk.id));
            }
        }
        for trk in project.timeline.all_tracks_mut() {
            for c in &mut trk.clips {
                if expanded.contains(&c.id) {
                    self.prev_links.push((c.id, c.link));
                    c.link = None;
                }
            }
        }
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        for trk in project.timeline.all_tracks_mut() {
            for c in &mut trk.clips {
                if let Some((_, old)) = self.prev_links.iter().find(|(id, _)| *id == c.id) {
                    c.link = *old;
                }
            }
        }
    }

    fn label(&self) -> &str {
        "Unlink Clips"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// RelocateMedia
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct RelocateMedia {
    pub media_id: crate::media::MediaId,
    pub updated_asset: MediaAsset,
    prev_asset: Option<MediaAsset>,
}

impl RelocateMedia {
    pub fn new(media_id: crate::media::MediaId, mut updated_asset: MediaAsset) -> Self {
        updated_asset.id = media_id;
        Self {
            media_id,
            updated_asset,
            prev_asset: None,
        }
    }
}

impl Command for RelocateMedia {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        let Some(existing) = project.media.assets.get(&self.media_id).cloned() else {
            return Err(EditError::MediaNotFound(self.media_id));
        };
        project
            .media
            .assets
            .insert(self.media_id, self.updated_asset.clone());
        if let Err(e) = project.timeline.validate(&project.media) {
            project.media.assets.insert(self.media_id, existing);
            return Err(e.into());
        }
        if let Err(msg) = project.validate() {
            project.media.assets.insert(self.media_id, existing);
            return Err(EditError::ProjectValidation(msg));
        }
        self.prev_asset = Some(existing);
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(prev) = self.prev_asset.take() {
            project.media.assets.insert(self.media_id, prev);
        }
    }

    fn label(&self) -> &str {
        "Relocate Media"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// RippleDelete
// ---------------------------------------------------------------------------

/// Removes selected clips (and linked siblings unless `unlinked`) and closes the resulting gaps
/// on each affected track by shifting subsequent clips left while preserving A/V link sync and
/// valid transitions.
#[derive(Debug)]
pub struct RippleDelete {
    pub clip_ids: Vec<ClipId>,
    pub unlinked: bool,
    prev_delta: Option<TimelineDelta>,
}

impl RippleDelete {
    pub fn new(clip_ids: Vec<ClipId>, unlinked: bool) -> Self {
        Self {
            clip_ids,
            unlinked,
            prev_delta: None,
        }
    }
}

impl Command for RippleDelete {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        if self.clip_ids.is_empty() {
            return Ok(());
        }
        let targets: BTreeSet<ClipId> =
            expand_linked(&project.timeline, &self.clip_ids, self.unlinked)?
                .into_iter()
                .collect();
        for trk in project.timeline.all_tracks() {
            if trk.locked && trk.clips.iter().any(|c| targets.contains(&c.id)) {
                return Err(EditError::TrackLocked(trk.id));
            }
        }
        let backup = project.timeline.clone();

        // 1. Remove target clips and compute each surviving clip's initial per-track ripple shift.
        let mut shifts: HashMap<ClipId, Time> = HashMap::new();
        for trk in project.timeline.all_tracks_mut() {
            let mut removed_spans: Vec<(Time, Time)> = trk
                .clips
                .iter()
                .filter(|c| targets.contains(&c.id))
                .map(|c| (c.timeline_start, c.duration))
                .collect();
            trk.clips.retain(|c| !targets.contains(&c.id));
            removed_spans.sort_by_key(|(start, _)| *start);
            for c in &trk.clips {
                let mut s = Time::ZERO;
                for &(rem_start, rem_dur) in &removed_spans {
                    if c.timeline_start >= rem_start {
                        s += rem_dur;
                    }
                }
                shifts.insert(c.id, s);
            }
        }

        // 2. When linked editing is active, propagate shifts across surviving LinkId groups so
        //    asymmetric deletions (e.g. silent video or trimmed audio) never desync downstream A/V.
        let mut link_groups: HashMap<LinkId, Vec<(TrackId, ClipId)>> = HashMap::new();
        if !self.unlinked {
            for trk in project.timeline.all_tracks() {
                for c in &trk.clips {
                    if let Some(lid) = c.link {
                        link_groups.entry(lid).or_default().push((trk.id, c.id));
                    }
                }
            }
            for members in link_groups.values() {
                let max_s = members
                    .iter()
                    .filter_map(|(_, cid)| shifts.get(cid).copied())
                    .max()
                    .unwrap_or(Time::ZERO);
                if max_s > Time::ZERO {
                    for &(trk_id, cid) in members {
                        if project
                            .timeline
                            .find_track(trk_id)
                            .is_some_and(|t| t.locked)
                        {
                            project.timeline = backup;
                            return Err(EditError::TrackLocked(trk_id));
                        }
                        shifts.insert(cid, max_s);
                    }
                }
            }
        }

        // 3. Monotonic fixed-point clamp: guarantee non-negative start and zero overlap on every
        //    track while keeping every linked group strictly synchronized (`shift[v] == shift[a]`).
        let mut changed = true;
        while changed {
            changed = false;
            for trk in project.timeline.all_tracks() {
                let mut prev_new_end = Time::ZERO;
                for c in &trk.clips {
                    let cur = shifts.get(&c.id).copied().unwrap_or(Time::ZERO);
                    let max_allowed = Time((c.timeline_start - prev_new_end).0.max(0));
                    let clamped = Time(cur.0.min(max_allowed.0));
                    if clamped != cur {
                        shifts.insert(c.id, clamped);
                        changed = true;
                    }
                    prev_new_end = (c.timeline_start - clamped) + c.duration;
                }
            }
            if !self.unlinked {
                for members in link_groups.values() {
                    let min_s = members
                        .iter()
                        .filter_map(|(_, cid)| shifts.get(cid).copied())
                        .min()
                        .unwrap_or(Time::ZERO);
                    for &(_, cid) in members {
                        if let Some(s) = shifts.get_mut(&cid)
                            && *s > min_s
                        {
                            *s = min_s;
                            changed = true;
                        }
                    }
                }
            }
        }

        // 4. Commit computed shifts and prune invalidated transitions/markers.
        for trk in project.timeline.all_tracks_mut() {
            for c in &mut trk.clips {
                if let Some(&s) = shifts.get(&c.id)
                    && s > Time::ZERO
                {
                    c.timeline_start -= s;
                }
            }
            trk.sort_clips();
            prune_invalid_transitions_on_track(trk, &project.media);
        }
        project.timeline.prune_orphan_clip_markers();

        if let Err(e) = project.timeline.validate(&project.media) {
            project.timeline = backup;
            return Err(e.into());
        }
        self.prev_delta = Some(TimelineDelta::from_diff(backup, &project.timeline));
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(delta) = self.prev_delta.take() {
            delta.restore(&mut project.timeline);
        }
    }

    fn label(&self) -> &str {
        "Ripple Delete"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// RippleTrim
// ---------------------------------------------------------------------------

/// Trims a clip's left or right edge and ripples all subsequent clips on affected tracks
/// so no gap or overlap is created.
#[derive(Debug)]
pub struct RippleTrim {
    pub clip_id: ClipId,
    pub edge: TrimEdge,
    pub delta: Time,
    pub unlinked: bool,
    prev_delta: Option<TimelineDelta>,
}

impl RippleTrim {
    pub fn new(clip_id: ClipId, edge: TrimEdge, delta: Time, unlinked: bool) -> Self {
        Self {
            clip_id,
            edge,
            delta,
            unlinked,
            prev_delta: None,
        }
    }
}

impl Command for RippleTrim {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        if self.delta == Time::ZERO {
            return Ok(());
        }
        let targets: BTreeSet<ClipId> =
            expand_linked(&project.timeline, &[self.clip_id], self.unlinked)?
                .into_iter()
                .collect();
        for trk in project.timeline.all_tracks() {
            if trk.locked && trk.clips.iter().any(|c| targets.contains(&c.id)) {
                return Err(EditError::TrackLocked(trk.id));
            }
        }
        let backup = project.timeline.clone();
        let shift_per_target = match self.edge {
            TrimEdge::Right => self.delta,
            TrimEdge::Left => -self.delta,
        };

        // 1. Apply the edge trim directly to each target clip and compute initial per-clip
        //    downstream ripple shifts on the tracks containing those targets.
        let mut shifts: HashMap<ClipId, Time> = HashMap::new();
        for trk in project.timeline.all_tracks_mut() {
            let mut cumulative = Time::ZERO;
            for c in &mut trk.clips {
                if targets.contains(&c.id) {
                    if cumulative != Time::ZERO {
                        shifts.insert(c.id, cumulative);
                    }
                    match self.edge {
                        TrimEdge::Right => {
                            c.duration += self.delta;
                        }
                        TrimEdge::Left => {
                            let speed = c.speed;
                            c.source_in += self.delta.scale(speed);
                            c.duration -= self.delta;
                        }
                    }
                    cumulative += shift_per_target;
                } else if cumulative != Time::ZERO {
                    shifts.insert(c.id, cumulative);
                }
            }
        }

        // 2. Collect surviving LinkId groups so linked downstream A/V clips stay synchronized.
        let mut link_groups: HashMap<LinkId, Vec<(TrackId, ClipId)>> = HashMap::new();
        if !self.unlinked {
            for trk in project.timeline.all_tracks() {
                for c in &trk.clips {
                    if let Some(lid) = c.link {
                        link_groups.entry(lid).or_default().push((trk.id, c.id));
                    }
                }
            }
        }

        // 3. Propagate shifts across LinkId groups & resolve overlaps/locks via monotonic
        //    fixed-point iteration for both pull-left (< 0) and push-right (> 0) trims.
        if shift_per_target < Time::ZERO {
            // Pull-left: propagate largest-magnitude negative shift across linked groups first.
            if !self.unlinked {
                for members in link_groups.values() {
                    let min_s = members
                        .iter()
                        .filter_map(|(_, cid)| shifts.get(cid).copied())
                        .min()
                        .unwrap_or(Time::ZERO);
                    if min_s < Time::ZERO {
                        for &(trk_id, cid) in members {
                            if project
                                .timeline
                                .find_track(trk_id)
                                .is_some_and(|t| t.locked)
                            {
                                project.timeline = backup;
                                return Err(EditError::TrackLocked(trk_id));
                            }
                            shifts.insert(cid, min_s);
                        }
                    }
                }
            }

            // Monotonic clamp toward 0 so no clip becomes negative or overlaps its predecessor,
            // while keeping every linked group on the exact same shift.
            let mut changed = true;
            while changed {
                changed = false;
                for trk in project.timeline.all_tracks() {
                    let mut prev_new_end = Time::ZERO;
                    for c in &trk.clips {
                        let cur = shifts.get(&c.id).copied().unwrap_or(Time::ZERO);
                        let min_start = prev_new_end;
                        let candidate = c.timeline_start + cur;
                        let clamped = if candidate < min_start {
                            Time((min_start - c.timeline_start).0.min(0))
                        } else {
                            cur
                        };
                        if clamped != cur {
                            shifts.insert(c.id, clamped);
                            changed = true;
                        }
                        prev_new_end = (c.timeline_start + clamped) + c.duration;
                    }
                }
                if !self.unlinked {
                    for members in link_groups.values() {
                        let least_neg = members
                            .iter()
                            .filter_map(|(_, cid)| shifts.get(cid).copied())
                            .max()
                            .unwrap_or(Time::ZERO);
                        for &(_, cid) in members {
                            let cur = shifts.get(&cid).copied().unwrap_or(Time::ZERO);
                            if cur < least_neg {
                                shifts.insert(cid, least_neg);
                                changed = true;
                            }
                        }
                    }
                }
            }
        } else {
            // Push-right: monotonically propagate positive shifts through LinkId groups and
            // downstream track collisions until no overlaps remain.
            let mut changed = true;
            while changed {
                changed = false;
                if !self.unlinked {
                    for members in link_groups.values() {
                        let max_s = members
                            .iter()
                            .filter_map(|(_, cid)| shifts.get(cid).copied())
                            .max()
                            .unwrap_or(Time::ZERO);
                        if max_s > Time::ZERO {
                            for &(trk_id, cid) in members {
                                let cur = shifts.get(&cid).copied().unwrap_or(Time::ZERO);
                                if cur < max_s {
                                    if project
                                        .timeline
                                        .find_track(trk_id)
                                        .is_some_and(|t| t.locked)
                                    {
                                        project.timeline = backup;
                                        return Err(EditError::TrackLocked(trk_id));
                                    }
                                    shifts.insert(cid, max_s);
                                    changed = true;
                                }
                            }
                        }
                    }
                }
                let mut locked_track: Option<TrackId> = None;
                for trk in project.timeline.all_tracks() {
                    let mut prev_new_end = Time::ZERO;
                    for c in &trk.clips {
                        let mut cur = shifts.get(&c.id).copied().unwrap_or(Time::ZERO);
                        let new_start = c.timeline_start + cur;
                        if new_start < prev_new_end {
                            if trk.locked {
                                locked_track = Some(trk.id);
                                break;
                            }
                            cur = prev_new_end - c.timeline_start;
                            shifts.insert(c.id, cur);
                            changed = true;
                        }
                        prev_new_end = (c.timeline_start + cur) + c.duration;
                    }
                    if locked_track.is_some() {
                        break;
                    }
                }
                if let Some(tid) = locked_track {
                    project.timeline = backup;
                    return Err(EditError::TrackLocked(tid));
                }
            }
        }

        // 4. Commit computed shifts and prune invalidated transitions.
        for trk in project.timeline.all_tracks_mut() {
            let mut track_touched = trk.clips.iter().any(|c| targets.contains(&c.id));
            for c in &mut trk.clips {
                if let Some(&s) = shifts.get(&c.id)
                    && s != Time::ZERO
                {
                    c.timeline_start += s;
                    track_touched = true;
                }
            }
            if track_touched {
                trk.sort_clips();
                prune_invalid_transitions_on_track(trk, &project.media);
            }
        }

        if let Err(e) = project.timeline.validate(&project.media) {
            project.timeline = backup;
            return Err(e.into());
        }
        self.prev_delta = Some(TimelineDelta::from_diff(backup, &project.timeline));
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(delta) = self.prev_delta.take() {
            delta.restore(&mut project.timeline);
        }
    }

    fn label(&self) -> &str {
        "Ripple Trim"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// RollingEdit
// ---------------------------------------------------------------------------

/// Moves the edit point between two adjacent touching clips `(left, right)` by `delta`,
/// keeping the combined duration unchanged. Also rolls matching linked junctions unless `unlinked`.
#[derive(Debug)]
pub struct RollingEdit {
    pub track_id: TrackId,
    pub left_clip_id: ClipId,
    pub right_clip_id: ClipId,
    pub delta: Time,
    pub unlinked: bool,
    prev_delta: Option<TimelineDelta>,
}

impl RollingEdit {
    pub fn new(
        track_id: TrackId,
        left_clip_id: ClipId,
        right_clip_id: ClipId,
        delta: Time,
        unlinked: bool,
    ) -> Self {
        Self {
            track_id,
            left_clip_id,
            right_clip_id,
            delta,
            unlinked,
            prev_delta: None,
        }
    }
}

impl Command for RollingEdit {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        if self.delta == Time::ZERO {
            return Ok(());
        }
        ensure_unlocked(&project.timeline, self.track_id)?;

        // Collect (track_id, left_id, right_id) pairs to roll.
        let mut pairs: Vec<(TrackId, ClipId, ClipId)> = Vec::new();
        let (junction_time, left_link, right_link) = {
            let trk = project
                .timeline
                .find_track(self.track_id)
                .ok_or(EditError::TrackNotFound(self.track_id))?;
            let li = trk
                .clips
                .iter()
                .position(|c| c.id == self.left_clip_id)
                .ok_or(EditError::ClipNotFound(self.left_clip_id))?;
            let right = trk
                .clips
                .get(li + 1)
                .filter(|c| c.id == self.right_clip_id)
                .ok_or(EditError::InvalidEdit(
                    "rolling edit requires two adjacent clips",
                ))?;
            let left = &trk.clips[li];
            if left.timeline_end() != right.timeline_start {
                return Err(EditError::InvalidEdit(
                    "rolling edit requires touching clips",
                ));
            }
            (left.timeline_end(), left.link, right.link)
        };
        pairs.push((self.track_id, self.left_clip_id, self.right_clip_id));

        if !self.unlinked {
            for trk in project.timeline.all_tracks() {
                if trk.id == self.track_id {
                    continue;
                }
                for w in trk.clips.windows(2) {
                    let (l, r) = (&w[0], &w[1]);
                    if l.timeline_end() == junction_time
                        && r.timeline_start == junction_time
                        && ((left_link.is_some() && l.link == left_link)
                            || (right_link.is_some() && r.link == right_link))
                    {
                        if trk.locked {
                            return Err(EditError::TrackLocked(trk.id));
                        }
                        pairs.push((trk.id, l.id, r.id));
                    }
                }
            }
        }

        let backup = project.timeline.clone();
        for (tid, lid, rid) in pairs {
            if let Some(trk) = project.timeline.find_track_mut(tid) {
                if let Some(li) = trk.clips.iter().position(|c| c.id == lid)
                    && trk.clips.get(li + 1).is_some_and(|c| c.id == rid)
                {
                    trk.clips[li].duration += self.delta;
                    let r_speed = trk.clips[li + 1].speed;
                    trk.clips[li + 1].timeline_start += self.delta;
                    trk.clips[li + 1].source_in += self.delta.scale(r_speed);
                    trk.clips[li + 1].duration -= self.delta;
                }
                prune_invalid_transitions_on_track(trk, &project.media);
            }
        }

        if let Err(e) = project.timeline.validate(&project.media) {
            project.timeline = backup;
            return Err(e.into());
        }
        self.prev_delta = Some(TimelineDelta::from_diff(backup, &project.timeline));
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(delta) = self.prev_delta.take() {
            delta.restore(&mut project.timeline);
        }
    }

    fn label(&self) -> &str {
        "Rolling Edit"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// SlipClip
// ---------------------------------------------------------------------------

/// Shifts a clip's `source_in` by `delta` (scaled by clip speed) without moving its
/// `timeline_start` or changing `duration`.
#[derive(Debug)]
pub struct SlipClip {
    pub clip_id: ClipId,
    pub delta: Time,
    pub unlinked: bool,
    prev_delta: Option<TimelineDelta>,
}

impl SlipClip {
    pub fn new(clip_id: ClipId, delta: Time, unlinked: bool) -> Self {
        Self {
            clip_id,
            delta,
            unlinked,
            prev_delta: None,
        }
    }
}

impl Command for SlipClip {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        if self.delta == Time::ZERO {
            return Ok(());
        }
        let targets: BTreeSet<ClipId> =
            expand_linked(&project.timeline, &[self.clip_id], self.unlinked)?
                .into_iter()
                .collect();
        for trk in project.timeline.all_tracks() {
            if trk.locked && trk.clips.iter().any(|c| targets.contains(&c.id)) {
                return Err(EditError::TrackLocked(trk.id));
            }
        }
        let backup = project.timeline.clone();
        for trk in project.timeline.all_tracks_mut() {
            let mut touched = false;
            for c in &mut trk.clips {
                if targets.contains(&c.id) {
                    touched = true;
                    c.source_in += self.delta.scale(c.speed);
                }
            }
            if touched {
                prune_invalid_transitions_on_track(trk, &project.media);
            }
        }
        if let Err(e) = project.timeline.validate(&project.media) {
            project.timeline = backup;
            return Err(e.into());
        }
        self.prev_delta = Some(TimelineDelta::from_diff(backup, &project.timeline));
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(delta) = self.prev_delta.take() {
            delta.restore(&mut project.timeline);
        }
    }

    fn label(&self) -> &str {
        "Slip Clip"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// SlideClip
// ---------------------------------------------------------------------------

/// Slides a clip along its track by `delta` while compensating immediately touching left/right
/// neighbor edges so overall timeline length stays constant.
#[derive(Debug)]
pub struct SlideClip {
    pub clip_id: ClipId,
    pub delta: Time,
    pub unlinked: bool,
    prev_delta: Option<TimelineDelta>,
}

impl SlideClip {
    pub fn new(clip_id: ClipId, delta: Time, unlinked: bool) -> Self {
        Self {
            clip_id,
            delta,
            unlinked,
            prev_delta: None,
        }
    }
}

impl Command for SlideClip {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        if self.delta == Time::ZERO {
            return Ok(());
        }
        let targets: BTreeSet<ClipId> =
            expand_linked(&project.timeline, &[self.clip_id], self.unlinked)?
                .into_iter()
                .collect();
        for trk in project.timeline.all_tracks() {
            if trk.locked && trk.clips.iter().any(|c| targets.contains(&c.id)) {
                return Err(EditError::TrackLocked(trk.id));
            }
        }
        let backup = project.timeline.clone();
        for trk in project.timeline.all_tracks_mut() {
            let indices: Vec<usize> = trk
                .clips
                .iter()
                .enumerate()
                .filter_map(|(i, c)| targets.contains(&c.id).then_some(i))
                .collect();
            if indices.is_empty() {
                continue;
            }
            let old_spans: Vec<(Time, Time)> = trk
                .clips
                .iter()
                .map(|c| (c.timeline_start, c.timeline_end()))
                .collect();
            for &idx in &indices {
                let (old_start, old_end) = old_spans[idx];
                if idx > 0
                    && !targets.contains(&trk.clips[idx - 1].id)
                    && old_spans[idx - 1].1 == old_start
                {
                    trk.clips[idx - 1].duration += self.delta;
                }
                trk.clips[idx].timeline_start += self.delta;
                if idx + 1 < trk.clips.len()
                    && !targets.contains(&trk.clips[idx + 1].id)
                    && old_spans[idx + 1].0 == old_end
                {
                    let r_speed = trk.clips[idx + 1].speed;
                    trk.clips[idx + 1].timeline_start += self.delta;
                    trk.clips[idx + 1].source_in += self.delta.scale(r_speed);
                    trk.clips[idx + 1].duration -= self.delta;
                }
            }
            prune_invalid_transitions_on_track(trk, &project.media);
        }

        if let Err(e) = project.timeline.validate(&project.media) {
            project.timeline = backup;
            return Err(e.into());
        }
        self.prev_delta = Some(TimelineDelta::from_diff(backup, &project.timeline));
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(delta) = self.prev_delta.take() {
            delta.restore(&mut project.timeline);
        }
    }

    fn label(&self) -> &str {
        "Slide Clip"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// AddMarker / UpdateMarker / RemoveMarker
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct AddMarker {
    pub marker: Marker,
    applied: bool,
}

impl AddMarker {
    pub fn new(marker: Marker) -> Self {
        Self {
            marker,
            applied: false,
        }
    }
}

impl Command for AddMarker {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        if self.marker.time.0 < 0 {
            return Err(EditError::InvalidEdit(
                "marker timestamp cannot be negative",
            ));
        }
        if let Some(cid) = self.marker.clip_id {
            let (trk, _) = project
                .timeline
                .find_clip(cid)
                .ok_or(EditError::ClipNotFound(cid))?;
            if trk.locked {
                return Err(EditError::TrackLocked(trk.id));
            }
        }
        project.timeline.markers.retain(|m| m.id != self.marker.id);
        project.timeline.markers.push(self.marker.clone());
        project.timeline.markers.sort_by_key(|m| m.time);
        self.applied = true;
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if self.applied {
            project.timeline.markers.retain(|m| m.id != self.marker.id);
        }
    }

    fn label(&self) -> &str {
        "Add Marker"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

#[derive(Debug)]
pub struct UpdateMarker {
    pub marker_id: MarkerId,
    pub time: Option<Time>,
    pub label: Option<String>,
    pub color: Option<MarkerColor>,
    prev_marker: Option<Marker>,
}

impl UpdateMarker {
    pub fn new(
        marker_id: MarkerId,
        time: Option<Time>,
        label: Option<String>,
        color: Option<MarkerColor>,
    ) -> Self {
        Self {
            marker_id,
            time,
            label,
            color,
            prev_marker: None,
        }
    }
}

impl Command for UpdateMarker {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        if let Some(t) = self.time
            && t.0 < 0
        {
            return Err(EditError::InvalidEdit(
                "marker timestamp cannot be negative",
            ));
        }
        let existing_clip_id = project
            .timeline
            .find_marker(self.marker_id)
            .ok_or(EditError::MarkerNotFound(self.marker_id))?
            .clip_id;
        if let Some(cid) = existing_clip_id
            && let Some((trk, _)) = project.timeline.find_clip(cid)
            && trk.locked
        {
            return Err(EditError::TrackLocked(trk.id));
        }
        let m = project
            .timeline
            .find_marker_mut(self.marker_id)
            .ok_or(EditError::MarkerNotFound(self.marker_id))?;
        if self.prev_marker.is_none() {
            self.prev_marker = Some(m.clone());
        }
        if let Some(t) = self.time {
            m.time = t;
        }
        if let Some(lbl) = &self.label {
            m.label = lbl.clone();
        }
        if let Some(col) = self.color {
            m.color = col;
        }
        project.timeline.markers.sort_by_key(|m| m.time);
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(prev) = &self.prev_marker
            && let Some(m) = project.timeline.find_marker_mut(self.marker_id)
        {
            *m = prev.clone();
            project.timeline.markers.sort_by_key(|m| m.time);
        }
    }

    fn label(&self) -> &str {
        "Update Marker"
    }

    fn try_merge(&mut self, next: &mut dyn Command) -> bool {
        let Some(other) = next.as_any_mut().downcast_mut::<Self>() else {
            return false;
        };
        if other.marker_id != self.marker_id {
            return false;
        }
        if other.time.is_some() {
            self.time = other.time;
        }
        if other.label.is_some() {
            self.label = other.label.clone();
        }
        if other.color.is_some() {
            self.color = other.color;
        }
        true
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

#[derive(Debug)]
pub struct RemoveMarker {
    pub marker_id: MarkerId,
    removed: Option<Marker>,
}

impl RemoveMarker {
    pub fn new(marker_id: MarkerId) -> Self {
        Self {
            marker_id,
            removed: None,
        }
    }
}

impl Command for RemoveMarker {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        let Some(idx) = project
            .timeline
            .markers
            .iter()
            .position(|m| m.id == self.marker_id)
        else {
            return Err(EditError::MarkerNotFound(self.marker_id));
        };
        if let Some(cid) = project.timeline.markers[idx].clip_id
            && let Some((trk, _)) = project.timeline.find_clip(cid)
            && trk.locked
        {
            return Err(EditError::TrackLocked(trk.id));
        }
        let m = project.timeline.markers.remove(idx);
        self.removed = Some(m);
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(m) = self.removed.take() {
            project.timeline.markers.push(m);
            project.timeline.markers.sort_by_key(|x| x.time);
        }
    }

    fn label(&self) -> &str {
        "Remove Marker"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

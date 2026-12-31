use super::{
    Command, EditError, TimelineDelta, ensure_unlocked, expand_linked,
    prune_invalid_transitions_on_track,
};
use crate::clip::{Clip, ClipAudio, ClipId, LinkId, Transform};
use crate::media::{MediaAsset, MediaId};
use crate::project::Project;
use crate::time::Time;
use crate::timeline::{TrackId, TrackKind};
use crate::transition::Transition;
use std::collections::{BTreeSet, HashMap};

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

        // Deduplicate moves by clip_id (keep last entry per clip_id) before computing deltas.
        let mut deduped: Vec<ClipMove> = Vec::with_capacity(self.moves.len());
        let mut seen_ids: HashMap<ClipId, usize> = HashMap::new();
        for mv in &self.moves {
            if let Some(&idx) = seen_ids.get(&mv.clip_id) {
                deduped[idx] = mv.clone();
            } else {
                seen_ids.insert(mv.clip_id, deduped.len());
                deduped.push(mv.clone());
            }
        }

        // Build complete map of ClipId -> (target_track, new_start)
        let mut plan: HashMap<ClipId, (TrackId, Time)> = HashMap::new();
        let mut delta_by_link: HashMap<LinkId, Time> = HashMap::new();
        let mut primary_delta = Time::ZERO;
        if let Some(first) = deduped.first() {
            let (_, c) = project
                .timeline
                .find_clip(first.clip_id)
                .ok_or(EditError::ClipNotFound(first.clip_id))?;
            primary_delta = first
                .new_start
                .checked_sub(c.timeline_start)
                .ok_or(EditError::InvalidEdit("move timestamp overflow"))?;
        }

        for mv in &deduped {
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
                let mv_delta = mv
                    .new_start
                    .checked_sub(src_clip.timeline_start)
                    .ok_or(EditError::InvalidEdit("move timestamp overflow"))?;
                delta_by_link.entry(link).or_insert(mv_delta);
            }
            plan.insert(mv.clip_id, (mv.new_track, mv.new_start));
        }

        if !self.unlinked {
            let explicit_ids: Vec<ClipId> = deduped.iter().map(|m| m.clip_id).collect();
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
                    let new_start = clip
                        .timeline_start
                        .checked_add(delta)
                        .ok_or(EditError::InvalidEdit("move timestamp overflow"))?;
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

        let mut trim_overflow = false;
        for trk in project.timeline.all_tracks_mut() {
            let mut touched = false;
            for c in &mut trk.clips {
                if targets.contains(&c.id) {
                    touched = true;
                    match self.edge {
                        TrimEdge::Left => {
                            let Some(next_start) = c.timeline_start.checked_add(self.delta) else {
                                trim_overflow = true;
                                break;
                            };
                            let Some(next_in) = c.source_in.checked_add(self.delta.scale(c.speed))
                            else {
                                trim_overflow = true;
                                break;
                            };
                            let Some(next_dur) = c.duration.checked_sub(self.delta) else {
                                trim_overflow = true;
                                break;
                            };
                            c.timeline_start = next_start;
                            c.source_in = next_in;
                            c.duration = next_dur;
                            c.keyframes.shift_on_left_trim(self.delta);
                        }
                        TrimEdge::Right => {
                            let Some(next_dur) = c.duration.checked_add(self.delta) else {
                                trim_overflow = true;
                                break;
                            };
                            c.duration = next_dur;
                        }
                    }
                }
            }
            if trim_overflow {
                break;
            }
            if touched {
                prune_invalid_transitions_on_track(trk, &project.media);
            }
        }
        if trim_overflow {
            project.timeline = backup;
            return Err(EditError::InvalidEdit("trim timestamp overflow"));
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
            for (_, t) in &after.video_tracks {
                ensure_unlocked(&project.timeline, t.id)?;
            }
            for (_, t) in &after.audio_tracks {
                ensure_unlocked(&project.timeline, t.id)?;
            }
            let backup = project.timeline.clone();
            let prev_delta = TimelineDelta::capture_matching(&project.timeline, after);
            after.clone().restore(&mut project.timeline);
            if let Err(e) = project.timeline.validate(&project.media) {
                project.timeline = backup;
                return Err(e.into());
            }
            self.prev_delta = Some(prev_delta);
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
                    let (left_kf, right_kf) = clip.keyframes.split_at(left_dur);

                    let mut left = clip.clone();
                    left.duration = left_dur;
                    left.keyframes = left_kf;
                    if multi_split {
                        left.link = left_link;
                    }

                    let mut right = clip.clone();
                    right.id = ClipId::new();
                    right.timeline_start = self.at;
                    right.source_in = right_source_in;
                    right.duration = right_dur;
                    right.keyframes = right_kf;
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
// SetClipProps
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ClipPropsSnapshot {
    pub transform: Transform,
    pub opacity: f32,
    pub audio: ClipAudio,
    pub color_adjust: (f32, f32, f32),
}

impl ClipPropsSnapshot {
    pub fn from_clip(clip: &Clip) -> Self {
        Self {
            transform: clip.transform,
            opacity: clip.opacity,
            audio: clip.audio,
            color_adjust: clip.color_adjust(),
        }
    }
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
// InsertFreezeFrame
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct InsertFreezeFrame {
    pub track_id: TrackId,
    pub clip_id: ClipId,
    pub split_time: Time,
    pub hold_duration: Time,
    pub freeze_clip_id: Option<ClipId>,
    pub right_clip_id: Option<ClipId>,
    prev_delta: Option<TimelineDelta>,
    after_delta: Option<TimelineDelta>,
}

impl InsertFreezeFrame {
    pub fn new(track_id: TrackId, clip_id: ClipId, split_time: Time, hold_duration: Time) -> Self {
        Self {
            track_id,
            clip_id,
            split_time,
            hold_duration,
            freeze_clip_id: None,
            right_clip_id: None,
            prev_delta: None,
            after_delta: None,
        }
    }
}

impl Command for InsertFreezeFrame {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        if let Some(after) = &self.after_delta {
            for (_, t) in &after.video_tracks {
                ensure_unlocked(&project.timeline, t.id)?;
            }
            for (_, t) in &after.audio_tracks {
                ensure_unlocked(&project.timeline, t.id)?;
            }
            let backup = project.timeline.clone();
            let prev_delta = TimelineDelta::capture_matching(&project.timeline, after);
            after.clone().restore(&mut project.timeline);
            if let Err(e) = project.timeline.validate(&project.media) {
                project.timeline = backup;
                return Err(e.into());
            }
            self.prev_delta = Some(prev_delta);
            return Ok(());
        }

        if self.hold_duration.0 <= 0 {
            return Err(EditError::InvalidEdit(
                "freeze frame hold duration must be positive",
            ));
        }
        ensure_unlocked(&project.timeline, self.track_id)?;

        // Check linked sibling tracks for locks before mutating anything.
        let orig_link = {
            let trk = project
                .timeline
                .find_track(self.track_id)
                .ok_or(EditError::TrackNotFound(self.track_id))?;
            let clip = trk
                .clips
                .iter()
                .find(|c| c.id == self.clip_id)
                .ok_or(EditError::ClipNotFound(self.clip_id))?;
            clip.link
        };
        let has_other_linked = orig_link.is_some_and(|lid| {
            project
                .timeline
                .all_tracks()
                .any(|t| t.id != self.track_id && t.clips.iter().any(|c| c.link == Some(lid)))
        });
        if has_other_linked && let Some(lid) = orig_link {
            for trk in project.timeline.all_tracks() {
                if trk.id != self.track_id
                    && trk.clips.iter().any(|c| c.link == Some(lid))
                    && trk.locked
                {
                    return Err(EditError::TrackLocked(trk.id));
                }
            }
        }
        let new_left_link = has_other_linked.then(LinkId::new);
        let new_right_link = has_other_linked.then(LinkId::new);

        let backup = project.timeline.clone();
        let trk = project
            .timeline
            .find_track_mut(self.track_id)
            .ok_or(EditError::TrackNotFound(self.track_id))?;
        let idx = trk
            .clips
            .iter()
            .position(|c| c.id == self.clip_id)
            .ok_or(EditError::ClipNotFound(self.clip_id))?;

        let clip = &trk.clips[idx];
        if self.split_time <= clip.timeline_start || self.split_time >= clip.timeline_end() {
            return Err(EditError::InvalidSplitTime);
        }

        let orig_id = clip.id;
        let left_dur = self
            .split_time
            .checked_sub(clip.timeline_start)
            .ok_or(EditError::InvalidEdit("freeze frame duration overflow"))?;
        let right_dur = clip
            .timeline_end()
            .checked_sub(self.split_time)
            .ok_or(EditError::InvalidEdit("freeze frame duration overflow"))?;
        let freeze_src_t = clip.timeline_to_source(self.split_time);
        let (left_kf, right_kf) = clip.keyframes.split_at(left_dur);

        let right_start = self
            .split_time
            .checked_add(self.hold_duration)
            .ok_or(EditError::InvalidEdit("freeze frame timestamp overflow"))?;
        for trailing in &trk.clips[idx + 1..] {
            if trailing
                .timeline_start
                .checked_add(self.hold_duration)
                .is_none()
            {
                return Err(EditError::InvalidEdit("freeze frame timestamp overflow"));
            }
        }

        let mut freeze_speed = crate::time::Rational::new(1, 1_000);
        let mut freeze_source_in = freeze_src_t;
        let mut right_source_in = freeze_src_t;
        if let Some(asset) = project.media.get(clip.source)
            && !asset.is_image
        {
            if self.hold_duration.scale(freeze_speed) > asset.duration {
                freeze_speed = crate::time::Rational::new(1, 1_000_000);
            }
            if self.hold_duration.scale(freeze_speed) > asset.duration && asset.duration.0 > 0 {
                let min_den = ((self.hold_duration.0 as i128) / (asset.duration.0 as i128))
                    .saturating_add(2)
                    .clamp(1_000_000, i64::MAX as i128) as i64;
                freeze_speed = crate::time::Rational::new(1, min_den);
            }
            let needed = self.hold_duration.scale(freeze_speed);
            if freeze_source_in.saturating_add(needed) > asset.duration {
                freeze_source_in = asset.duration.saturating_sub(needed).max(Time::ZERO);
            }
            let right_src_dur = right_dur.scale(clip.speed);
            if right_source_in.saturating_add(right_src_dur) > asset.duration {
                right_source_in = asset.duration.saturating_sub(right_src_dur).max(Time::ZERO);
            }
        }

        let mut left = clip.clone();
        left.duration = left_dur;
        left.keyframes = left_kf;
        left.link = if has_other_linked {
            new_left_link
        } else {
            None
        };

        let mut freeze = clip.clone();
        freeze.id = ClipId::new();
        freeze.link = None;
        freeze.timeline_start = self.split_time;
        freeze.source_in = freeze_source_in;
        freeze.duration = self.hold_duration;
        freeze.speed = freeze_speed;
        freeze.keyframes = crate::keyframes::ClipKeyframes::default();

        let mut right = clip.clone();
        right.id = ClipId::new();
        right.link = if has_other_linked {
            new_right_link
        } else {
            None
        };
        right.timeline_start = right_start;
        right.source_in = right_source_in;
        right.duration = right_dur;
        right.keyframes = right_kf;

        let freeze_id = freeze.id;
        let right_id = right.id;

        trk.clips[idx] = left;
        trk.clips.insert(idx + 1, freeze);
        trk.clips.insert(idx + 2, right);
        for trailing in &mut trk.clips[idx + 3..] {
            trailing.timeline_start = trailing
                .timeline_start
                .checked_add(self.hold_duration)
                .ok_or(EditError::InvalidEdit("freeze frame timestamp overflow"))?;
        }

        for tr in &mut trk.transitions {
            if tr.left == orig_id {
                tr.left = right_id;
            }
        }
        prune_invalid_transitions_on_track(trk, &project.media);

        let mut marker_migrations: Vec<(ClipId, Time, ClipId)> =
            vec![(orig_id, freeze_src_t, right_id)];

        // Synchronously split/shift linked sibling clips on other tracks.
        if has_other_linked && let Some(lid) = orig_link {
            let mut rollback_err: Option<EditError> = None;
            'tracks: for other_trk in project.timeline.all_tracks_mut() {
                if other_trk.id == self.track_id {
                    continue;
                }
                if !other_trk.clips.iter().any(|c| c.link == Some(lid)) {
                    continue;
                }
                let mut touched = false;
                let mut i = 0;
                while i < other_trk.clips.len() {
                    let is_linked_sibling = other_trk.clips[i].link == Some(lid);
                    let start = other_trk.clips[i].timeline_start;
                    let end = other_trk.clips[i].timeline_end();
                    if is_linked_sibling && start < self.split_time && end > self.split_time {
                        let sib = other_trk.clips[i].clone();
                        let sib_orig_id = sib.id;
                        let Some(sib_left_dur) = self.split_time.checked_sub(start) else {
                            rollback_err =
                                Some(EditError::InvalidEdit("freeze frame duration overflow"));
                            break 'tracks;
                        };
                        let Some(sib_right_dur) = end.checked_sub(self.split_time) else {
                            rollback_err =
                                Some(EditError::InvalidEdit("freeze frame duration overflow"));
                            break 'tracks;
                        };
                        let sib_split_src = sib.timeline_to_source(self.split_time);
                        let (sib_left_kf, sib_right_kf) = sib.keyframes.split_at(sib_left_dur);

                        let mut sib_left = sib.clone();
                        sib_left.duration = sib_left_dur;
                        sib_left.keyframes = sib_left_kf;
                        sib_left.link = new_left_link;

                        let mut sib_right = sib;
                        sib_right.id = ClipId::new();
                        sib_right.timeline_start = right_start;
                        sib_right.source_in = sib_split_src;
                        sib_right.duration = sib_right_dur;
                        sib_right.keyframes = sib_right_kf;
                        sib_right.link = new_right_link;

                        let sib_right_id = sib_right.id;
                        other_trk.clips[i] = sib_left;
                        other_trk.clips.insert(i + 1, sib_right);
                        for tr in &mut other_trk.transitions {
                            if tr.left == sib_orig_id {
                                tr.left = sib_right_id;
                            }
                        }
                        marker_migrations.push((sib_orig_id, sib_split_src, sib_right_id));
                        touched = true;
                        i += 2;
                    } else if start >= self.split_time {
                        let Some(next_start) = start.checked_add(self.hold_duration) else {
                            rollback_err =
                                Some(EditError::InvalidEdit("freeze frame timestamp overflow"));
                            break 'tracks;
                        };
                        other_trk.clips[i].timeline_start = next_start;
                        if is_linked_sibling {
                            other_trk.clips[i].link = new_right_link;
                        }
                        touched = true;
                        i += 1;
                    } else {
                        if is_linked_sibling {
                            other_trk.clips[i].link = new_left_link;
                        }
                        i += 1;
                    }
                }
                if touched {
                    prune_invalid_transitions_on_track(other_trk, &project.media);
                }
            }
            if let Some(err) = rollback_err {
                project.timeline = backup;
                return Err(err);
            }
        }

        for (m_orig_id, m_src_t, m_right_id) in marker_migrations {
            for m in &mut project.timeline.markers {
                if m.clip_id == Some(m_orig_id) && m.time >= m_src_t {
                    m.clip_id = Some(m_right_id);
                }
            }
        }
        project
            .timeline
            .shift_captions_after(self.split_time, self.hold_duration);
        project
            .timeline
            .shift_titles_after(self.split_time, self.hold_duration);

        if let Err(e) = project.timeline.validate(&project.media) {
            project.timeline = backup;
            return Err(e.into());
        }
        if let Err(msg) = project.validate() {
            project.timeline = backup;
            return Err(EditError::ProjectValidation(msg));
        }

        self.freeze_clip_id = Some(freeze_id);
        self.right_clip_id = Some(right_id);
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
        "Insert Freeze Frame"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// RemoveAudioOnly (v0.6.3)
// ---------------------------------------------------------------------------

/// Removes only the audio clip associated with `clip_id` (or `clip_id` itself if it is an
/// audio clip), keeping any linked video clip intact and clearing orphaned `LinkId`s.
#[derive(Debug)]
pub struct RemoveAudioOnly {
    pub clip_id: ClipId,
    prev_delta: Option<TimelineDelta>,
}

impl RemoveAudioOnly {
    pub fn new(clip_id: ClipId) -> Self {
        Self {
            clip_id,
            prev_delta: None,
        }
    }
}

impl Command for RemoveAudioOnly {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        let (trk_kind, clip_link) = {
            let (trk, clip) = project
                .timeline
                .find_clip(self.clip_id)
                .ok_or(EditError::ClipNotFound(self.clip_id))?;
            (trk.kind, clip.link)
        };

        let mut audio_targets: Vec<ClipId> = Vec::new();
        match trk_kind {
            TrackKind::Audio => audio_targets.push(self.clip_id),
            TrackKind::Video => {
                if let Some(link) = clip_link {
                    for (tid, cid) in project.timeline.linked_clip_ids(link) {
                        if project
                            .timeline
                            .find_track(tid)
                            .is_some_and(|t| t.kind == TrackKind::Audio)
                            && !audio_targets.contains(&cid)
                        {
                            audio_targets.push(cid);
                        }
                    }
                }
            }
        }

        if audio_targets.is_empty() {
            return Err(EditError::InvalidEdit("clip has no audio to remove"));
        }

        for &cid in &audio_targets {
            if let Some((trk, _)) = project.timeline.find_clip(cid)
                && trk.locked
            {
                return Err(EditError::TrackLocked(trk.id));
            }
        }

        let backup = project.timeline.clone();

        for trk in &mut project.timeline.audio_tracks {
            if trk.clips.iter().any(|c| audio_targets.contains(&c.id)) {
                trk.clips.retain(|c| !audio_targets.contains(&c.id));
                trk.remove_broken_transitions();
            }
        }

        // Clear link on any remaining lone clip that belonged to the same link group
        if let Some(link) = clip_link {
            let remaining = project.timeline.linked_clip_ids(link);
            if remaining.len() == 1 {
                let (rem_tid, rem_cid) = remaining[0];
                if let Some(rem_trk) = project.timeline.find_track_mut(rem_tid)
                    && !rem_trk.locked
                    && let Some(rem_clip) = rem_trk.find_clip_mut(rem_cid)
                {
                    rem_clip.link = None;
                }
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
        "Remove Audio Only"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// ReplaceClipAudio (v0.6.3)
// ---------------------------------------------------------------------------

/// Replaces the audio source of an audio clip or of the audio clip linked to a video clip.
/// If a video clip has no linked audio clip yet, attaches a new linked audio clip on the first
/// free audio track (creating a new audio track if all existing tracks overlap).
#[derive(Debug)]
pub struct ReplaceClipAudio {
    pub clip_id: ClipId,
    pub new_media: MediaId,
    pub preferred_track: Option<TrackId>,
    pub resulting_audio_clip: Option<ClipId>,
    created_track_id: Option<TrackId>,
    created_link_id: Option<LinkId>,
    did_create_track: bool,
    prev_delta: Option<TimelineDelta>,
}

impl ReplaceClipAudio {
    pub fn new(clip_id: ClipId, new_media: MediaId) -> Self {
        Self {
            clip_id,
            new_media,
            preferred_track: None,
            resulting_audio_clip: None,
            created_track_id: None,
            created_link_id: None,
            did_create_track: false,
            prev_delta: None,
        }
    }
}

impl Command for ReplaceClipAudio {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        let asset = project
            .media
            .get(self.new_media)
            .ok_or(EditError::MediaNotFound(self.new_media))?
            .clone();
        let audio_info = asset
            .audio
            .as_ref()
            .ok_or(EditError::InvalidEdit("selected media has no audio stream"))?;
        if asset.duration <= Time::ZERO {
            return Err(EditError::InvalidEdit("audio asset has zero duration"));
        }

        let (trk_id, trk_kind, trk_locked, clip_start, clip_dur, clip_link) = {
            let (trk, clip) = project
                .timeline
                .find_clip(self.clip_id)
                .ok_or(EditError::ClipNotFound(self.clip_id))?;
            (
                trk.id,
                trk.kind,
                trk.locked,
                clip.timeline_start,
                clip.duration,
                clip.link,
            )
        };

        let min_dur = Time::from_millis(40).min(asset.duration);
        let next_dur = clip_dur.min(asset.duration).max(min_dur);
        let backup = project.timeline.clone();
        self.did_create_track = false;

        match trk_kind {
            TrackKind::Audio => {
                if trk_locked {
                    return Err(EditError::TrackLocked(trk_id));
                }
                let trk = project
                    .timeline
                    .find_track_mut(trk_id)
                    .ok_or(EditError::TrackNotFound(trk_id))?;
                let c = trk
                    .find_clip_mut(self.clip_id)
                    .ok_or(EditError::ClipNotFound(self.clip_id))?;
                c.source = self.new_media;
                c.stream = audio_info.stream_index;
                c.source_in = Time::ZERO;
                c.duration = next_dur;
                c.speed = crate::time::Rational::new(1, 1);
                trk.sort_clips();
                prune_invalid_transitions_on_track(trk, &project.media);
                self.resulting_audio_clip = Some(self.clip_id);
            }
            TrackKind::Video => {
                let linked_audio = clip_link.and_then(|link| {
                    project
                        .timeline
                        .linked_clip_ids(link)
                        .into_iter()
                        .find(|(tid, _)| {
                            project
                                .timeline
                                .find_track(*tid)
                                .is_some_and(|t| t.kind == TrackKind::Audio)
                        })
                });

                if let Some((a_trk_id, a_clip_id)) = linked_audio {
                    let a_trk = project
                        .timeline
                        .find_track_mut(a_trk_id)
                        .ok_or(EditError::TrackNotFound(a_trk_id))?;
                    if a_trk.locked {
                        return Err(EditError::TrackLocked(a_trk_id));
                    }
                    let c = a_trk
                        .find_clip_mut(a_clip_id)
                        .ok_or(EditError::ClipNotFound(a_clip_id))?;
                    c.source = self.new_media;
                    c.stream = audio_info.stream_index;
                    c.source_in = Time::ZERO;
                    c.duration = next_dur;
                    c.speed = crate::time::Rational::new(1, 1);
                    a_trk.sort_clips();
                    prune_invalid_transitions_on_track(a_trk, &project.media);
                    self.resulting_audio_clip = Some(a_clip_id);
                } else {
                    if trk_locked {
                        return Err(EditError::TrackLocked(trk_id));
                    }
                    let track_is_free = |t: &crate::timeline::Track| -> bool {
                        !t.locked
                            && !t.clips.iter().any(|c| {
                                !(clip_start + next_dur <= c.timeline_start
                                    || clip_start >= c.timeline_end())
                            })
                    };
                    let target_audio_trk_id = self
                        .preferred_track
                        .and_then(|pid| {
                            project
                                .timeline
                                .audio_tracks
                                .iter()
                                .find(|t| t.id == pid && track_is_free(t))
                                .map(|t| t.id)
                        })
                        .or_else(|| {
                            project
                                .timeline
                                .audio_tracks
                                .iter()
                                .find(|t| track_is_free(t))
                                .map(|t| t.id)
                        });

                    let a_trk_id = if let Some(id) = target_audio_trk_id {
                        id
                    } else {
                        let name = format!("A{}", project.timeline.audio_tracks.len() + 1);
                        let mut new_trk = crate::timeline::Track::new(name, TrackKind::Audio);
                        if let Some(prev_tid) = self.created_track_id {
                            new_trk.id = prev_tid;
                        } else {
                            self.created_track_id = Some(new_trk.id);
                        }
                        let new_id = new_trk.id;
                        project.timeline.audio_tracks.push(new_trk);
                        self.did_create_track = true;
                        new_id
                    };

                    let link = clip_link.unwrap_or_else(|| {
                        let id = self.created_link_id.unwrap_or_default();
                        self.created_link_id = Some(id);
                        id
                    });
                    if let Some(v_trk) = project.timeline.find_track_mut(trk_id)
                        && let Some(v_clip) = v_trk.find_clip_mut(self.clip_id)
                    {
                        v_clip.link = Some(link);
                    }

                    let mut new_audio = Clip::new(
                        self.new_media,
                        audio_info.stream_index,
                        clip_start,
                        Time::ZERO,
                        next_dur,
                    );
                    if let Some(prev_id) = self.resulting_audio_clip {
                        new_audio.id = prev_id;
                    }
                    new_audio.link = Some(link);
                    let new_audio_id = new_audio.id;

                    let a_trk = project
                        .timeline
                        .find_track_mut(a_trk_id)
                        .ok_or(EditError::TrackNotFound(a_trk_id))?;
                    a_trk.clips.push(new_audio);
                    a_trk.sort_clips();
                    self.resulting_audio_clip = Some(new_audio_id);
                }
            }
        }

        if let Err(e) = project.timeline.validate(&project.media) {
            if self.did_create_track
                && let Some(tid) = self.created_track_id
            {
                project.timeline.audio_tracks.retain(|t| t.id != tid);
                self.did_create_track = false;
            }
            project.timeline = backup;
            return Err(e.into());
        }
        self.prev_delta = Some(TimelineDelta::from_diff(backup, &project.timeline));
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if self.did_create_track
            && let Some(tid) = self.created_track_id
        {
            project.timeline.audio_tracks.retain(|t| t.id != tid);
            self.did_create_track = false;
        }
        if let Some(delta) = self.prev_delta.take() {
            delta.restore(&mut project.timeline);
        }
    }

    fn label(&self) -> &str {
        "Replace Clip Audio"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

use super::{
    Command, EditError, TimelineDelta, ensure_unlocked, prune_invalid_transitions_on_track,
};
use crate::clip::ClipId;
use crate::project::Project;
use crate::time::{Rational, Time};
use crate::timeline::{TrackId, ValidationError};
use crate::transition::{Transition, TransitionId, TransitionKind};

const MIN_AUTO_TRIM_CLIP_DURATION_MS: i64 = 80;
const MIN_AUTO_TRIM_TRANSITION_DURATION_MS: i64 = 80;

fn floor_div_speed(source: Time, speed: Rational) -> Time {
    if source.0 <= 0 || speed.num == 0 {
        return Time::ZERO;
    }
    let ticks = ((source.0 as i128) * (speed.den as i128)) / (speed.num as i128);
    Time(ticks.clamp(0, i64::MAX as i128) as i64)
}

// ---------------------------------------------------------------------------
// AddTransition / RemoveTransition / SetTransitionDuration / SetTransitionKind
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct AddTransition {
    pub track_id: TrackId,
    pub left: ClipId,
    pub right: ClipId,
    pub kind: TransitionKind,
    pub duration: Time,
    pub auto_trim: bool,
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
            auto_trim: false,
            prev_delta: None,
            created_id: None,
        }
    }

    /// Creates a transition command that automatically trims the touching edges of `left` and
    /// `right` inward (and ripples subsequent clips on the track left) when source handles are
    /// insufficient, clamping the effective duration so both clips keep at least 80ms.
    pub fn new_auto_trim(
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
            auto_trim: true,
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

        let clamped = if self.auto_trim {
            if self.duration.0 <= 0 {
                return Err(EditError::InsufficientHandles);
            }
            let right_idx = left_idx + 1;
            if trk.clips.get(right_idx).map(|c| c.id) != Some(self.right) {
                return Err(EditError::Validation(
                    ValidationError::TransitionNotAdjacent(TransitionId::new()),
                ));
            }
            if trk.clips[left_idx].timeline_end() != trk.clips[right_idx].timeline_start {
                return Err(EditError::Validation(
                    ValidationError::TransitionNotAdjacent(TransitionId::new()),
                ));
            }

            // If existing handles already cover the requested duration, keep clips untouched.
            if let Some(existing_max) = trk.max_transition_duration(left_idx, &project.media)
                && existing_max >= self.duration
            {
                self.duration
            } else {
                let (left_speed, left_dur, left_source, left_source_in, left_source_end) = {
                    let left = &trk.clips[left_idx];
                    (
                        left.speed,
                        left.duration,
                        left.source,
                        left.source_in,
                        left.source_end(),
                    )
                };
                let (right_speed, right_dur, right_source, right_source_in) = {
                    let right = &trk.clips[right_idx];
                    (right.speed, right.duration, right.source, right.source_in)
                };

                if left_speed.num <= 0
                    || left_speed.den <= 0
                    || right_speed.num <= 0
                    || right_speed.den <= 0
                {
                    return Err(EditError::InsufficientHandles);
                }

                let left_asset = project
                    .media
                    .get(left_source)
                    .ok_or(EditError::MediaNotFound(left_source))?;
                let right_asset = project
                    .media
                    .get(right_source)
                    .ok_or(EditError::MediaNotFound(right_source))?;

                let min_clip_dur = Time::from_millis(MIN_AUTO_TRIM_CLIP_DURATION_MS);
                let min_tr_dur = Time::from_millis(MIN_AUTO_TRIM_TRANSITION_DURATION_MS);

                let left_tail_handle = if left_asset.is_image {
                    Time(i64::MAX)
                } else {
                    floor_div_speed(
                        left_asset.duration.saturating_sub(left_source_end),
                        left_speed,
                    )
                };
                let right_head_handle = if right_asset.is_image {
                    Time(i64::MAX)
                } else {
                    floor_div_speed(right_source_in, right_speed)
                };

                let max_dur_left = if left_asset.is_image {
                    Time(left_dur.0.saturating_mul(2))
                } else {
                    let max_trim_left = (left_dur - min_clip_dur).max(Time::ZERO);
                    let max_rh = left_tail_handle.saturating_add(max_trim_left);
                    Time(max_rh.0.saturating_mul(2))
                        .min(Time(left_dur.0.saturating_mul(2)))
                        .min(left_dur.saturating_add(left_tail_handle))
                };
                let max_dur_right = if right_asset.is_image {
                    Time(right_dur.0.saturating_mul(2))
                } else {
                    let max_trim_right = (right_dur - min_clip_dur).max(Time::ZERO);
                    let max_lh = right_head_handle.saturating_add(max_trim_right);
                    Time(max_lh.0.saturating_mul(2))
                        .min(Time(right_dur.0.saturating_mul(2)))
                        .min(right_dur.saturating_add(right_head_handle))
                };

                let effective_dur = self.duration.min(max_dur_left).min(max_dur_right);
                if effective_dur < min_tr_dur {
                    return Err(EditError::InsufficientHandles);
                }

                let left_half = Time(effective_dur.0 / 2);
                let right_half = Time(effective_dur.0 - effective_dur.0 / 2);

                let mut need_left = if left_asset.is_image {
                    Time::ZERO
                } else {
                    (right_half - left_tail_handle).max(Time::ZERO)
                };
                let mut need_right = if right_asset.is_image {
                    Time::ZERO
                } else {
                    (left_half - right_head_handle).max(Time::ZERO)
                };

                // Guard against 1-tick rounding when clip speed != 1/1.
                if !left_asset.is_image && need_left.0 > 0 {
                    let req_right_src = right_half.scale(left_speed);
                    let mut guard = 0u32;
                    while left_dur - need_left > min_clip_dur
                        && left_source_in + (left_dur - need_left).scale(left_speed) + req_right_src
                            > left_asset.duration
                        && guard < 64
                    {
                        need_left += Time(1);
                        guard += 1;
                    }
                }
                let mut new_right_source_in = if need_right.0 > 0 {
                    (right_source_in + need_right.scale(right_speed))
                        .max(left_half.scale(right_speed))
                } else {
                    right_source_in
                };
                if !right_asset.is_image && need_right.0 > 0 {
                    let mut guard = 0u32;
                    while right_dur - need_right > min_clip_dur
                        && new_right_source_in + (right_dur - need_right).scale(right_speed)
                            > right_asset.duration
                        && guard < 64
                    {
                        need_right += Time(1);
                        new_right_source_in = (right_source_in + need_right.scale(right_speed))
                            .max(left_half.scale(right_speed));
                        guard += 1;
                    }
                }

                let old_junction = trk.clips[left_idx].timeline_end();
                if need_left.0 > 0 {
                    let Some(new_dur) = trk.clips[left_idx].duration.checked_sub(need_left) else {
                        project.timeline = backup;
                        return Err(EditError::InvalidEdit("transition trim duration overflow"));
                    };
                    trk.clips[left_idx].duration = new_dur;
                }
                let new_junction = trk.clips[left_idx].timeline_end();

                {
                    let right = &mut trk.clips[right_idx];
                    right.timeline_start = new_junction;
                    if need_right.0 > 0 {
                        right.source_in = new_right_source_in;
                        let Some(new_dur) = right.duration.checked_sub(need_right) else {
                            project.timeline = backup;
                            return Err(EditError::InvalidEdit(
                                "transition trim duration overflow",
                            ));
                        };
                        right.duration = new_dur;
                        right.keyframes.shift_on_left_trim(need_right);
                    }
                }

                let Some(ripple_shift) = need_left.checked_add(need_right) else {
                    project.timeline = backup;
                    return Err(EditError::InvalidEdit("transition ripple shift overflow"));
                };
                let mut shifted_links = std::collections::BTreeSet::new();
                if ripple_shift.0 > 0 {
                    for clip in trk.clips.iter_mut().skip(right_idx + 1) {
                        let Some(next_start) = clip.timeline_start.checked_sub(ripple_shift) else {
                            project.timeline = backup;
                            return Err(EditError::InvalidEdit(
                                "transition ripple timestamp underflow",
                            ));
                        };
                        clip.timeline_start = next_start;
                        if let Some(lid) = clip.link {
                            shifted_links.insert(lid);
                        }
                    }
                }
                if need_left.0 > 0 || need_right.0 > 0 {
                    prune_invalid_transitions_on_track(trk, &project.media);
                }

                if ripple_shift.0 > 0 {
                    let mut rollback_err: Option<EditError> = None;
                    'tracks: for other_trk in project.timeline.all_tracks_mut() {
                        if other_trk.id == self.track_id {
                            continue;
                        }
                        let has_linked = other_trk
                            .clips
                            .iter()
                            .any(|c| c.link.is_some_and(|l| shifted_links.contains(&l)));
                        if !has_linked {
                            continue;
                        }
                        if other_trk.locked {
                            rollback_err = Some(EditError::TrackLocked(other_trk.id));
                            break 'tracks;
                        }
                        let mut touched = false;
                        for clip in &mut other_trk.clips {
                            if clip.link.is_some_and(|l| shifted_links.contains(&l))
                                || clip.timeline_start >= old_junction
                            {
                                let Some(next_start) =
                                    clip.timeline_start.checked_sub(ripple_shift)
                                else {
                                    rollback_err = Some(EditError::InvalidEdit(
                                        "transition ripple timestamp underflow",
                                    ));
                                    break 'tracks;
                                };
                                if next_start < Time::ZERO {
                                    rollback_err = Some(EditError::InvalidEdit(
                                        "transition ripple would move linked clip before 0",
                                    ));
                                    break 'tracks;
                                }
                                clip.timeline_start = next_start;
                                touched = true;
                            }
                        }
                        if touched {
                            other_trk.sort_clips();
                            prune_invalid_transitions_on_track(other_trk, &project.media);
                        }
                    }
                    if let Some(err) = rollback_err {
                        project.timeline = backup;
                        return Err(err);
                    }
                    project
                        .timeline
                        .shift_captions_for_removed_spans(&[(new_junction, ripple_shift)]);
                    project
                        .timeline
                        .shift_titles_for_removed_spans(&[(new_junction, ripple_shift)]);
                }

                effective_dur
            }
        } else {
            let right_idx = left_idx + 1;
            if trk.clips.get(right_idx).map(|c| c.id) != Some(self.right) {
                return Err(EditError::Validation(
                    ValidationError::TransitionNotAdjacent(TransitionId::new()),
                ));
            }
            if trk.clips[left_idx].timeline_end() != trk.clips[right_idx].timeline_start {
                return Err(EditError::Validation(
                    ValidationError::TransitionNotAdjacent(TransitionId::new()),
                ));
            }
            let max_dur = trk
                .max_transition_duration(left_idx, &project.media)
                .ok_or(EditError::InsufficientHandles)?;
            let clamped = self.duration.min(max_dur);
            if clamped.0 <= 0 {
                return Err(EditError::InsufficientHandles);
            }
            clamped
        };

        // Re-borrow target track after any cross-track ripple edits.
        let trk = project
            .timeline
            .find_track_mut(self.track_id)
            .ok_or(EditError::TrackNotFound(self.track_id))?;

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
        let old_duration = tr.duration;
        tr.duration = self.duration;
        if let Err(e) = project.timeline.validate(&project.media) {
            project.timeline = backup;
            return Err(e.into());
        }
        if self.prev_duration.is_none() {
            self.prev_duration = Some(old_duration);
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
            && other.track_id == self.track_id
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

#[derive(Debug)]
pub struct SetTransitionKind {
    pub track_id: TrackId,
    pub transition_id: TransitionId,
    pub kind: TransitionKind,
    prev_kind: Option<TransitionKind>,
}

impl SetTransitionKind {
    pub fn new(track_id: TrackId, transition_id: TransitionId, kind: TransitionKind) -> Self {
        Self {
            track_id,
            transition_id,
            kind,
            prev_kind: None,
        }
    }
}

impl Command for SetTransitionKind {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        ensure_unlocked(&project.timeline, self.track_id)?;
        let trk = project
            .timeline
            .find_track_mut(self.track_id)
            .ok_or(EditError::TrackNotFound(self.track_id))?;
        let tr = trk
            .transitions
            .iter_mut()
            .find(|t| t.id == self.transition_id)
            .ok_or(EditError::TransitionNotFound(self.transition_id))?;
        if self.prev_kind.is_none() {
            self.prev_kind = Some(tr.kind);
        }
        tr.kind = self.kind;
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(prev) = self.prev_kind
            && let Some(trk) = project.timeline.find_track_mut(self.track_id)
            && let Some(tr) = trk
                .transitions
                .iter_mut()
                .find(|t| t.id == self.transition_id)
        {
            tr.kind = prev;
        }
    }

    fn label(&self) -> &str {
        "Set Transition Kind"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

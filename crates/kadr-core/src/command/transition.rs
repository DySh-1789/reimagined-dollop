use super::{Command, EditError, TimelineDelta, ensure_unlocked};
use crate::clip::ClipId;
use crate::project::Project;
use crate::time::Time;
use crate::timeline::{TrackId, ValidationError};
use crate::transition::{Transition, TransitionId, TransitionKind};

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

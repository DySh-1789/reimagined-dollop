use super::{Command, EditError};
use crate::marker::{Marker, MarkerColor, MarkerId};
use crate::project::Project;
use crate::time::Time;

// ---------------------------------------------------------------------------
// AddMarker / UpdateMarker / RemoveMarker
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct AddMarker {
    pub marker: Marker,
    replaced: Option<Marker>,
    applied: bool,
}

impl AddMarker {
    pub fn new(marker: Marker) -> Self {
        Self {
            marker,
            replaced: None,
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
        if let Some(pos) = project
            .timeline
            .markers
            .iter()
            .position(|m| m.id == self.marker.id)
        {
            self.replaced = Some(project.timeline.markers.remove(pos));
        } else {
            self.replaced = None;
        }
        project.timeline.markers.push(self.marker.clone());
        project.timeline.markers.sort_by_key(|m| m.time);
        self.applied = true;
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if self.applied {
            project.timeline.markers.retain(|m| m.id != self.marker.id);
            if let Some(old) = self.replaced.take() {
                project.timeline.markers.push(old);
                project.timeline.markers.sort_by_key(|m| m.time);
            }
            self.applied = false;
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

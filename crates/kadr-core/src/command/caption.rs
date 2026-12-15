use super::{Command, EditError};
use crate::captions::{CaptionCue, CaptionId};
use crate::project::Project;
use crate::time::Time;

// ---------------------------------------------------------------------------
// AddCaption
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct AddCaption {
    cue: CaptionCue,
    replaced: Option<CaptionCue>,
}

impl AddCaption {
    pub fn new(cue: CaptionCue) -> Self {
        Self {
            cue,
            replaced: None,
        }
    }
}

impl Command for AddCaption {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        if self.cue.start.0 < 0 || self.cue.end <= self.cue.start {
            return Err(EditError::InvalidEdit(
                "caption cue must have non-negative start and end > start",
            ));
        }
        if let Some(pos) = project
            .timeline
            .captions
            .iter()
            .position(|c| c.id == self.cue.id)
        {
            self.replaced = Some(project.timeline.captions.remove(pos));
        } else {
            self.replaced = None;
        }
        project.timeline.captions.push(self.cue.clone());
        project.timeline.captions.sort_by_key(|c| c.start);
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        project.timeline.captions.retain(|c| c.id != self.cue.id);
        if let Some(prev) = self.replaced.take() {
            project.timeline.captions.push(prev);
            project.timeline.captions.sort_by_key(|c| c.start);
        }
    }

    fn label(&self) -> &str {
        "Add Caption"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// UpdateCaption
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct UpdateCaption {
    id: CaptionId,
    start: Time,
    end: Time,
    text: String,
    prev: Option<CaptionCue>,
}

impl UpdateCaption {
    pub fn new(id: CaptionId, start: Time, end: Time, text: String) -> Self {
        Self {
            id,
            start,
            end,
            text,
            prev: None,
        }
    }
}

impl Command for UpdateCaption {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        if self.start.0 < 0 || self.end <= self.start {
            return Err(EditError::InvalidEdit(
                "caption cue must have non-negative start and end > start",
            ));
        }
        let Some(cue) = project
            .timeline
            .captions
            .iter_mut()
            .find(|c| c.id == self.id)
        else {
            return Err(EditError::CaptionNotFound(self.id));
        };
        if self.prev.is_none() {
            self.prev = Some(cue.clone());
        }
        cue.start = self.start;
        cue.end = self.end;
        cue.text = self.text.clone();
        project.timeline.captions.sort_by_key(|c| c.start);
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(prev) = self.prev.take()
            && let Some(cue) = project
                .timeline
                .captions
                .iter_mut()
                .find(|c| c.id == self.id)
        {
            *cue = prev;
            project.timeline.captions.sort_by_key(|c| c.start);
        }
    }

    fn label(&self) -> &str {
        "Update Caption"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// RemoveCaption
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct RemoveCaption {
    id: CaptionId,
    removed: Option<CaptionCue>,
}

impl RemoveCaption {
    pub fn new(id: CaptionId) -> Self {
        Self { id, removed: None }
    }
}

impl Command for RemoveCaption {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        let Some(idx) = project
            .timeline
            .captions
            .iter()
            .position(|c| c.id == self.id)
        else {
            return Err(EditError::CaptionNotFound(self.id));
        };
        self.removed = Some(project.timeline.captions.remove(idx));
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(cue) = self.removed.take() {
            project.timeline.captions.push(cue);
            project.timeline.captions.sort_by_key(|c| c.start);
        }
    }

    fn label(&self) -> &str {
        "Remove Caption"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// ReplaceCaptions
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct ReplaceCaptions {
    new_cues: Vec<CaptionCue>,
    prev_cues: Option<Vec<CaptionCue>>,
}

impl ReplaceCaptions {
    pub fn new(cues: Vec<CaptionCue>) -> Self {
        Self {
            new_cues: cues,
            prev_cues: None,
        }
    }
}

impl Command for ReplaceCaptions {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        let mut next: Vec<CaptionCue> = self
            .new_cues
            .iter()
            .filter(|c| c.start.0 >= 0 && c.end > c.start)
            .cloned()
            .collect();
        next.sort_by_key(|c| c.start);
        self.prev_cues = Some(std::mem::replace(&mut project.timeline.captions, next));
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(prev) = self.prev_cues.take() {
            project.timeline.captions = prev;
        }
    }

    fn label(&self) -> &str {
        "Replace Captions"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

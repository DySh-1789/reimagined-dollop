use super::{Command, EditError};
use crate::project::Project;
use crate::titles::{TitleId, TitleOverlay};

fn validate_title(overlay: &TitleOverlay) -> Result<(), EditError> {
    if overlay.start.0 < 0 || overlay.duration.0 <= 0 {
        return Err(EditError::InvalidEdit(
            "title overlay must have non-negative start and positive duration",
        ));
    }
    if !(overlay.pos_x.is_finite()
        && overlay.pos_y.is_finite()
        && overlay.font_size.is_finite()
        && overlay.outline_px.is_finite())
    {
        return Err(EditError::InvalidEdit(
            "title overlay coordinates and font parameters must be finite",
        ));
    }
    if overlay.font_size <= 0.0 || overlay.outline_px < 0.0 {
        return Err(EditError::InvalidEdit(
            "title overlay must have positive font_size and non-negative outline_px",
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// AddTitle
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct AddTitle {
    pub overlay: TitleOverlay,
    replaced: Option<(usize, TitleOverlay)>,
}

impl AddTitle {
    pub fn new(overlay: TitleOverlay) -> Self {
        Self {
            overlay,
            replaced: None,
        }
    }
}

impl Command for AddTitle {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        validate_title(&self.overlay)?;
        if let Some(pos) = project
            .timeline
            .titles
            .iter()
            .position(|t| t.id == self.overlay.id)
        {
            self.replaced = Some((pos, project.timeline.titles.remove(pos)));
        } else {
            self.replaced = None;
        }
        project.timeline.titles.push(self.overlay.clone());
        project.timeline.titles.sort_by_key(|t| t.start);
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        project.timeline.titles.retain(|t| t.id != self.overlay.id);
        if let Some((orig_idx, prev)) = self.replaced.take() {
            let pos = orig_idx.min(project.timeline.titles.len());
            project.timeline.titles.insert(pos, prev);
        }
    }

    fn label(&self) -> &str {
        "Add Title"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// UpdateTitle
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct UpdateTitle {
    pub overlay: TitleOverlay,
    prev: Option<(usize, TitleOverlay)>,
}

impl UpdateTitle {
    pub fn new(overlay: TitleOverlay) -> Self {
        Self {
            overlay,
            prev: None,
        }
    }
}

impl Command for UpdateTitle {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        validate_title(&self.overlay)?;
        let Some(idx) = project
            .timeline
            .titles
            .iter()
            .position(|t| t.id == self.overlay.id)
        else {
            return Err(EditError::TitleNotFound(self.overlay.id));
        };
        if self.prev.is_none() {
            self.prev = Some((idx, project.timeline.titles[idx].clone()));
        }
        project.timeline.titles[idx] = self.overlay.clone();
        project.timeline.titles.sort_by_key(|t| t.start);
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some((orig_idx, prev)) = self.prev.take() {
            project.timeline.titles.retain(|t| t.id != self.overlay.id);
            let pos = orig_idx.min(project.timeline.titles.len());
            project.timeline.titles.insert(pos, prev);
        }
    }

    fn label(&self) -> &str {
        "Update Title"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// RemoveTitle
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct RemoveTitle {
    pub id: TitleId,
    removed: Option<(usize, TitleOverlay)>,
}

impl RemoveTitle {
    pub fn new(id: TitleId) -> Self {
        Self { id, removed: None }
    }
}

impl Command for RemoveTitle {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        let Some(idx) = project.timeline.titles.iter().position(|t| t.id == self.id) else {
            return Err(EditError::TitleNotFound(self.id));
        };
        self.removed = Some((idx, project.timeline.titles.remove(idx)));
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some((orig_idx, overlay)) = self.removed.take() {
            let pos = orig_idx.min(project.timeline.titles.len());
            project.timeline.titles.insert(pos, overlay);
        }
    }

    fn label(&self) -> &str {
        "Remove Title"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

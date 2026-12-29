use super::{Command, EditError};
use crate::captions::{CaptionCue, CaptionId, CaptionStyle};
use crate::project::Project;
use crate::time::Time;
use std::collections::HashSet;

fn sort_captions(captions: &mut [CaptionCue]) {
    captions.sort_by_key(|c| (c.start, c.end, c.id));
}

fn ensure_captions_unlocked(project: &Project) -> Result<(), EditError> {
    if project.timeline.captions_locked {
        return Err(EditError::InvalidEdit("captions track is locked"));
    }
    Ok(())
}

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
        ensure_captions_unlocked(project)?;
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
        let mut cue = self.cue.clone();
        cue.clamp_words_to_bounds();
        project.timeline.captions.push(cue);
        sort_captions(&mut project.timeline.captions);
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        project.timeline.captions.retain(|c| c.id != self.cue.id);
        if let Some(prev) = self.replaced.take() {
            project.timeline.captions.push(prev);
            sort_captions(&mut project.timeline.captions);
        }
    }

    fn label(&self) -> &str {
        "Add Caption"
    }

    fn is_captions_only(&self) -> bool {
        true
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
        ensure_captions_unlocked(project)?;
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
        let old_start = cue.start;
        let old_end = cue.end;
        let text_changed = cue.text != self.text;
        cue.start = self.start;
        cue.end = self.end;
        cue.text = self.text.clone();
        if text_changed {
            cue.words.clear();
        } else if !cue.words.is_empty() {
            let old_dur = old_end - old_start;
            let new_dur = self.end - self.start;
            if old_dur == new_dur && self.start != old_start {
                let delta = self.start - old_start;
                for w in &mut cue.words {
                    w.start = Time(w.start.0.saturating_add(delta.0).max(0));
                    w.end = Time(w.end.0.saturating_add(delta.0).max(w.start.0));
                }
            }
            cue.clamp_words_to_bounds();
        }
        sort_captions(&mut project.timeline.captions);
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
            sort_captions(&mut project.timeline.captions);
        }
    }

    fn label(&self) -> &str {
        "Update Caption"
    }

    fn is_captions_only(&self) -> bool {
        true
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
        ensure_captions_unlocked(project)?;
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
            sort_captions(&mut project.timeline.captions);
        }
    }

    fn label(&self) -> &str {
        "Remove Caption"
    }

    fn is_captions_only(&self) -> bool {
        true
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
        ensure_captions_unlocked(project)?;
        let mut seen = HashSet::with_capacity(self.new_cues.len());
        let mut next: Vec<CaptionCue> = Vec::with_capacity(self.new_cues.len());
        for cue in &self.new_cues {
            if !seen.insert(cue.id) {
                return Err(EditError::InvalidEdit("duplicate caption id"));
            }
            if cue.start.0 >= 0 && cue.end > cue.start {
                let mut c = cue.clone();
                c.clamp_words_to_bounds();
                next.push(c);
            }
        }
        sort_captions(&mut next);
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

    fn is_captions_only(&self) -> bool {
        true
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// SetCaptionStyle
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct SetCaptionStyle {
    style: CaptionStyle,
    prev: Option<CaptionStyle>,
}

impl SetCaptionStyle {
    pub fn new(style: CaptionStyle) -> Self {
        Self { style, prev: None }
    }
}

impl Command for SetCaptionStyle {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        self.prev = Some(project.timeline.caption_style);
        project.timeline.caption_style = self.style;
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(prev) = self.prev.take() {
            project.timeline.caption_style = prev;
        }
    }

    fn label(&self) -> &str {
        "Set Caption Style"
    }

    fn is_captions_only(&self) -> bool {
        true
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// SetCaptionsTrackFlags
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct SetCaptionsTrackFlags {
    pub hidden: Option<bool>,
    pub locked: Option<bool>,
    prev: Option<(bool, bool)>,
}

impl SetCaptionsTrackFlags {
    pub fn new(hidden: Option<bool>, locked: Option<bool>) -> Self {
        Self {
            hidden,
            locked,
            prev: None,
        }
    }
}

impl Command for SetCaptionsTrackFlags {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        self.prev = Some((
            project.timeline.captions_hidden,
            project.timeline.captions_locked,
        ));
        if let Some(h) = self.hidden {
            project.timeline.captions_hidden = h;
        }
        if let Some(l) = self.locked {
            project.timeline.captions_locked = l;
        }
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some((prev_h, prev_l)) = self.prev.take() {
            project.timeline.captions_hidden = prev_h;
            project.timeline.captions_locked = prev_l;
        }
    }

    fn label(&self) -> &str {
        "Set Captions Track Flags"
    }

    fn is_captions_only(&self) -> bool {
        true
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

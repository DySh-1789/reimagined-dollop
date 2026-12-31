use super::{Command, EditError};
use crate::captions::{CaptionAppearance, CaptionCue, CaptionId, CaptionStyle, CaptionWord};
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
            if cue.start.0 < 0 || cue.end <= cue.start {
                return Err(EditError::InvalidEdit(
                    "caption cue must have non-negative start and end > start",
                ));
            }
            let mut c = cue.clone();
            c.clamp_words_to_bounds();
            next.push(c);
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
        project.timeline.caption_appearance.style = self.style;
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(prev) = self.prev.take() {
            project.timeline.caption_style = prev;
            project.timeline.caption_appearance.style = prev;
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
// SetCaptionAppearance
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct SetCaptionAppearance {
    appearance: CaptionAppearance,
    prev: Option<(CaptionAppearance, CaptionStyle)>,
}

impl SetCaptionAppearance {
    pub fn new(appearance: CaptionAppearance) -> Self {
        Self {
            appearance: appearance.sanitized(),
            prev: None,
        }
    }
}

impl Command for SetCaptionAppearance {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        if project.timeline.caption_appearance == self.appearance
            && project.timeline.caption_style == self.appearance.style
        {
            return Err(EditError::InvalidEdit("caption appearance unchanged"));
        }
        self.prev = Some((
            project.timeline.caption_appearance,
            project.timeline.caption_style,
        ));
        project.timeline.caption_appearance = self.appearance;
        project.timeline.caption_style = self.appearance.style;
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some((prev_app, prev_style)) = self.prev.take() {
            project.timeline.caption_appearance = prev_app;
            project.timeline.caption_style = prev_style;
        }
    }

    fn label(&self) -> &str {
        "Set Caption Appearance"
    }

    fn is_captions_only(&self) -> bool {
        true
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// SplitCaption
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct SplitCaption {
    pub id: CaptionId,
    pub at: Time,
    right_id: CaptionId,
    prev_cue: Option<CaptionCue>,
}

impl SplitCaption {
    pub fn new(id: CaptionId, at: Time) -> Self {
        Self {
            id,
            at,
            right_id: CaptionId::new(),
            prev_cue: None,
        }
    }

    pub fn right_id(&self) -> CaptionId {
        self.right_id
    }
}

impl Command for SplitCaption {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        ensure_captions_unlocked(project)?;
        let Some(pos) = project
            .timeline
            .captions
            .iter()
            .position(|c| c.id == self.id)
        else {
            return Err(EditError::CaptionNotFound(self.id));
        };
        let orig = project.timeline.captions[pos].clone();
        if self.at <= orig.start || self.at >= orig.end {
            return Err(EditError::InvalidEdit(
                "split point must be strictly inside caption bounds",
            ));
        }

        let (left_text, right_text, left_words, right_words) = split_cue_contents(&orig, self.at);
        let left = CaptionCue {
            id: orig.id,
            start: orig.start,
            end: self.at,
            text: left_text,
            words: left_words,
        };
        let right = CaptionCue {
            id: self.right_id,
            start: self.at,
            end: orig.end,
            text: right_text,
            words: right_words,
        };

        self.prev_cue = Some(orig);
        project.timeline.captions[pos] = left;
        project.timeline.captions.push(right);
        sort_captions(&mut project.timeline.captions);
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(orig) = self.prev_cue.take() {
            project.timeline.captions.retain(|c| c.id != self.right_id);
            if let Some(slot) = project
                .timeline
                .captions
                .iter_mut()
                .find(|c| c.id == orig.id)
            {
                *slot = orig;
            } else {
                project.timeline.captions.push(orig);
            }
            sort_captions(&mut project.timeline.captions);
        }
    }

    fn label(&self) -> &str {
        "Split Caption"
    }

    fn is_captions_only(&self) -> bool {
        true
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

fn split_cue_contents(
    cue: &CaptionCue,
    at: Time,
) -> (String, String, Vec<CaptionWord>, Vec<CaptionWord>) {
    if !cue.words.is_empty() {
        let mut left_words = Vec::new();
        let mut right_words = Vec::new();
        for w in &cue.words {
            let mid = Time(w.start.0.saturating_add(w.end.0) / 2);
            if mid < at {
                let mut lw = w.clone();
                lw.end = lw.end.min(at).max(lw.start);
                left_words.push(lw);
            } else {
                let mut rw = w.clone();
                rw.start = rw.start.max(at).min(rw.end);
                right_words.push(rw);
            }
        }
        if left_words.is_empty() && right_words.len() > 1 {
            let mut moved = right_words.remove(0);
            moved.start = cue.start;
            moved.end = at;
            left_words.push(moved);
        } else if right_words.is_empty()
            && left_words.len() > 1
            && let Some(mut moved) = left_words.pop()
        {
            moved.start = at;
            moved.end = cue.end;
            right_words.push(moved);
        }
        if !left_words.is_empty() && !right_words.is_empty() {
            let lt = left_words
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let rt = right_words
                .iter()
                .map(|w| w.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            return (lt, rt, left_words, right_words);
        }
    }

    let words: Vec<&str> = cue.text.split_whitespace().collect();
    if words.len() >= 2 {
        let total = cue.end.0.saturating_sub(cue.start.0).max(1);
        let rel = at.0.saturating_sub(cue.start.0).clamp(0, total);
        let frac = rel as f64 / total as f64;
        let split_idx = ((words.len() as f64 * frac).round() as usize).clamp(1, words.len() - 1);
        let lt = words[..split_idx].join(" ");
        let rt = words[split_idx..].join(" ");
        return (lt, rt, Vec::new(), Vec::new());
    }

    (cue.text.clone(), cue.text.clone(), Vec::new(), Vec::new())
}

// ---------------------------------------------------------------------------
// MergeCaptions
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct MergeCaptions {
    pub first_id: CaptionId,
    pub second_id: CaptionId,
    prev: Option<(CaptionCue, CaptionCue)>,
}

impl MergeCaptions {
    pub fn new(first_id: CaptionId, second_id: CaptionId) -> Self {
        Self {
            first_id,
            second_id,
            prev: None,
        }
    }
}

impl Command for MergeCaptions {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        ensure_captions_unlocked(project)?;
        if self.first_id == self.second_id {
            return Err(EditError::InvalidEdit("cannot merge a caption with itself"));
        }
        let Some(p1) = project
            .timeline
            .captions
            .iter()
            .position(|c| c.id == self.first_id)
        else {
            return Err(EditError::CaptionNotFound(self.first_id));
        };
        let Some(p2) = project
            .timeline
            .captions
            .iter()
            .position(|c| c.id == self.second_id)
        else {
            return Err(EditError::CaptionNotFound(self.second_id));
        };

        let c1 = project.timeline.captions[p1].clone();
        let c2 = project.timeline.captions[p2].clone();
        let (earlier, later) = if (c1.start, c1.end) <= (c2.start, c2.end) {
            (&c1, &c2)
        } else {
            (&c2, &c1)
        };
        let merged_text = match (earlier.text.trim(), later.text.trim()) {
            ("", b) => b.to_string(),
            (a, "") => a.to_string(),
            (a, b) => format!("{a} {b}"),
        };
        let merged_words = if !earlier.words.is_empty() && !later.words.is_empty() {
            let mut w = earlier.words.clone();
            w.extend(later.words.iter().cloned());
            w
        } else {
            Vec::new()
        };
        let merged = CaptionCue {
            id: self.first_id,
            start: earlier.start.min(later.start),
            end: earlier.end.max(later.end),
            text: merged_text,
            words: merged_words,
        };

        self.prev = Some((c1, c2));
        project.timeline.captions.retain(|c| c.id != self.second_id);
        if let Some(slot) = project
            .timeline
            .captions
            .iter_mut()
            .find(|c| c.id == self.first_id)
        {
            *slot = merged;
        }
        sort_captions(&mut project.timeline.captions);
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some((c1, c2)) = self.prev.take() {
            project
                .timeline
                .captions
                .retain(|c| c.id != c1.id && c.id != c2.id);
            project.timeline.captions.push(c1);
            project.timeline.captions.push(c2);
            sort_captions(&mut project.timeline.captions);
        }
    }

    fn label(&self) -> &str {
        "Merge Captions"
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

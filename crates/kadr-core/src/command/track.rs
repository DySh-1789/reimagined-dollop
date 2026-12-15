use super::{Command, EditError};
use crate::clip::ClipId;
use crate::marker::Marker;
use crate::project::{Project, SequenceSettings};
use crate::timeline::{Track, TrackId, TrackKind};
use std::collections::BTreeSet;

// ---------------------------------------------------------------------------
// AddTrack / RemoveTrack / SetTrackFlags / SetSequenceSettings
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

#[derive(Debug)]
pub struct SetSequenceSettings {
    pub settings: SequenceSettings,
    prev_settings: Option<SequenceSettings>,
}

impl SetSequenceSettings {
    pub fn new(settings: SequenceSettings) -> Self {
        Self {
            settings,
            prev_settings: None,
        }
    }
}

impl Command for SetSequenceSettings {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        self.settings
            .validate()
            .map_err(EditError::ProjectValidation)?;
        if self.prev_settings.is_none() {
            self.prev_settings = Some(project.settings.clone());
        }
        project.settings = self.settings.clone();
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(prev) = self.prev_settings.take() {
            project.settings = prev;
        }
    }

    fn label(&self) -> &str {
        "Change Sequence Settings"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

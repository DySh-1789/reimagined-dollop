use crate::clip::{Clip, ClipId, LinkId};
use crate::media::MediaPool;
use crate::time::Time;
use crate::transition::{Transition, TransitionId, TransitionKind};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TrackId(pub Uuid);

impl TrackId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for TrackId {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TrackKind {
    Video,
    Audio,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: TrackId,
    pub name: String,
    pub kind: TrackKind,
    pub clips: Vec<Clip>,
    pub transitions: Vec<Transition>,
    pub muted: bool,
    pub locked: bool,
    pub solo: bool,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ValidationError {
    #[error("clip {0:?} has non-positive duration")]
    NonPositiveClipDuration(ClipId),
    #[error("clip {0:?} has negative timeline_start or source_in")]
    NegativeTimestamp(ClipId),
    #[error("clip {0:?} has non-positive speed")]
    InvalidSpeed(ClipId),
    #[error("clip {0:?} references missing media asset")]
    MissingMedia(ClipId),
    #[error("clip {0:?} has incompatible stream kind for track")]
    IncompatibleMediaKind(ClipId),
    #[error("clip {0:?} exceeds source asset duration")]
    ExceedsMediaDuration(ClipId),
    #[error("clips {0:?} and {1:?} are out of order or overlap")]
    ClipOverlap(ClipId, ClipId),
    #[error("transition {0:?} has non-positive duration")]
    NonPositiveTransitionDuration(TransitionId),
    #[error("transition {0:?} does not reference adjacent clips on the track")]
    TransitionNotAdjacent(TransitionId),
    #[error("transition {0:?} lacks sufficient source handles or clip duration")]
    InsufficientTransitionHandles(TransitionId),
    #[error("transitions {0:?} and {1:?} overlap or duplicate a junction")]
    TransitionOverlap(TransitionId, TransitionId),
}

impl Track {
    pub fn new(name: impl Into<String>, kind: TrackKind) -> Self {
        Self {
            id: TrackId::new(),
            name: name.into(),
            kind,
            clips: Vec::new(),
            transitions: Vec::new(),
            muted: false,
            locked: false,
            solo: false,
        }
    }

    pub fn duration(&self) -> Time {
        self.clips
            .iter()
            .map(Clip::timeline_end)
            .max()
            .unwrap_or(Time::ZERO)
    }

    pub fn find_clip(&self, id: ClipId) -> Option<&Clip> {
        self.clips.iter().find(|c| c.id == id)
    }

    pub fn find_clip_mut(&mut self, id: ClipId) -> Option<&mut Clip> {
        self.clips.iter_mut().find(|c| c.id == id)
    }

    pub fn sort_clips(&mut self) {
        self.clips.sort_by_key(|c| c.timeline_start);
    }

    pub fn validate(&self, pool: &MediaPool) -> Result<(), ValidationError> {
        for (i, clip) in self.clips.iter().enumerate() {
            if clip.duration.0 <= 0 {
                return Err(ValidationError::NonPositiveClipDuration(clip.id));
            }
            if clip.timeline_start.0 < 0 || clip.source_in.0 < 0 {
                return Err(ValidationError::NegativeTimestamp(clip.id));
            }
            if clip.speed.num <= 0 || clip.speed.den <= 0 {
                return Err(ValidationError::InvalidSpeed(clip.id));
            }
            let asset = pool
                .get(clip.source)
                .ok_or(ValidationError::MissingMedia(clip.id))?;
            match self.kind {
                TrackKind::Video if asset.video.is_none() => {
                    return Err(ValidationError::IncompatibleMediaKind(clip.id));
                }
                TrackKind::Audio if asset.audio.is_none() => {
                    return Err(ValidationError::IncompatibleMediaKind(clip.id));
                }
                _ => {}
            }
            if !asset.is_image && clip.source_end() > asset.duration {
                return Err(ValidationError::ExceedsMediaDuration(clip.id));
            }
            if i > 0 {
                let prev = &self.clips[i - 1];
                if prev.timeline_end() > clip.timeline_start {
                    return Err(ValidationError::ClipOverlap(prev.id, clip.id));
                }
            }
        }

        let mut tr_spans: Vec<(Time, Time, TransitionId)> =
            Vec::with_capacity(self.transitions.len());
        for tr in &self.transitions {
            if tr.duration.0 <= 0 {
                return Err(ValidationError::NonPositiveTransitionDuration(tr.id));
            }
            let Some(left_idx) = self.clips.iter().position(|c| c.id == tr.left) else {
                return Err(ValidationError::TransitionNotAdjacent(tr.id));
            };
            let right_idx = left_idx + 1;
            if right_idx >= self.clips.len() || self.clips[right_idx].id != tr.right {
                return Err(ValidationError::TransitionNotAdjacent(tr.id));
            }
            let left = &self.clips[left_idx];
            let right = &self.clips[right_idx];
            if left.timeline_end() != right.timeline_start {
                return Err(ValidationError::TransitionNotAdjacent(tr.id));
            }

            let left_half = tr.left_half();
            let right_half = tr.right_half();
            if left_half > left.duration || right_half > right.duration {
                return Err(ValidationError::InsufficientTransitionHandles(tr.id));
            }

            let left_asset = pool
                .get(left.source)
                .ok_or(ValidationError::MissingMedia(left.id))?;
            let right_asset = pool
                .get(right.source)
                .ok_or(ValidationError::MissingMedia(right.id))?;

            if !left_asset.is_image
                && left.source_end() + right_half.scale(left.speed) > left_asset.duration
            {
                return Err(ValidationError::InsufficientTransitionHandles(tr.id));
            }
            if !right_asset.is_image && right.source_in < left_half.scale(right.speed) {
                return Err(ValidationError::InsufficientTransitionHandles(tr.id));
            }

            let (start, end) = tr.span_at_junction(left.timeline_end());
            tr_spans.push((start, end, tr.id));
        }

        tr_spans.sort_by_key(|(s, _, _)| *s);
        for w in tr_spans.windows(2) {
            if w[0].1 > w[1].0 || w[0].0 == w[1].0 {
                return Err(ValidationError::TransitionOverlap(w[0].2, w[1].2));
            }
        }
        Ok(())
    }

    /// Maximum transition duration centered on the junction `left_idx | left_idx + 1`.
    pub fn max_transition_duration(&self, left_idx: usize, pool: &MediaPool) -> Option<Time> {
        let left = self.clips.get(left_idx)?;
        let right = self.clips.get(left_idx + 1)?;
        if left.timeline_end() != right.timeline_start {
            return None;
        }
        let left_asset = pool.get(left.source)?;
        let right_asset = pool.get(right.source)?;

        let mut max_left_half = left.duration;
        if !right_asset.is_image {
            let right_pre_handle = right.source_in.div_rational(right.speed);
            max_left_half = max_left_half.min(right_pre_handle);
        }

        let mut max_right_half = right.duration;
        if !left_asset.is_image {
            let left_post_handle = left_asset
                .duration
                .saturating_sub(left.source_end())
                .div_rational(left.speed);
            max_right_half = max_right_half.min(left_post_handle);
        }

        let half = max_left_half.min(max_right_half);
        let max_dur = Time(half.0.saturating_mul(2));
        (max_dur.0 > 0).then_some(max_dur)
    }

    pub fn remove_broken_transitions(&mut self) {
        let clips = &self.clips;
        self.transitions.retain(|tr| {
            if let Some(li) = clips.iter().position(|c| c.id == tr.left)
                && let Some(right) = clips.get(li + 1)
            {
                return right.id == tr.right && clips[li].timeline_end() == right.timeline_start;
            }
            false
        });
    }
}

#[derive(Clone, Debug)]
pub enum ActiveVideoSource<'a> {
    Single {
        clip: &'a Clip,
        source_time: Time,
    },
    Transition {
        left_clip: &'a Clip,
        left_source_time: Time,
        right_clip: &'a Clip,
        right_source_time: Time,
        progress: f32,
        kind: TransitionKind,
    },
}

#[derive(Clone, Debug)]
pub struct ActiveVideoLayer<'a> {
    pub track_id: TrackId,
    pub source: ActiveVideoSource<'a>,
}

#[derive(Clone, Debug)]
pub struct ActiveAudioClip<'a> {
    pub track_id: TrackId,
    pub clip: &'a Clip,
    pub source_time: Time,
    pub crossfade_gain: f32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Timeline {
    /// Bottom-to-top order: `video_tracks[0]` is `V1` (base layer).
    pub video_tracks: Vec<Track>,
    pub audio_tracks: Vec<Track>,
}

impl Timeline {
    pub fn duration(&self) -> Time {
        self.video_tracks
            .iter()
            .chain(self.audio_tracks.iter())
            .map(Track::duration)
            .max()
            .unwrap_or(Time::ZERO)
    }

    pub fn all_tracks(&self) -> impl Iterator<Item = &Track> {
        self.video_tracks.iter().chain(self.audio_tracks.iter())
    }

    pub fn all_tracks_mut(&mut self) -> impl Iterator<Item = &mut Track> {
        self.video_tracks
            .iter_mut()
            .chain(self.audio_tracks.iter_mut())
    }

    pub fn find_track(&self, id: TrackId) -> Option<&Track> {
        self.all_tracks().find(|t| t.id == id)
    }

    pub fn find_track_mut(&mut self, id: TrackId) -> Option<&mut Track> {
        self.all_tracks_mut().find(|t| t.id == id)
    }

    pub fn find_clip(&self, id: ClipId) -> Option<(&Track, &Clip)> {
        for trk in self.all_tracks() {
            if let Some(c) = trk.find_clip(id) {
                return Some((trk, c));
            }
        }
        None
    }

    pub fn linked_clip_ids(&self, link: LinkId) -> Vec<(TrackId, ClipId)> {
        let mut out = Vec::new();
        for trk in self.all_tracks() {
            for c in &trk.clips {
                if c.link == Some(link) {
                    out.push((trk.id, c.id));
                }
            }
        }
        out
    }

    pub fn validate(&self, pool: &MediaPool) -> Result<(), ValidationError> {
        for trk in self.all_tracks() {
            trk.validate(pool)?;
        }
        Ok(())
    }

    /// Returns active video layers in bottom-to-top compositing order (`V1` -> `V2` -> ...).
    pub fn active_video_layers_at(&self, t: Time) -> Vec<ActiveVideoLayer<'_>> {
        let any_solo = self.video_tracks.iter().any(|trk| trk.solo);
        let mut layers = Vec::new();

        for trk in &self.video_tracks {
            if trk.muted || (any_solo && !trk.solo) {
                continue;
            }
            let mut matched_tr = None;
            for tr in &trk.transitions {
                if let Some(li) = trk.clips.iter().position(|c| c.id == tr.left)
                    && let Some(right) = trk.clips.get(li + 1)
                    && right.id == tr.right
                {
                    let left = &trk.clips[li];
                    let (start, end) = tr.span_at_junction(left.timeline_end());
                    if t >= start && t < end {
                        let progress =
                            ((t - start).0 as f32 / tr.duration.0 as f32).clamp(0.0, 1.0);
                        matched_tr = Some(ActiveVideoLayer {
                            track_id: trk.id,
                            source: ActiveVideoSource::Transition {
                                left_clip: left,
                                left_source_time: left.timeline_to_source(t),
                                right_clip: right,
                                right_source_time: right.timeline_to_source(t),
                                progress,
                                kind: tr.kind,
                            },
                        });
                        break;
                    }
                }
            }
            if let Some(layer) = matched_tr {
                layers.push(layer);
                continue;
            }
            if let Some(clip) = trk.clips.iter().find(|c| c.contains(t)) {
                layers.push(ActiveVideoLayer {
                    track_id: trk.id,
                    source: ActiveVideoSource::Single {
                        clip,
                        source_time: clip.timeline_to_source(t),
                    },
                });
            }
        }

        layers
    }

    /// Returns active audio clips at timestamp `t` (respecting mute/solo and crossfades).
    pub fn active_audio_clips_at(&self, t: Time) -> Vec<ActiveAudioClip<'_>> {
        let any_solo = self.audio_tracks.iter().any(|trk| trk.solo);
        let mut out = Vec::new();

        for trk in &self.audio_tracks {
            if trk.muted || (any_solo && !trk.solo) {
                continue;
            }
            let mut matched_tr = false;
            for tr in &trk.transitions {
                if let Some(li) = trk.clips.iter().position(|c| c.id == tr.left)
                    && let Some(right) = trk.clips.get(li + 1)
                    && right.id == tr.right
                {
                    let left = &trk.clips[li];
                    let (start, end) = tr.span_at_junction(left.timeline_end());
                    if t >= start && t < end {
                        let p = ((t - start).0 as f32 / tr.duration.0 as f32).clamp(0.0, 1.0);
                        out.push(ActiveAudioClip {
                            track_id: trk.id,
                            clip: left,
                            source_time: left.timeline_to_source(t),
                            crossfade_gain: (1.0 - p).sqrt(),
                        });
                        out.push(ActiveAudioClip {
                            track_id: trk.id,
                            clip: right,
                            source_time: right.timeline_to_source(t),
                            crossfade_gain: p.sqrt(),
                        });
                        matched_tr = true;
                        break;
                    }
                }
            }
            if !matched_tr && let Some(clip) = trk.clips.iter().find(|c| c.contains(t)) {
                out.push(ActiveAudioClip {
                    track_id: trk.id,
                    clip,
                    source_time: clip.timeline_to_source(t),
                    crossfade_gain: 1.0,
                });
            }
        }
        out
    }

    /// Returns audible audio tracks respecting mute and solo.
    pub fn audible_audio_tracks(&self) -> impl Iterator<Item = &Track> {
        let any_solo = self.audio_tracks.iter().any(|trk| trk.solo);
        self.audio_tracks
            .iter()
            .filter(move |trk| !trk.muted && (!any_solo || trk.solo))
    }

    /// Returns visible video tracks respecting mute and solo.
    pub fn visible_video_tracks(&self) -> impl Iterator<Item = &Track> {
        let any_solo = self.video_tracks.iter().any(|trk| trk.solo);
        self.video_tracks
            .iter()
            .filter(move |trk| !trk.muted && (!any_solo || trk.solo))
    }
}

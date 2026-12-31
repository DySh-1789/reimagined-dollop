use crate::clip::{Clip, ClipId, LinkId};
use crate::media::MediaPool;
use crate::time::Time;
use crate::titles::TitleOverlay;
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
    #[error("clip {0:?} has overflowing timestamp or duration")]
    TimestampOverflow(ClipId),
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
    #[error("marker {0:?} has negative timestamp")]
    InvalidMarkerTimestamp(crate::marker::MarkerId),
    #[error("duplicate marker id {0:?}")]
    DuplicateMarkerId(crate::marker::MarkerId),
    #[error("marker {0:?} references missing clip {1:?}")]
    OrphanClipMarker(crate::marker::MarkerId, ClipId),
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

    #[inline]
    pub fn duration(&self) -> Time {
        self.clips
            .last()
            .map(Clip::timeline_end)
            .unwrap_or(Time::ZERO)
    }

    /// Returns the index of the clip covering `t` in `O(log C)` time (clips are sorted and non-overlapping).
    #[inline]
    pub fn clip_index_at(&self, t: Time) -> Option<usize> {
        let pos = self.clips.partition_point(|c| c.timeline_start <= t);
        if pos == 0 {
            return None;
        }
        let idx = pos - 1;
        if self.clips[idx].contains(t) {
            Some(idx)
        } else {
            None
        }
    }

    /// Returns the half-open slice index range `start_idx..end_idx` of clips overlapping `[t_start, t_end)`.
    #[inline]
    pub fn visible_clip_range(&self, t_start: Time, t_end: Time) -> std::ops::Range<usize> {
        let first = self.clips.partition_point(|c| c.timeline_end() <= t_start);
        let last = self.clips.partition_point(|c| c.timeline_start < t_end);
        first..last.max(first)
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

    /// Sorts transitions by their resolved start timestamp on the timeline.
    pub fn sort_transitions(&mut self) {
        let clips = &self.clips;
        self.transitions.sort_by_key(|tr| {
            clips
                .iter()
                .find(|c| c.id == tr.left)
                .map(|left| tr.span_at_junction(left.timeline_end()).0)
                .unwrap_or(Time::from_ticks(i64::MAX))
        });
    }

    #[inline]
    fn clip_end_map(&self) -> std::collections::HashMap<ClipId, Time> {
        let mut map = std::collections::HashMap::with_capacity(self.clips.len());
        for c in &self.clips {
            map.entry(c.id).or_insert_with(|| c.timeline_end());
        }
        map
    }

    #[inline]
    fn transition_start_with(
        tr: &Transition,
        clip_ends: &std::collections::HashMap<ClipId, Time>,
    ) -> Option<Time> {
        let left_end = *clip_ends.get(&tr.left)?;
        Some(tr.span_at_junction(left_end).0)
    }

    /// Matches a transition spanning `t` at either junction adjacent to `clip_idx`.
    /// Uses binary search over `self.transitions` when sorted by start timestamp and
    /// safely falls back to a linear scan otherwise.
    fn active_transition_at<'a>(
        &'a self,
        clip_idx: usize,
        t: Time,
    ) -> Option<(&'a Clip, &'a Clip, &'a Transition, Time)> {
        if self.transitions.is_empty() {
            return None;
        }
        let clip = &self.clips[clip_idx];
        let match_pair =
            |tr: &'a Transition| -> Option<(&'a Clip, &'a Clip, &'a Transition, Time)> {
                if tr.duration.0 <= 0 {
                    return None;
                }
                let (left, right) = if clip_idx > 0
                    && tr.left == self.clips[clip_idx - 1].id
                    && tr.right == clip.id
                {
                    (&self.clips[clip_idx - 1], clip)
                } else if clip_idx + 1 < self.clips.len()
                    && tr.left == clip.id
                    && tr.right == self.clips[clip_idx + 1].id
                {
                    (clip, &self.clips[clip_idx + 1])
                } else {
                    return None;
                };
                let (start, end) = tr.span_at_junction(left.timeline_end());
                if t >= start && t < end {
                    Some((left, right, tr, start))
                } else {
                    None
                }
            };

        if self.transitions.len() > 8 {
            let clip_ends = self.clip_end_map();
            let mut prev_start = Time::from_ticks(i64::MIN);
            let mut sorted = true;
            for tr in &self.transitions {
                if let Some(s) = Self::transition_start_with(tr, &clip_ends) {
                    if s < prev_start {
                        sorted = false;
                        break;
                    }
                    prev_start = s;
                } else {
                    sorted = false;
                    break;
                }
            }
            if sorted {
                let pos = self.transitions.partition_point(|tr| {
                    Self::transition_start_with(tr, &clip_ends).is_some_and(|s| s <= t)
                });
                if pos > 0 {
                    if let Some(hit) = match_pair(&self.transitions[pos - 1]) {
                        return Some(hit);
                    }
                    for tr in self.transitions[..pos - 1].iter().rev() {
                        if let Some(hit) = match_pair(tr) {
                            return Some(hit);
                        }
                    }
                }
                return None;
            }
        }

        for tr in &self.transitions {
            if let Some(hit) = match_pair(tr) {
                return Some(hit);
            }
        }
        None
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
            if clip.checked_timeline_end().is_none() {
                return Err(ValidationError::TimestampOverflow(clip.id));
            }
            if !asset.is_image {
                let src_end = clip
                    .checked_source_end()
                    .ok_or(ValidationError::TimestampOverflow(clip.id))?;
                if src_end > asset.duration {
                    return Err(ValidationError::ExceedsMediaDuration(clip.id));
                }
            }
            if i > 0 {
                let prev = &self.clips[i - 1];
                let prev_end = prev
                    .checked_timeline_end()
                    .ok_or(ValidationError::TimestampOverflow(prev.id))?;
                if prev_end > clip.timeline_start {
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

            if !left_asset.is_image {
                let Some(needed_end) = left
                    .checked_source_end()
                    .and_then(|e| e.checked_add(right_half.scale(left.speed)))
                else {
                    return Err(ValidationError::InsufficientTransitionHandles(tr.id));
                };
                if needed_end > left_asset.duration {
                    return Err(ValidationError::InsufficientTransitionHandles(tr.id));
                }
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
        if left.speed.num <= 0
            || left.speed.den <= 0
            || right.speed.num <= 0
            || right.speed.den <= 0
        {
            return None;
        }
        let left_asset = pool.get(left.source)?;
        let right_asset = pool.get(right.source)?;

        let floor_div_speed = |source: Time, speed: crate::time::Rational| -> Time {
            if source.0 <= 0 {
                return Time::ZERO;
            }
            let ticks = ((source.0 as i128) * (speed.den as i128)) / (speed.num as i128);
            Time(ticks.clamp(0, i64::MAX as i128) as i64)
        };

        let mut max_left_half = left.duration;
        if !right_asset.is_image {
            let right_pre_handle = floor_div_speed(right.source_in, right.speed);
            max_left_half = max_left_half.min(right_pre_handle);
        }

        let mut max_right_half = right.duration;
        if !left_asset.is_image {
            let left_post_handle = floor_div_speed(
                left_asset.duration.saturating_sub(left.source_end()),
                left.speed,
            );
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
    /// Timeline and clip markers (`M` shortcut). Defaults to empty for v0.1.x project compatibility.
    #[serde(default)]
    pub markers: Vec<crate::marker::Marker>,
    /// Subtitles / AI-generated captions. Defaults to empty for backward compatibility.
    #[serde(default)]
    pub captions: Vec<crate::captions::CaptionCue>,
    /// Active visual style preset for rendered captions. Defaults to `Classic` for backward compatibility.
    #[serde(default)]
    pub caption_style: crate::captions::CaptionStyle,
    /// Full appearance parameters for subtitles (position, font scale, background opacity, accent color).
    #[serde(default)]
    pub caption_appearance: crate::captions::CaptionAppearance,
    /// When `true`, hides rendered captions in preview and timeline CC lane (`M` toggle).
    #[serde(default)]
    pub captions_hidden: bool,
    /// When `true`, locks the `CC` captions lane against timeline edits and ripple shifts (`L` toggle).
    #[serde(default)]
    pub captions_locked: bool,
    /// Text/title overlays rendered above video layers. Defaults to empty for backward compatibility.
    #[serde(default)]
    pub titles: Vec<TitleOverlay>,
}

impl Timeline {
    /// Returns all title overlays active at timeline timestamp `t` (`start <= t < end`).
    #[inline]
    pub fn titles_at(&self, t: Time) -> Vec<&TitleOverlay> {
        if self.titles.is_empty() {
            return Vec::new();
        }
        self.titles
            .iter()
            .filter(|title| title.is_active_at(t))
            .collect()
    }

    /// Returns the caption cue active at timeline timestamp `t` (`start <= t < end`).
    /// Uses `O(log N)` binary search when sorted by `start`, falling back to a linear scan otherwise.
    #[inline]
    pub fn caption_at(&self, t: Time) -> Option<&crate::captions::CaptionCue> {
        if self.captions.is_empty() || self.captions_hidden {
            return None;
        }
        let slice: &[crate::captions::CaptionCue] =
            if self.captions.windows(2).all(|w| w[0].start <= w[1].start) {
                let pos = self.captions.partition_point(|c| c.start <= t);
                &self.captions[..pos]
            } else {
                &self.captions
            };
        slice.iter().rev().find(|c| t >= c.start && t < c.end)
    }

    /// Returns the caption cue active at timeline timestamp `t` (`start <= t < end`).
    #[inline]
    pub fn caption_cue_at(&self, t: Time) -> Option<&crate::captions::CaptionCue> {
        self.caption_at(t)
    }

    /// Returns all caption cues active at timeline timestamp `t` (`start <= t < end`).
    #[inline]
    pub fn active_captions_at(&self, t: Time) -> Vec<&crate::captions::CaptionCue> {
        if self.captions.is_empty() || self.captions_hidden {
            return Vec::new();
        }
        let slice: &[crate::captions::CaptionCue] =
            if self.captions.windows(2).all(|w| w[0].start <= w[1].start) {
                let pos = self.captions.partition_point(|c| c.start <= t);
                &self.captions[..pos]
            } else {
                &self.captions
            };
        slice.iter().filter(|c| t >= c.start && t < c.end).collect()
    }

    /// Finds a caption cue by ID.
    pub fn find_caption(
        &self,
        id: crate::captions::CaptionId,
    ) -> Option<&crate::captions::CaptionCue> {
        self.captions.iter().find(|c| c.id == id)
    }

    /// Shifts and trims unlocked captions when timeline intervals `[start, start + dur)` are removed
    /// (e.g. `RippleDelete` or `CutSilences`).
    pub fn shift_captions_for_removed_spans(&mut self, removed_spans: &[(Time, Time)]) {
        if self.captions.is_empty() || self.captions_locked || removed_spans.is_empty() {
            return;
        }
        // Merge overlapping/adjacent removed intervals `[s, e)` in ascending order.
        let mut intervals: Vec<(Time, Time)> = removed_spans
            .iter()
            .filter(|(_, dur)| dur.0 > 0)
            .map(|&(s, dur)| (s.max(Time::ZERO), s.max(Time::ZERO).saturating_add(dur)))
            .collect();
        if intervals.is_empty() {
            return;
        }
        intervals.sort_by_key(|&(s, e)| (s, e));
        let mut merged: Vec<(Time, Time)> = Vec::with_capacity(intervals.len());
        for (s, e) in intervals {
            if let Some(last) = merged.last_mut()
                && s <= last.1
            {
                last.1 = last.1.max(e);
            } else {
                merged.push((s, e));
            }
        }

        let map_time = |t: Time| -> Time {
            let mut removed = Time::ZERO;
            for &(rs, re) in &merged {
                if t <= rs {
                    break;
                } else if t >= re {
                    removed = removed.saturating_add(re - rs);
                } else {
                    removed = removed.saturating_add(t - rs);
                    break;
                }
            }
            Time((t.0 - removed.0).max(0))
        };

        let mut next = Vec::with_capacity(self.captions.len());
        for mut cue in std::mem::take(&mut self.captions) {
            let new_start = map_time(cue.start);
            let new_end = map_time(cue.end);
            if new_end <= new_start {
                continue;
            }
            cue.start = new_start;
            cue.end = new_end;
            for w in &mut cue.words {
                w.start = map_time(w.start).clamp(new_start, new_end);
                w.end = map_time(w.end).clamp(w.start, new_end);
            }
            next.push(cue);
        }
        next.sort_by_key(|c| (c.start, c.end, c.id));
        self.captions = next;
    }

    /// Shifts unlocked captions at or after `pivot` by `delta` (positive for push-right,
    /// negative for pull-left), trimming cues that straddle a negative collapse `[pivot + delta, pivot)`.
    pub fn shift_captions_after(&mut self, pivot: Time, delta: Time) {
        if self.captions.is_empty() || self.captions_locked || delta == Time::ZERO {
            return;
        }
        if delta.0 < 0 {
            let remove_dur = Time(delta.0.saturating_neg());
            let remove_start = Time(pivot.0.saturating_sub(remove_dur.0).max(0));
            let actual_dur = pivot.saturating_sub(remove_start);
            if actual_dur.0 > 0 {
                self.shift_captions_for_removed_spans(&[(remove_start, actual_dur)]);
            }
            return;
        }
        for cue in &mut self.captions {
            if cue.start >= pivot {
                cue.shift_by(delta);
            } else if cue.end > pivot {
                cue.end = cue.end.saturating_add(delta);
                for w in &mut cue.words {
                    if w.start >= pivot {
                        w.start = w.start.saturating_add(delta);
                        w.end = w.end.saturating_add(delta);
                    } else if w.end > pivot {
                        w.end = w.end.saturating_add(delta);
                    }
                }
            }
        }
        self.captions.sort_by_key(|c| (c.start, c.end, c.id));
    }

    /// Shifts and trims title overlays when timeline intervals `[start, start + dur)` are removed.
    pub fn shift_titles_for_removed_spans(&mut self, removed_spans: &[(Time, Time)]) {
        if self.titles.is_empty() || removed_spans.is_empty() {
            return;
        }
        let mut intervals: Vec<(Time, Time)> = removed_spans
            .iter()
            .filter(|(_, dur)| dur.0 > 0)
            .map(|&(s, dur)| (s.max(Time::ZERO), s.max(Time::ZERO).saturating_add(dur)))
            .collect();
        if intervals.is_empty() {
            return;
        }
        intervals.sort_by_key(|&(s, e)| (s, e));
        let mut merged: Vec<(Time, Time)> = Vec::with_capacity(intervals.len());
        for (s, e) in intervals {
            if let Some(last) = merged.last_mut()
                && s <= last.1
            {
                last.1 = last.1.max(e);
            } else {
                merged.push((s, e));
            }
        }
        let map_time = |t: Time| -> Time {
            let mut removed = Time::ZERO;
            for &(rs, re) in &merged {
                if t <= rs {
                    break;
                } else if t >= re {
                    removed = removed.saturating_add(re.saturating_sub(rs));
                } else {
                    removed = removed.saturating_add(t.saturating_sub(rs));
                    break;
                }
            }
            Time(t.0.saturating_sub(removed.0).max(0))
        };
        let mut next = Vec::with_capacity(self.titles.len());
        for mut title in std::mem::take(&mut self.titles) {
            let old_end = title.end();
            let new_start = map_time(title.start);
            let new_end = map_time(old_end);
            if new_end <= new_start {
                continue;
            }
            title.start = new_start;
            title.duration = new_end.saturating_sub(new_start);
            next.push(title);
        }
        next.sort_by_key(|t| (t.start, t.duration, t.id));
        self.titles = next;
    }

    /// Shifts title overlays at or after `pivot` by `delta`.
    pub fn shift_titles_after(&mut self, pivot: Time, delta: Time) {
        if self.titles.is_empty() || delta == Time::ZERO {
            return;
        }
        if delta.0 < 0 {
            let remove_dur = Time(delta.0.saturating_neg());
            let remove_start = Time(pivot.0.saturating_sub(remove_dur.0).max(0));
            let actual_dur = pivot.saturating_sub(remove_start);
            if actual_dur.0 > 0 {
                self.shift_titles_for_removed_spans(&[(remove_start, actual_dur)]);
            }
            return;
        }
        for title in &mut self.titles {
            if title.start >= pivot {
                title.start = title.start.saturating_add(delta);
            } else if title.end() > pivot {
                title.duration = title.duration.saturating_add(delta);
            }
        }
        self.titles.sort_by_key(|t| (t.start, t.duration, t.id));
    }

    /// Returns sorted, deduplicated caption start and end timestamps in seconds for semantic snapping.
    pub fn caption_bounds_secs(&self) -> Vec<f64> {
        if self.captions.is_empty() || self.captions_hidden {
            return Vec::new();
        }
        let mut ticks: Vec<i64> = Vec::with_capacity(self.captions.len() * 2);
        for cue in &self.captions {
            if cue.start.0 < 0 || cue.end <= cue.start {
                continue;
            }
            ticks.push(cue.start.0);
            ticks.push(cue.end.0);
        }
        ticks.sort_unstable();
        ticks.dedup();
        ticks
            .into_iter()
            .map(|t| Time::from_ticks(t).as_secs_f64())
            .collect()
    }

    pub fn find_marker(&self, id: crate::marker::MarkerId) -> Option<&crate::marker::Marker> {
        self.markers.iter().find(|m| m.id == id)
    }

    pub fn find_marker_mut(
        &mut self,
        id: crate::marker::MarkerId,
    ) -> Option<&mut crate::marker::Marker> {
        self.markers.iter_mut().find(|m| m.id == id)
    }

    /// Resolves a marker's current timeline timestamp (`None` if attached to a clip that was
    /// removed or trimmed such that the marker lies outside the clip's visible range).
    pub fn marker_timeline_time(&self, marker: &crate::marker::Marker) -> Option<Time> {
        match marker.clip_id {
            None => Some(marker.time),
            Some(cid) => {
                let (_, clip) = self.find_clip(cid)?;
                if clip.speed.num <= 0 || clip.speed.den <= 0 {
                    return None;
                }
                if marker.time < clip.source_in || marker.time > clip.source_end() {
                    return None;
                }
                let dt = (marker.time - clip.source_in).div_rational(clip.speed);
                Some(clip.timeline_start + dt)
            }
        }
    }

    /// Returns all currently visible markers paired with their resolved timeline timestamps.
    pub fn resolved_markers(&self) -> Vec<(Time, &crate::marker::Marker)> {
        let mut out: Vec<(Time, &crate::marker::Marker)> = self
            .markers
            .iter()
            .filter_map(|m| self.marker_timeline_time(m).map(|t| (t, m)))
            .collect();
        out.sort_by_key(|(t, _)| *t);
        out
    }

    /// Removes clip-attached markers whose clip no longer exists on the timeline.
    pub fn prune_orphan_clip_markers(&mut self) {
        let existing: std::collections::HashSet<ClipId> = self
            .all_tracks()
            .flat_map(|t| t.clips.iter().map(|c| c.id))
            .collect();
        self.markers
            .retain(|m| m.clip_id.is_none_or(|cid| existing.contains(&cid)));
    }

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

    /// Builds a lookup map from each `LinkId` to all `ClipId`s sharing that link across all tracks.
    pub fn build_link_index(&self) -> std::collections::HashMap<LinkId, Vec<ClipId>> {
        let mut index: std::collections::HashMap<LinkId, Vec<ClipId>> =
            std::collections::HashMap::new();
        for trk in self.all_tracks() {
            for clip in &trk.clips {
                if let Some(link) = clip.link {
                    index.entry(link).or_default().push(clip.id);
                }
            }
        }
        index
    }

    pub fn validate(&self, pool: &MediaPool) -> Result<(), ValidationError> {
        if self.markers.is_empty() {
            let empty = std::collections::HashSet::new();
            return self.validate_with_clips(pool, &empty);
        }
        let existing_clips: std::collections::HashSet<ClipId> = self
            .all_tracks()
            .flat_map(|t| t.clips.iter().map(|c| c.id))
            .collect();
        self.validate_with_clips(pool, &existing_clips)
    }

    pub(crate) fn validate_with_clips(
        &self,
        pool: &MediaPool,
        existing_clips: &std::collections::HashSet<ClipId>,
    ) -> Result<(), ValidationError> {
        for trk in self.all_tracks() {
            trk.validate(pool)?;
        }
        if !self.markers.is_empty() {
            let mut seen_markers = std::collections::HashSet::with_capacity(self.markers.len());
            for m in &self.markers {
                if m.time.0 < 0 {
                    return Err(ValidationError::InvalidMarkerTimestamp(m.id));
                }
                if !seen_markers.insert(m.id) {
                    return Err(ValidationError::DuplicateMarkerId(m.id));
                }
                if let Some(cid) = m.clip_id
                    && !existing_clips.contains(&cid)
                {
                    return Err(ValidationError::OrphanClipMarker(m.id, cid));
                }
            }
        }
        Ok(())
    }

    /// Returns active video layers in bottom-to-top compositing order (`V1` -> `V2` -> ...).
    /// Runs in `O(log C)` per track using binary search over sorted clips.
    pub fn active_video_layers_at(&self, t: Time) -> Vec<ActiveVideoLayer<'_>> {
        let any_solo = self.video_tracks.iter().any(|trk| trk.solo);
        let mut layers = Vec::with_capacity(self.video_tracks.len());

        for trk in &self.video_tracks {
            if trk.muted || (any_solo && !trk.solo) {
                continue;
            }
            let Some(idx) = trk.clip_index_at(t) else {
                continue;
            };
            let clip = &trk.clips[idx];

            if let Some((left, right, tr, start)) = trk.active_transition_at(idx, t) {
                let progress = ((t - start).0 as f64 / tr.duration.0 as f64).clamp(0.0, 1.0) as f32;
                layers.push(ActiveVideoLayer {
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
                continue;
            }

            layers.push(ActiveVideoLayer {
                track_id: trk.id,
                source: ActiveVideoSource::Single {
                    clip,
                    source_time: clip.timeline_to_source(t),
                },
            });
        }

        layers
    }

    /// Returns active audio clips at timestamp `t` (respecting mute/solo and crossfades).
    /// Runs in `O(log C)` per track using binary search over sorted clips.
    pub fn active_audio_clips_at(&self, t: Time) -> Vec<ActiveAudioClip<'_>> {
        let any_solo = self.audio_tracks.iter().any(|trk| trk.solo);
        let mut out = Vec::with_capacity(self.audio_tracks.len());

        for trk in &self.audio_tracks {
            if trk.muted || (any_solo && !trk.solo) {
                continue;
            }
            let Some(idx) = trk.clip_index_at(t) else {
                continue;
            };
            let clip = &trk.clips[idx];

            if let Some((left, right, tr, start)) = trk.active_transition_at(idx, t) {
                let p = ((t - start).0 as f64 / tr.duration.0 as f64).clamp(0.0, 1.0) as f32;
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
                continue;
            }

            out.push(ActiveAudioClip {
                track_id: trk.id,
                clip,
                source_time: clip.timeline_to_source(t),
                crossfade_gain: 1.0,
            });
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

/// Returns `true` when an opaque, axis-aligned video clip completely covers the canvas
/// (`[-1, 1] x [-1, 1]` NDC) so all lower video tracks are fully occluded.
pub fn is_opaque_fullscreen_geometry(
    clip: &Clip,
    asset: &crate::media::MediaAsset,
    settings: &crate::project::SequenceSettings,
) -> bool {
    if clip.opacity < 1.0 - 1e-4 || asset.is_image {
        return false;
    }
    if clip.transform.rotation_deg.abs() > 1e-3 {
        return false;
    }
    let kf = &clip.keyframes;
    if !kf.opacity.is_empty()
        || !kf.scale_x.is_empty()
        || !kf.scale_y.is_empty()
        || !kf.pos_x.is_empty()
        || !kf.pos_y.is_empty()
        || !kf.rotation_deg.is_empty()
    {
        return false;
    }
    let eff = clip.effects_params();
    if eff.chroma_key_enabled || eff.has_crop() || eff.blend_mode != crate::clip::BlendMode::Normal
    {
        return false;
    }
    let Some(v) = &asset.video else {
        return false;
    };
    let sw = v.width.max(1) as f32;
    let sh = v.height.max(1) as f32;
    let cw = settings.width.max(1) as f32;
    let ch = settings.height.max(1) as f32;

    let base_rad = (v.rotation_deg as f32).to_radians();
    let cos_b = base_rad.cos().abs();
    let sin_b = base_rad.sin().abs();
    let base_w = sw * cos_b + sh * sin_b;
    let base_h = sw * sin_b + sh * cos_b;
    let fit = (cw / base_w.max(1.0)).min(ch / base_h.max(1.0));

    let half_ndc_x = (base_w * fit * clip.transform.scale_x.abs()) / cw;
    let half_ndc_y = (base_h * fit * clip.transform.scale_y.abs()) / ch;
    half_ndc_x - clip.transform.x.abs() >= 1.0 - 1e-4
        && half_ndc_y - clip.transform.y.abs() >= 1.0 - 1e-4
}

use super::{Command, EditError};
use crate::clip::{ClipEffectsParams, ClipId, EffectInstance};
use crate::keyframes::{Easing, Keyframe, KeyframeParam};
use crate::project::Project;
use crate::time::Time;

// ---------------------------------------------------------------------------
// SetKeyframe
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct SetKeyframe {
    clip_id: ClipId,
    param: KeyframeParam,
    time: Time,
    value: f32,
    easing: Easing,
    prev_keys: Option<Vec<Keyframe>>,
}

impl SetKeyframe {
    pub fn new(
        clip_id: ClipId,
        param: KeyframeParam,
        time: Time,
        value: f32,
        easing: Easing,
    ) -> Self {
        Self {
            clip_id,
            param,
            time,
            value,
            easing,
            prev_keys: None,
        }
    }
}

impl Command for SetKeyframe {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        if !self.value.is_finite() {
            return Err(EditError::InvalidEdit("keyframe value must be finite"));
        }
        for trk in project.timeline.all_tracks_mut() {
            let locked = trk.locked;
            let trk_id = trk.id;
            if let Some(clip) = trk.find_clip_mut(self.clip_id) {
                if locked {
                    return Err(EditError::TrackLocked(trk_id));
                }
                let track = clip.keyframes.track_mut(self.param);
                if self.prev_keys.is_none() {
                    self.prev_keys = Some(track.keys.clone());
                }
                track.set(self.time, self.value, self.easing);
                return Ok(());
            }
        }
        Err(EditError::ClipNotFound(self.clip_id))
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(prev) = self.prev_keys.take() {
            for trk in project.timeline.all_tracks_mut() {
                if let Some(clip) = trk.find_clip_mut(self.clip_id) {
                    clip.keyframes.track_mut(self.param).keys = prev;
                    return;
                }
            }
        }
    }

    fn label(&self) -> &str {
        "Set Keyframe"
    }

    fn is_clip_props_only(&self) -> bool {
        true
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// RemoveKeyframe
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct RemoveKeyframe {
    clip_id: ClipId,
    param: KeyframeParam,
    time: Time,
    prev_keys: Option<Vec<Keyframe>>,
}

impl RemoveKeyframe {
    pub fn new(clip_id: ClipId, param: KeyframeParam, time: Time) -> Self {
        Self {
            clip_id,
            param,
            time,
            prev_keys: None,
        }
    }
}

impl Command for RemoveKeyframe {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        for trk in project.timeline.all_tracks_mut() {
            let locked = trk.locked;
            let trk_id = trk.id;
            if let Some(clip) = trk.find_clip_mut(self.clip_id) {
                if locked {
                    return Err(EditError::TrackLocked(trk_id));
                }
                let track = clip.keyframes.track_mut(self.param);
                if self.prev_keys.is_none() {
                    self.prev_keys = Some(track.keys.clone());
                }
                track.remove(self.time);
                return Ok(());
            }
        }
        Err(EditError::ClipNotFound(self.clip_id))
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(prev) = self.prev_keys.take() {
            for trk in project.timeline.all_tracks_mut() {
                if let Some(clip) = trk.find_clip_mut(self.clip_id) {
                    clip.keyframes.track_mut(self.param).keys = prev;
                    return;
                }
            }
        }
    }

    fn label(&self) -> &str {
        "Remove Keyframe"
    }

    fn is_clip_props_only(&self) -> bool {
        true
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// ClearKeyframes
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct ClearKeyframes {
    clip_id: ClipId,
    param: KeyframeParam,
    prev_keys: Option<Vec<Keyframe>>,
}

impl ClearKeyframes {
    pub fn new(clip_id: ClipId, param: KeyframeParam) -> Self {
        Self {
            clip_id,
            param,
            prev_keys: None,
        }
    }
}

impl Command for ClearKeyframes {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        for trk in project.timeline.all_tracks_mut() {
            let locked = trk.locked;
            let trk_id = trk.id;
            if let Some(clip) = trk.find_clip_mut(self.clip_id) {
                if locked {
                    return Err(EditError::TrackLocked(trk_id));
                }
                let track = clip.keyframes.track_mut(self.param);
                if self.prev_keys.is_none() {
                    self.prev_keys = Some(track.keys.clone());
                }
                track.clear();
                return Ok(());
            }
        }
        Err(EditError::ClipNotFound(self.clip_id))
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(prev) = self.prev_keys.take() {
            for trk in project.timeline.all_tracks_mut() {
                if let Some(clip) = trk.find_clip_mut(self.clip_id) {
                    clip.keyframes.track_mut(self.param).keys = prev;
                    return;
                }
            }
        }
    }

    fn label(&self) -> &str {
        "Clear Keyframes"
    }

    fn is_clip_props_only(&self) -> bool {
        true
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// SetClipEffects
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct SetClipEffects {
    clip_id: ClipId,
    new_effects: ClipEffectsParams,
    prev_effects: Option<Vec<EffectInstance>>,
    applied_effects: Option<Vec<EffectInstance>>,
}

impl SetClipEffects {
    pub fn new(clip_id: ClipId, effects: ClipEffectsParams) -> Self {
        Self {
            clip_id,
            new_effects: effects,
            prev_effects: None,
            applied_effects: None,
        }
    }
}

impl Command for SetClipEffects {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        for trk in project.timeline.all_tracks_mut() {
            let locked = trk.locked;
            let trk_id = trk.id;
            if let Some(clip) = trk.find_clip_mut(self.clip_id) {
                if locked {
                    return Err(EditError::TrackLocked(trk_id));
                }
                if self.prev_effects.is_none() {
                    self.prev_effects = Some(clip.effects.clone());
                }
                if let Some(cached) = &self.applied_effects {
                    clip.effects = cached.clone();
                    return Ok(());
                }
                let sanitize = |v: f32, fallback: f32| if v.is_finite() { v } else { fallback };
                let cur = clip.effects_params();
                let sanitized = ClipEffectsParams {
                    vignette: sanitize(self.new_effects.vignette, cur.vignette).clamp(0.0, 1.0),
                    temperature: sanitize(self.new_effects.temperature, cur.temperature)
                        .clamp(-1.0, 1.0),
                    tint: sanitize(self.new_effects.tint, cur.tint).clamp(-1.0, 1.0),
                    chroma_key_enabled: self.new_effects.chroma_key_enabled,
                    chroma_key_rgb: [
                        sanitize(self.new_effects.chroma_key_rgb[0], cur.chroma_key_rgb[0])
                            .clamp(0.0, 1.0),
                        sanitize(self.new_effects.chroma_key_rgb[1], cur.chroma_key_rgb[1])
                            .clamp(0.0, 1.0),
                        sanitize(self.new_effects.chroma_key_rgb[2], cur.chroma_key_rgb[2])
                            .clamp(0.0, 1.0),
                    ],
                    chroma_key_similarity: sanitize(
                        self.new_effects.chroma_key_similarity,
                        cur.chroma_key_similarity,
                    )
                    .clamp(0.0, 1.0),
                    chroma_key_smoothness: sanitize(
                        self.new_effects.chroma_key_smoothness,
                        cur.chroma_key_smoothness,
                    )
                    .clamp(0.0, 1.0),
                };
                clip.set_effects_params(sanitized);
                self.applied_effects = Some(clip.effects.clone());
                return Ok(());
            }
        }
        Err(EditError::ClipNotFound(self.clip_id))
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(prev) = self.prev_effects.take() {
            for trk in project.timeline.all_tracks_mut() {
                if let Some(clip) = trk.find_clip_mut(self.clip_id) {
                    clip.effects = prev;
                    return;
                }
            }
        }
    }

    fn label(&self) -> &str {
        "Edit Clip Effects"
    }

    fn is_clip_props_only(&self) -> bool {
        true
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

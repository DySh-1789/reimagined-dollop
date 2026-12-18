use super::{Command, EditError, ensure_unlocked};
use crate::clip::{
    Clip, ClipAudio, ClipAudioDsp, ClipEffectsParams, ClipId, EffectInstance, Transform,
};
use crate::keyframes::{ClipKeyframes, Easing, Keyframe, KeyframeParam};
use crate::project::Project;
use crate::time::Time;
use crate::timeline::TrackId;
use serde::{Deserialize, Serialize};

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
        if self.time.0 < 0 {
            return Err(EditError::InvalidEdit(
                "keyframe timestamp cannot be negative",
            ));
        }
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

#[inline]
fn sanitize_f32(v: f32, fallback: f32, default: f32) -> f32 {
    if v.is_finite() {
        v
    } else if fallback.is_finite() {
        fallback
    } else {
        default
    }
}

fn sanitize_effects_params(new: ClipEffectsParams, cur: ClipEffectsParams) -> ClipEffectsParams {
    let def = ClipEffectsParams::default();
    ClipEffectsParams {
        vignette: sanitize_f32(new.vignette, cur.vignette, def.vignette).clamp(0.0, 1.0),
        temperature: sanitize_f32(new.temperature, cur.temperature, def.temperature)
            .clamp(-1.0, 1.0),
        tint: sanitize_f32(new.tint, cur.tint, def.tint).clamp(-1.0, 1.0),
        chroma_key_enabled: new.chroma_key_enabled,
        chroma_key_rgb: [
            sanitize_f32(
                new.chroma_key_rgb[0],
                cur.chroma_key_rgb[0],
                def.chroma_key_rgb[0],
            )
            .clamp(0.0, 1.0),
            sanitize_f32(
                new.chroma_key_rgb[1],
                cur.chroma_key_rgb[1],
                def.chroma_key_rgb[1],
            )
            .clamp(0.0, 1.0),
            sanitize_f32(
                new.chroma_key_rgb[2],
                cur.chroma_key_rgb[2],
                def.chroma_key_rgb[2],
            )
            .clamp(0.0, 1.0),
        ],
        chroma_key_similarity: sanitize_f32(
            new.chroma_key_similarity,
            cur.chroma_key_similarity,
            def.chroma_key_similarity,
        )
        .clamp(0.0, 1.0),
        chroma_key_smoothness: sanitize_f32(
            new.chroma_key_smoothness,
            cur.chroma_key_smoothness,
            def.chroma_key_smoothness,
        )
        .clamp(0.0, 1.0),
        crop_left: sanitize_f32(new.crop_left, cur.crop_left, def.crop_left).clamp(0.0, 1.0),
        crop_right: sanitize_f32(new.crop_right, cur.crop_right, def.crop_right).clamp(0.0, 1.0),
        crop_top: sanitize_f32(new.crop_top, cur.crop_top, def.crop_top).clamp(0.0, 1.0),
        crop_bottom: sanitize_f32(new.crop_bottom, cur.crop_bottom, def.crop_bottom)
            .clamp(0.0, 1.0),
        flip_h: new.flip_h,
        flip_v: new.flip_v,
        hue_shift_deg: sanitize_f32(new.hue_shift_deg, cur.hue_shift_deg, def.hue_shift_deg)
            .clamp(-180.0, 180.0),
        blur_radius: sanitize_f32(new.blur_radius, cur.blur_radius, def.blur_radius)
            .clamp(0.0, 64.0),
        sharpen_amount: sanitize_f32(new.sharpen_amount, cur.sharpen_amount, def.sharpen_amount)
            .clamp(0.0, 4.0),
        lift: [
            sanitize_f32(new.lift[0], cur.lift[0], def.lift[0]).clamp(-1.0, 1.0),
            sanitize_f32(new.lift[1], cur.lift[1], def.lift[1]).clamp(-1.0, 1.0),
            sanitize_f32(new.lift[2], cur.lift[2], def.lift[2]).clamp(-1.0, 1.0),
        ],
        gamma: [
            sanitize_f32(new.gamma[0], cur.gamma[0], def.gamma[0]).clamp(0.1, 4.0),
            sanitize_f32(new.gamma[1], cur.gamma[1], def.gamma[1]).clamp(0.1, 4.0),
            sanitize_f32(new.gamma[2], cur.gamma[2], def.gamma[2]).clamp(0.1, 4.0),
        ],
        gain: [
            sanitize_f32(new.gain[0], cur.gain[0], def.gain[0]).clamp(0.0, 4.0),
            sanitize_f32(new.gain[1], cur.gain[1], def.gain[1]).clamp(0.0, 4.0),
            sanitize_f32(new.gain[2], cur.gain[2], def.gain[2]).clamp(0.0, 4.0),
        ],
        blend_mode: new.blend_mode,
    }
}

fn sanitize_audio_dsp(new: ClipAudioDsp, cur: ClipAudioDsp) -> ClipAudioDsp {
    let def = ClipAudioDsp::default();
    ClipAudioDsp {
        low_db: sanitize_f32(new.low_db, cur.low_db, def.low_db).clamp(-24.0, 24.0),
        mid_db: sanitize_f32(new.mid_db, cur.mid_db, def.mid_db).clamp(-24.0, 24.0),
        high_db: sanitize_f32(new.high_db, cur.high_db, def.high_db).clamp(-24.0, 24.0),
        gate_threshold_db: sanitize_f32(
            new.gate_threshold_db,
            cur.gate_threshold_db,
            def.gate_threshold_db,
        )
        .clamp(-96.0, 0.0),
        comp_threshold_db: sanitize_f32(
            new.comp_threshold_db,
            cur.comp_threshold_db,
            def.comp_threshold_db,
        )
        .clamp(-60.0, 0.0),
        comp_ratio: sanitize_f32(new.comp_ratio, cur.comp_ratio, def.comp_ratio).clamp(1.0, 20.0),
        fade_in: new.fade_in.max(Time::ZERO),
        fade_out: new.fade_out.max(Time::ZERO),
    }
}

fn sanitize_keyframe_track(track: &mut crate::keyframes::KeyframeTrack) {
    track.keys.retain(|k| k.value.is_finite() && k.time.0 >= 0);
    track.keys.sort_by_key(|k| k.time);
}

fn sanitize_keyframes(kf: &mut ClipKeyframes) {
    sanitize_keyframe_track(&mut kf.pos_x);
    sanitize_keyframe_track(&mut kf.pos_y);
    sanitize_keyframe_track(&mut kf.scale_x);
    sanitize_keyframe_track(&mut kf.scale_y);
    sanitize_keyframe_track(&mut kf.rotation_deg);
    sanitize_keyframe_track(&mut kf.opacity);
    sanitize_keyframe_track(&mut kf.brightness);
    sanitize_keyframe_track(&mut kf.contrast);
    sanitize_keyframe_track(&mut kf.saturation);
    sanitize_keyframe_track(&mut kf.volume_db);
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
                let sanitized = sanitize_effects_params(self.new_effects, clip.effects_params());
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

// ---------------------------------------------------------------------------
// SetClipAudioDsp
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct SetClipAudioDsp {
    pub track_id: TrackId,
    pub clip_id: ClipId,
    pub dsp: ClipAudioDsp,
    prev_effects: Option<Vec<EffectInstance>>,
    applied_effects: Option<Vec<EffectInstance>>,
}

impl SetClipAudioDsp {
    pub fn new(track_id: TrackId, clip_id: ClipId, dsp: ClipAudioDsp) -> Self {
        Self {
            track_id,
            clip_id,
            dsp,
            prev_effects: None,
            applied_effects: None,
        }
    }
}

impl Command for SetClipAudioDsp {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        ensure_unlocked(&project.timeline, self.track_id)?;
        let trk = project
            .timeline
            .find_track_mut(self.track_id)
            .ok_or(EditError::TrackNotFound(self.track_id))?;
        let clip = trk
            .find_clip_mut(self.clip_id)
            .ok_or(EditError::ClipNotFound(self.clip_id))?;

        if self.prev_effects.is_none() {
            self.prev_effects = Some(clip.effects.clone());
        }
        if let Some(cached) = &self.applied_effects {
            clip.effects = cached.clone();
            return Ok(());
        }

        let sanitized = sanitize_audio_dsp(self.dsp, clip.audio_dsp());
        clip.set_audio_dsp(sanitized);
        self.applied_effects = Some(clip.effects.clone());
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(prev) = self.prev_effects.take()
            && let Some(trk) = project.timeline.find_track_mut(self.track_id)
            && let Some(clip) = trk.find_clip_mut(self.clip_id)
        {
            clip.effects = prev;
        }
    }

    fn label(&self) -> &str {
        "Edit Audio DSP"
    }

    fn is_clip_props_only(&self) -> bool {
        true
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// ClipAttributesClipboard / PasteClipAttributes
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipAttributesClipboard {
    pub transform: Transform,
    pub opacity: f32,
    pub color_adjust: (f32, f32, f32),
    pub effects: ClipEffectsParams,
    pub keyframes: ClipKeyframes,
    pub audio: ClipAudio,
    pub audio_dsp: ClipAudioDsp,
}

impl ClipAttributesClipboard {
    pub fn from_clip(clip: &Clip) -> Self {
        Self {
            transform: clip.transform,
            opacity: clip.opacity,
            color_adjust: clip.color_adjust(),
            effects: clip.effects_params(),
            keyframes: clip.keyframes.clone(),
            audio: clip.audio,
            audio_dsp: clip.audio_dsp(),
        }
    }
}

#[derive(Debug)]
pub struct PasteClipAttributes {
    pub targets: Vec<(TrackId, ClipId)>,
    pub clipboard: ClipAttributesClipboard,
    pub copy_transform: bool,
    pub copy_effects: bool,
    pub copy_keyframes: bool,
    pub copy_audio: bool,
    prev_snapshots: Vec<(TrackId, ClipId, Clip)>,
    applied_snapshots: Option<Vec<(TrackId, ClipId, Clip)>>,
}

impl PasteClipAttributes {
    pub fn new(
        targets: Vec<(TrackId, ClipId)>,
        clipboard: ClipAttributesClipboard,
        copy_transform: bool,
        copy_effects: bool,
        copy_keyframes: bool,
        copy_audio: bool,
    ) -> Self {
        Self {
            targets,
            clipboard,
            copy_transform,
            copy_effects,
            copy_keyframes,
            copy_audio,
            prev_snapshots: Vec::new(),
            applied_snapshots: None,
        }
    }
}

impl Command for PasteClipAttributes {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        for &(track_id, clip_id) in &self.targets {
            ensure_unlocked(&project.timeline, track_id)?;
            let trk = project
                .timeline
                .find_track(track_id)
                .ok_or(EditError::TrackNotFound(track_id))?;
            if trk.find_clip(clip_id).is_none() {
                return Err(EditError::ClipNotFound(clip_id));
            }
        }

        if self.prev_snapshots.is_empty() {
            for &(track_id, clip_id) in &self.targets {
                if let Some(trk) = project.timeline.find_track(track_id)
                    && let Some(clip) = trk.find_clip(clip_id)
                {
                    self.prev_snapshots.push((track_id, clip_id, clip.clone()));
                }
            }
        }

        if let Some(cached) = &self.applied_snapshots {
            for (track_id, clip_id, snap) in cached {
                if let Some(trk) = project.timeline.find_track_mut(*track_id)
                    && let Some(clip) = trk.find_clip_mut(*clip_id)
                {
                    *clip = snap.clone();
                }
            }
            return Ok(());
        }

        let mut applied = Vec::with_capacity(self.targets.len());
        for &(track_id, clip_id) in &self.targets {
            if let Some(trk) = project.timeline.find_track_mut(track_id)
                && let Some(clip) = trk.find_clip_mut(clip_id)
            {
                if self.copy_transform {
                    let def_tr = Transform::default();
                    let tr = self.clipboard.transform;
                    clip.transform = Transform {
                        x: sanitize_f32(tr.x, clip.transform.x, def_tr.x),
                        y: sanitize_f32(tr.y, clip.transform.y, def_tr.y),
                        scale_x: sanitize_f32(tr.scale_x, clip.transform.scale_x, def_tr.scale_x),
                        scale_y: sanitize_f32(tr.scale_y, clip.transform.scale_y, def_tr.scale_y),
                        rotation_deg: sanitize_f32(
                            tr.rotation_deg,
                            clip.transform.rotation_deg,
                            def_tr.rotation_deg,
                        ),
                    };
                    clip.opacity =
                        sanitize_f32(self.clipboard.opacity, clip.opacity, 1.0).clamp(0.0, 1.0);
                }
                if self.copy_effects {
                    let (b, c, s) = self.clipboard.color_adjust;
                    let cur = clip.color_adjust();
                    clip.set_color_adjust(
                        sanitize_f32(b, cur.0, 0.0),
                        sanitize_f32(c, cur.1, 1.0),
                        sanitize_f32(s, cur.2, 1.0),
                    );
                    let sanitized_fx =
                        sanitize_effects_params(self.clipboard.effects, clip.effects_params());
                    clip.set_effects_params(sanitized_fx);
                }
                if self.copy_keyframes {
                    let mut sanitized_kf = self.clipboard.keyframes.clone();
                    sanitize_keyframes(&mut sanitized_kf);
                    clip.keyframes = sanitized_kf;
                }
                if self.copy_audio {
                    let def_aud = ClipAudio::default();
                    clip.audio = ClipAudio {
                        gain_db: sanitize_f32(
                            self.clipboard.audio.gain_db,
                            clip.audio.gain_db,
                            def_aud.gain_db,
                        )
                        .clamp(-96.0, 24.0),
                        pan: sanitize_f32(self.clipboard.audio.pan, clip.audio.pan, def_aud.pan)
                            .clamp(-1.0, 1.0),
                    };
                    let sanitized_dsp =
                        sanitize_audio_dsp(self.clipboard.audio_dsp, clip.audio_dsp());
                    clip.set_audio_dsp(sanitized_dsp);
                }
                applied.push((track_id, clip_id, clip.clone()));
            }
        }
        self.applied_snapshots = Some(applied);
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        for (track_id, clip_id, prev) in self.prev_snapshots.drain(..) {
            if let Some(trk) = project.timeline.find_track_mut(track_id)
                && let Some(clip) = trk.find_clip_mut(clip_id)
            {
                *clip = prev;
            }
        }
    }

    fn label(&self) -> &str {
        "Paste Clip Attributes"
    }

    fn is_clip_props_only(&self) -> bool {
        true
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

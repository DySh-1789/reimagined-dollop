use crate::keyframes::ClipKeyframes;
use crate::media::{MediaId, StreamIndex};
use crate::time::{Rational, Time};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ClipId(pub Uuid);

impl ClipId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for ClipId {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct LinkId(pub Uuid);

impl LinkId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for LinkId {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Transform {
    /// Normalized offset in canvas space (`-1.0..=1.0`, `0.0` = centered).
    pub x: f32,
    pub y: f32,
    pub scale_x: f32,
    pub scale_y: f32,
    pub rotation_deg: f32,
}

impl Default for Transform {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            rotation_deg: 0.0,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipAudio {
    pub gain_db: f32,
    pub pan: f32,
}

impl Default for ClipAudio {
    fn default() -> Self {
        Self {
            gain_db: 0.0,
            pan: 0.0,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EffectId(pub Uuid);

impl EffectId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for EffectId {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum EffectKind {
    ColorAdjust {
        /// Additive brightness `-1.0..=1.0` (default `0.0`).
        brightness: f32,
        /// Contrast multiplier `0.0..=3.0` (default `1.0`).
        contrast: f32,
        /// Saturation multiplier `0.0..=3.0` (default `1.0`).
        saturation: f32,
    },
    Vignette {
        /// Vignette intensity `0.0..=1.0` (default `0.0`).
        strength: f32,
    },
    WhiteBalance {
        /// Color temperature shift `-1.0..=1.0` (default `0.0`).
        temperature: f32,
        /// Green-magenta tint shift `-1.0..=1.0` (default `0.0`).
        tint: f32,
    },
    ChromaKey {
        /// Key color in sRGB `0.0..=1.0` (default green `[0.0, 1.0, 0.0]`).
        key_rgb: [f32; 3],
        /// Color similarity threshold `0.0..=1.0` (default `0.25`).
        similarity: f32,
        /// Edge feathering smoothness `0.0..=1.0` (default `0.10`).
        smoothness: f32,
    },
}

impl Default for EffectKind {
    fn default() -> Self {
        Self::ColorAdjust {
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
        }
    }
}

/// Aggregated non-color-adjust video effect parameters for rendering and inspector UI.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipEffectsParams {
    pub vignette: f32,
    pub temperature: f32,
    pub tint: f32,
    pub chroma_key_enabled: bool,
    pub chroma_key_rgb: [f32; 3],
    pub chroma_key_similarity: f32,
    pub chroma_key_smoothness: f32,
}

impl Default for ClipEffectsParams {
    fn default() -> Self {
        Self {
            vignette: 0.0,
            temperature: 0.0,
            tint: 0.0,
            chroma_key_enabled: false,
            chroma_key_rgb: [0.0, 1.0, 0.0],
            chroma_key_similarity: 0.25,
            chroma_key_smoothness: 0.10,
        }
    }
}

impl ClipEffectsParams {
    #[inline]
    pub fn is_default(&self) -> bool {
        self.vignette.abs() < 1e-6
            && self.temperature.abs() < 1e-6
            && self.tint.abs() < 1e-6
            && !self.chroma_key_enabled
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EffectInstance {
    pub id: EffectId,
    pub enabled: bool,
    pub kind: EffectKind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Clip {
    pub id: ClipId,
    pub source: MediaId,
    pub stream: StreamIndex,
    pub link: Option<LinkId>,
    pub timeline_start: Time,
    pub source_in: Time,
    pub duration: Time,
    pub speed: Rational,
    pub transform: Transform,
    pub opacity: f32,
    pub audio: ClipAudio,
    pub effects: Vec<EffectInstance>,
    #[serde(default)]
    pub keyframes: ClipKeyframes,
}

impl Clip {
    pub fn new(
        source: MediaId,
        stream: StreamIndex,
        timeline_start: Time,
        source_in: Time,
        duration: Time,
    ) -> Self {
        Self {
            id: ClipId::new(),
            source,
            stream,
            link: None,
            timeline_start,
            source_in,
            duration,
            speed: Rational::ONE,
            transform: Transform::default(),
            opacity: 1.0,
            audio: ClipAudio::default(),
            effects: Vec::new(),
            keyframes: ClipKeyframes::default(),
        }
    }

    pub fn timeline_end(&self) -> Time {
        self.timeline_start + self.duration
    }

    pub fn source_duration(&self) -> Time {
        self.duration.scale(self.speed)
    }

    pub fn source_end(&self) -> Time {
        self.source_in + self.source_duration()
    }

    /// Maps a timeline timestamp (including handle regions around junctions) to source time.
    pub fn timeline_to_source(&self, timeline_t: Time) -> Time {
        let dt = timeline_t - self.timeline_start;
        self.source_in + dt.scale(self.speed)
    }

    pub fn contains(&self, timeline_t: Time) -> bool {
        timeline_t >= self.timeline_start && timeline_t < self.timeline_end()
    }

    /// Evaluates animated transform at clip-local timestamp `local_t` (zero-allocation fast path).
    #[inline]
    pub fn eval_transform(&self, local_t: Time) -> Transform {
        if self.keyframes.is_empty() {
            return self.transform;
        }
        Transform {
            x: self.keyframes.pos_x.sample(local_t, self.transform.x),
            y: self.keyframes.pos_y.sample(local_t, self.transform.y),
            scale_x: self
                .keyframes
                .scale_x
                .sample(local_t, self.transform.scale_x),
            scale_y: self
                .keyframes
                .scale_y
                .sample(local_t, self.transform.scale_y),
            rotation_deg: self
                .keyframes
                .rotation_deg
                .sample(local_t, self.transform.rotation_deg),
        }
    }

    /// Evaluates animated opacity at clip-local timestamp `local_t`, clamped to `0.0..=1.0`.
    #[inline]
    pub fn eval_opacity(&self, local_t: Time) -> f32 {
        if self.keyframes.opacity.is_empty() {
            self.opacity.clamp(0.0, 1.0)
        } else {
            self.keyframes
                .opacity
                .sample(local_t, self.opacity)
                .clamp(0.0, 1.0)
        }
    }

    /// Evaluates animated `(brightness, contrast, saturation)` at clip-local timestamp `local_t`.
    #[inline]
    pub fn eval_color_adjust(&self, local_t: Time) -> (f32, f32, f32) {
        let (b, c, s) = self.color_adjust();
        if self.keyframes.brightness.is_empty()
            && self.keyframes.contrast.is_empty()
            && self.keyframes.saturation.is_empty()
        {
            return (b, c, s);
        }
        (
            self.keyframes.brightness.sample(local_t, b),
            self.keyframes.contrast.sample(local_t, c),
            self.keyframes.saturation.sample(local_t, s),
        )
    }

    /// Evaluates animated audio gain (dB) at clip-local timestamp `local_t` without allocations.
    #[inline]
    pub fn eval_gain_db(&self, local_t: Time) -> f32 {
        if self.keyframes.volume_db.is_empty() {
            self.audio.gain_db
        } else {
            self.keyframes
                .volume_db
                .sample(local_t, self.audio.gain_db)
                .clamp(-96.0, 24.0)
        }
    }

    /// Returns `(brightness, contrast, saturation)` from the first enabled `ColorAdjust` effect, or defaults.
    #[inline]
    pub fn color_adjust(&self) -> (f32, f32, f32) {
        if self.effects.is_empty() {
            return (0.0, 1.0, 1.0);
        }
        for eff in &self.effects {
            if eff.enabled
                && let EffectKind::ColorAdjust {
                    brightness,
                    contrast,
                    saturation,
                } = eff.kind
            {
                return (brightness, contrast, saturation);
            }
        }
        (0.0, 1.0, 1.0)
    }

    /// Updates or inserts the primary `ColorAdjust` effect without clobbering unrelated effects.
    pub fn set_color_adjust(&mut self, brightness: f32, contrast: f32, saturation: f32) {
        if let Some(eff) = self
            .effects
            .iter_mut()
            .find(|e| matches!(e.kind, EffectKind::ColorAdjust { .. }))
        {
            eff.enabled = true;
            eff.kind = EffectKind::ColorAdjust {
                brightness,
                contrast,
                saturation,
            };
            return;
        }
        self.effects.push(EffectInstance {
            id: EffectId::new(),
            enabled: true,
            kind: EffectKind::ColorAdjust {
                brightness,
                contrast,
                saturation,
            },
        });
    }

    /// Extracts active vignette, white balance, and chroma key parameters from `effects`.
    #[inline]
    pub fn effects_params(&self) -> ClipEffectsParams {
        if self.effects.is_empty() {
            return ClipEffectsParams::default();
        }
        let mut params = ClipEffectsParams::default();
        for eff in &self.effects {
            if !eff.enabled {
                continue;
            }
            match eff.kind {
                EffectKind::Vignette { strength } => {
                    params.vignette = strength;
                }
                EffectKind::WhiteBalance { temperature, tint } => {
                    params.temperature = temperature;
                    params.tint = tint;
                }
                EffectKind::ChromaKey {
                    key_rgb,
                    similarity,
                    smoothness,
                } => {
                    params.chroma_key_enabled = true;
                    params.chroma_key_rgb = key_rgb;
                    params.chroma_key_similarity = similarity;
                    params.chroma_key_smoothness = smoothness;
                }
                EffectKind::ColorAdjust { .. } => {}
            }
        }
        params
    }

    /// Updates or inserts the `Vignette` effect without clobbering unrelated effects.
    pub fn set_vignette(&mut self, strength: f32) {
        let active = strength.abs() >= 1e-6;
        if let Some(eff) = self
            .effects
            .iter_mut()
            .find(|e| matches!(e.kind, EffectKind::Vignette { .. }))
        {
            eff.enabled = active;
            eff.kind = EffectKind::Vignette { strength };
            return;
        }
        if active {
            self.effects.push(EffectInstance {
                id: EffectId::new(),
                enabled: true,
                kind: EffectKind::Vignette { strength },
            });
        }
    }

    /// Updates or inserts the `WhiteBalance` effect without clobbering unrelated effects.
    pub fn set_white_balance(&mut self, temperature: f32, tint: f32) {
        let active = temperature.abs() >= 1e-6 || tint.abs() >= 1e-6;
        if let Some(eff) = self
            .effects
            .iter_mut()
            .find(|e| matches!(e.kind, EffectKind::WhiteBalance { .. }))
        {
            eff.enabled = active;
            eff.kind = EffectKind::WhiteBalance { temperature, tint };
            return;
        }
        if active {
            self.effects.push(EffectInstance {
                id: EffectId::new(),
                enabled: true,
                kind: EffectKind::WhiteBalance { temperature, tint },
            });
        }
    }

    /// Updates or inserts the `ChromaKey` effect without clobbering unrelated effects.
    pub fn set_chroma_key(
        &mut self,
        enabled: bool,
        key_rgb: [f32; 3],
        similarity: f32,
        smoothness: f32,
    ) {
        if let Some(eff) = self
            .effects
            .iter_mut()
            .find(|e| matches!(e.kind, EffectKind::ChromaKey { .. }))
        {
            eff.enabled = enabled;
            eff.kind = EffectKind::ChromaKey {
                key_rgb,
                similarity,
                smoothness,
            };
            return;
        }
        if enabled {
            self.effects.push(EffectInstance {
                id: EffectId::new(),
                enabled: true,
                kind: EffectKind::ChromaKey {
                    key_rgb,
                    similarity,
                    smoothness,
                },
            });
        }
    }

    /// Applies all aggregated video effect parameters without clobbering `ColorAdjust`.
    pub fn set_effects_params(&mut self, params: ClipEffectsParams) {
        self.set_vignette(params.vignette);
        self.set_white_balance(params.temperature, params.tint);
        self.set_chroma_key(
            params.chroma_key_enabled,
            params.chroma_key_rgb,
            params.chroma_key_similarity,
            params.chroma_key_smoothness,
        );
    }
}

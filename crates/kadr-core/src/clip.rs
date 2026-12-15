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

    /// Returns `(brightness, contrast, saturation)` from the first enabled `ColorAdjust` effect, or defaults.
    pub fn color_adjust(&self) -> (f32, f32, f32) {
        for eff in &self.effects {
            if eff.enabled {
                match eff.kind {
                    EffectKind::ColorAdjust {
                        brightness,
                        contrast,
                        saturation,
                    } => return (brightness, contrast, saturation),
                }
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
}

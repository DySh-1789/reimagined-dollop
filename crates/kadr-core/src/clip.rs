use crate::keyframes::ClipKeyframes;
use crate::media::{MediaId, StreamIndex};
use crate::time::{Rational, TICKS_PER_SECOND, Time, rescale_i128};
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

/// Layer compositing blend mode for video clips.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BlendMode {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Add,
    Darken,
    Lighten,
}

impl BlendMode {
    pub const ALL: [Self; 7] = [
        Self::Normal,
        Self::Multiply,
        Self::Screen,
        Self::Overlay,
        Self::Add,
        Self::Darken,
        Self::Lighten,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Multiply => "Multiply",
            Self::Screen => "Screen",
            Self::Overlay => "Overlay",
            Self::Add => "Add",
            Self::Darken => "Darken",
            Self::Lighten => "Lighten",
        }
    }

    pub const fn to_u32(self) -> u32 {
        match self {
            Self::Normal => 0,
            Self::Multiply => 1,
            Self::Screen => 2,
            Self::Overlay => 3,
            Self::Add => 4,
            Self::Darken => 5,
            Self::Lighten => 6,
        }
    }
}

/// Built-in one-click color grading presets.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ColorPreset {
    #[default]
    None,
    CinematicTealOrange,
    WarmVintage,
    ColdNoir,
    BlackAndWhite,
    HighContrastPunch,
    PastelFilm,
    GoldenHour,
    CyberpunkNeon,
    BleachBypass,
}

impl ColorPreset {
    pub const ALL: [Self; 10] = [
        Self::None,
        Self::CinematicTealOrange,
        Self::WarmVintage,
        Self::ColdNoir,
        Self::BlackAndWhite,
        Self::HighContrastPunch,
        Self::PastelFilm,
        Self::GoldenHour,
        Self::CyberpunkNeon,
        Self::BleachBypass,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::CinematicTealOrange => "Cinematic Teal & Orange",
            Self::WarmVintage => "Warm Vintage",
            Self::ColdNoir => "Cold Noir",
            Self::BlackAndWhite => "Black & White",
            Self::HighContrastPunch => "High Contrast Punch",
            Self::PastelFilm => "Pastel Film",
            Self::GoldenHour => "Golden Hour",
            Self::CyberpunkNeon => "Cyberpunk Neon",
            Self::BleachBypass => "Bleach Bypass",
        }
    }

    /// Returns `((brightness, contrast, saturation), ClipEffectsParams)` for the preset.
    pub fn to_grade(self) -> ((f32, f32, f32), ClipEffectsParams) {
        match self {
            Self::None => ((0.0, 1.0, 1.0), ClipEffectsParams::default()),
            Self::CinematicTealOrange => (
                (-0.02, 1.18, 1.08),
                ClipEffectsParams {
                    temperature: 0.14,
                    tint: -0.05,
                    vignette: 0.25,
                    lift: [-0.04, 0.01, 0.05],
                    gamma: [1.02, 1.0, 0.96],
                    gain: [1.10, 1.02, 0.90],
                    ..ClipEffectsParams::default()
                },
            ),
            Self::WarmVintage => (
                (0.04, 0.92, 0.85),
                ClipEffectsParams {
                    temperature: 0.28,
                    tint: 0.08,
                    vignette: 0.35,
                    lift: [0.04, 0.02, -0.02],
                    gamma: [1.04, 1.0, 0.92],
                    gain: [1.08, 1.02, 0.88],
                    ..ClipEffectsParams::default()
                },
            ),
            Self::ColdNoir => (
                (-0.06, 1.32, 0.42),
                ClipEffectsParams {
                    temperature: -0.32,
                    tint: -0.06,
                    vignette: 0.45,
                    lift: [-0.05, -0.02, 0.04],
                    gamma: [0.94, 0.98, 1.06],
                    gain: [0.92, 0.98, 1.08],
                    ..ClipEffectsParams::default()
                },
            ),
            Self::BlackAndWhite => (
                (0.0, 1.24, 0.0),
                ClipEffectsParams {
                    vignette: 0.20,
                    lift: [-0.02, -0.02, -0.02],
                    gamma: [1.0, 1.0, 1.0],
                    gain: [1.04, 1.04, 1.04],
                    ..ClipEffectsParams::default()
                },
            ),
            Self::HighContrastPunch => (
                (0.02, 1.35, 1.25),
                ClipEffectsParams {
                    vignette: 0.15,
                    sharpen_amount: 0.20,
                    lift: [-0.04, -0.04, -0.04],
                    gamma: [1.0, 1.0, 1.0],
                    gain: [1.08, 1.08, 1.08],
                    ..ClipEffectsParams::default()
                },
            ),
            Self::PastelFilm => (
                (0.08, 0.86, 0.78),
                ClipEffectsParams {
                    temperature: 0.08,
                    tint: 0.12,
                    vignette: 0.10,
                    lift: [0.05, 0.04, 0.06],
                    gamma: [1.04, 1.02, 1.04],
                    gain: [0.98, 0.96, 1.0],
                    ..ClipEffectsParams::default()
                },
            ),
            Self::GoldenHour => (
                (0.05, 1.10, 1.18),
                ClipEffectsParams {
                    temperature: 0.36,
                    tint: 0.06,
                    vignette: 0.22,
                    lift: [0.03, 0.01, -0.03],
                    gamma: [1.06, 1.01, 0.92],
                    gain: [1.14, 1.04, 0.86],
                    ..ClipEffectsParams::default()
                },
            ),
            Self::CyberpunkNeon => (
                (-0.04, 1.28, 1.38),
                ClipEffectsParams {
                    temperature: -0.18,
                    tint: 0.26,
                    vignette: 0.30,
                    hue_shift_deg: 12.0,
                    lift: [0.04, -0.03, 0.08],
                    gamma: [1.04, 0.94, 1.10],
                    gain: [1.12, 0.96, 1.14],
                    ..ClipEffectsParams::default()
                },
            ),
            Self::BleachBypass => (
                (-0.03, 1.42, 0.55),
                ClipEffectsParams {
                    temperature: -0.08,
                    tint: -0.04,
                    vignette: 0.32,
                    lift: [-0.06, -0.06, -0.05],
                    gamma: [0.95, 0.96, 0.98],
                    gain: [1.10, 1.10, 1.08],
                    ..ClipEffectsParams::default()
                },
            ),
        }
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
    Crop {
        left: f32,
        right: f32,
        top: f32,
        bottom: f32,
    },
    Flip {
        horizontal: bool,
        vertical: bool,
    },
    HueShift {
        degrees: f32,
    },
    Blur {
        radius: f32,
    },
    Sharpen {
        amount: f32,
    },
    ColorWheels {
        lift: [f32; 3],
        gamma: [f32; 3],
        gain: [f32; 3],
    },
    BlendMode {
        mode: BlendMode,
    },
    AudioEq {
        low_db: f32,
        mid_db: f32,
        high_db: f32,
    },
    AudioDynamics {
        gate_threshold_db: f32,
        comp_threshold_db: f32,
        comp_ratio: f32,
    },
    AudioFades {
        fade_in_ms: u32,
        fade_out_ms: u32,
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
    pub crop_left: f32,
    pub crop_right: f32,
    pub crop_top: f32,
    pub crop_bottom: f32,
    pub flip_h: bool,
    pub flip_v: bool,
    pub hue_shift_deg: f32,
    pub blur_radius: f32,
    pub sharpen_amount: f32,
    pub lift: [f32; 3],
    pub gamma: [f32; 3],
    pub gain: [f32; 3],
    pub blend_mode: BlendMode,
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
            crop_left: 0.0,
            crop_right: 0.0,
            crop_top: 0.0,
            crop_bottom: 0.0,
            flip_h: false,
            flip_v: false,
            hue_shift_deg: 0.0,
            blur_radius: 0.0,
            sharpen_amount: 0.0,
            lift: [0.0; 3],
            gamma: [1.0; 3],
            gain: [1.0; 3],
            blend_mode: BlendMode::Normal,
        }
    }
}

impl ClipEffectsParams {
    #[inline]
    pub fn has_crop(&self) -> bool {
        self.crop_left.abs() >= 1e-6
            || self.crop_right.abs() >= 1e-6
            || self.crop_top.abs() >= 1e-6
            || self.crop_bottom.abs() >= 1e-6
    }

    #[inline]
    pub fn is_default(&self) -> bool {
        self.vignette.abs() < 1e-6
            && self.temperature.abs() < 1e-6
            && self.tint.abs() < 1e-6
            && !self.chroma_key_enabled
            && self.chroma_key_rgb.iter().all(|v| v.is_finite())
            && self.chroma_key_similarity.is_finite()
            && self.chroma_key_smoothness.is_finite()
            && self.crop_left.abs() < 1e-6
            && self.crop_right.abs() < 1e-6
            && self.crop_top.abs() < 1e-6
            && self.crop_bottom.abs() < 1e-6
            && !self.flip_h
            && !self.flip_v
            && self.hue_shift_deg.abs() < 1e-6
            && self.blur_radius.abs() < 1e-6
            && self.sharpen_amount.abs() < 1e-6
            && self.lift.iter().all(|v| v.abs() < 1e-6)
            && self.gamma.iter().all(|v| (v - 1.0).abs() < 1e-6)
            && self.gain.iter().all(|v| (v - 1.0).abs() < 1e-6)
            && self.blend_mode == BlendMode::Normal
    }
}

/// Aggregated per-clip audio DSP parameters (3-band EQ, gate/compressor, fades).
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipAudioDsp {
    pub low_db: f32,
    pub mid_db: f32,
    pub high_db: f32,
    pub gate_threshold_db: f32,
    pub comp_threshold_db: f32,
    pub comp_ratio: f32,
    pub fade_in: Time,
    pub fade_out: Time,
}

impl Default for ClipAudioDsp {
    fn default() -> Self {
        Self {
            low_db: 0.0,
            mid_db: 0.0,
            high_db: 0.0,
            gate_threshold_db: -80.0,
            comp_threshold_db: 0.0,
            comp_ratio: 1.0,
            fade_in: Time::ZERO,
            fade_out: Time::ZERO,
        }
    }
}

impl ClipAudioDsp {
    #[inline]
    pub fn has_eq(&self) -> bool {
        self.low_db.abs() >= 1e-4 || self.mid_db.abs() >= 1e-4 || self.high_db.abs() >= 1e-4
    }

    #[inline]
    pub fn has_dynamics(&self) -> bool {
        (self.gate_threshold_db + 80.0).abs() >= 1e-4
            || self.comp_threshold_db.abs() >= 1e-4
            || (self.comp_ratio - 1.0).abs() >= 1e-4
    }

    #[inline]
    pub fn has_fades(&self) -> bool {
        self.fade_in.0 > 0 || self.fade_out.0 > 0
    }

    #[inline]
    pub fn is_default(&self) -> bool {
        self.low_db.abs() < 1e-4
            && self.mid_db.abs() < 1e-4
            && self.high_db.abs() < 1e-4
            && (self.gate_threshold_db + 80.0).abs() < 1e-4
            && self.comp_threshold_db.abs() < 1e-4
            && (self.comp_ratio - 1.0).abs() < 1e-4
            && !self.has_fades()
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
        self.timeline_start.saturating_add(self.duration)
    }

    pub fn checked_timeline_end(&self) -> Option<Time> {
        self.timeline_start.checked_add(self.duration)
    }

    pub fn source_duration(&self) -> Time {
        self.duration.scale(self.speed)
    }

    pub fn source_end(&self) -> Time {
        self.source_in.saturating_add(self.source_duration())
    }

    pub fn checked_source_end(&self) -> Option<Time> {
        self.source_in.checked_add(self.source_duration())
    }

    /// Maps a timeline timestamp (including handle regions around junctions) to source time.
    pub fn timeline_to_source(&self, timeline_t: Time) -> Time {
        let dt = timeline_t.saturating_sub(self.timeline_start);
        self.source_in.saturating_add(dt.scale(self.speed))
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
            self.audio.gain_db.clamp(-96.0, 24.0)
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

    /// Extracts active non-color-adjust video effect parameters from `effects`.
    /// When duplicate singleton effects exist, the first enabled instance takes precedence,
    /// matching [`Self::color_adjust`] and the `set_*` helpers.
    #[inline]
    pub fn effects_params(&self) -> ClipEffectsParams {
        if self.effects.is_empty() {
            return ClipEffectsParams::default();
        }
        let mut params = ClipEffectsParams::default();
        for eff in self.effects.iter().rev() {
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
                EffectKind::Crop {
                    left,
                    right,
                    top,
                    bottom,
                } => {
                    params.crop_left = left;
                    params.crop_right = right;
                    params.crop_top = top;
                    params.crop_bottom = bottom;
                }
                EffectKind::Flip {
                    horizontal,
                    vertical,
                } => {
                    params.flip_h = horizontal;
                    params.flip_v = vertical;
                }
                EffectKind::HueShift { degrees } => {
                    params.hue_shift_deg = degrees;
                }
                EffectKind::Blur { radius } => {
                    params.blur_radius = radius;
                }
                EffectKind::Sharpen { amount } => {
                    params.sharpen_amount = amount;
                }
                EffectKind::ColorWheels { lift, gamma, gain } => {
                    params.lift = lift;
                    params.gamma = gamma;
                    params.gain = gain;
                }
                EffectKind::BlendMode { mode } => {
                    params.blend_mode = mode;
                }
                EffectKind::ColorAdjust { .. }
                | EffectKind::AudioEq { .. }
                | EffectKind::AudioDynamics { .. }
                | EffectKind::AudioFades { .. } => {}
            }
        }
        params
    }

    /// Extracts active audio DSP parameters from `effects`.
    /// When duplicate singleton effects exist, the first enabled instance takes precedence,
    /// matching [`Self::color_adjust`] and the `set_*` helpers.
    #[inline]
    pub fn audio_dsp(&self) -> ClipAudioDsp {
        if self.effects.is_empty() {
            return ClipAudioDsp::default();
        }
        let mut dsp = ClipAudioDsp::default();
        for eff in self.effects.iter().rev() {
            if !eff.enabled {
                continue;
            }
            match eff.kind {
                EffectKind::AudioEq {
                    low_db,
                    mid_db,
                    high_db,
                } => {
                    dsp.low_db = low_db;
                    dsp.mid_db = mid_db;
                    dsp.high_db = high_db;
                }
                EffectKind::AudioDynamics {
                    gate_threshold_db,
                    comp_threshold_db,
                    comp_ratio,
                } => {
                    dsp.gate_threshold_db = gate_threshold_db;
                    dsp.comp_threshold_db = comp_threshold_db;
                    dsp.comp_ratio = comp_ratio;
                }
                EffectKind::AudioFades {
                    fade_in_ms,
                    fade_out_ms,
                } => {
                    dsp.fade_in = Time::from_millis(fade_in_ms as i64);
                    dsp.fade_out = Time::from_millis(fade_out_ms as i64);
                }
                _ => {}
            }
        }
        dsp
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

    /// Updates or inserts the `Crop` effect without clobbering unrelated effects.
    pub fn set_crop(&mut self, left: f32, right: f32, top: f32, bottom: f32) {
        let active =
            left.abs() >= 1e-6 || right.abs() >= 1e-6 || top.abs() >= 1e-6 || bottom.abs() >= 1e-6;
        if let Some(eff) = self
            .effects
            .iter_mut()
            .find(|e| matches!(e.kind, EffectKind::Crop { .. }))
        {
            eff.enabled = active;
            eff.kind = EffectKind::Crop {
                left,
                right,
                top,
                bottom,
            };
            return;
        }
        if active {
            self.effects.push(EffectInstance {
                id: EffectId::new(),
                enabled: true,
                kind: EffectKind::Crop {
                    left,
                    right,
                    top,
                    bottom,
                },
            });
        }
    }

    /// Updates or inserts the `Flip` effect without clobbering unrelated effects.
    pub fn set_flip(&mut self, horizontal: bool, vertical: bool) {
        let active = horizontal || vertical;
        if let Some(eff) = self
            .effects
            .iter_mut()
            .find(|e| matches!(e.kind, EffectKind::Flip { .. }))
        {
            eff.enabled = active;
            eff.kind = EffectKind::Flip {
                horizontal,
                vertical,
            };
            return;
        }
        if active {
            self.effects.push(EffectInstance {
                id: EffectId::new(),
                enabled: true,
                kind: EffectKind::Flip {
                    horizontal,
                    vertical,
                },
            });
        }
    }

    /// Updates or inserts the `HueShift` effect without clobbering unrelated effects.
    pub fn set_hue_shift(&mut self, degrees: f32) {
        let active = degrees.abs() >= 1e-6;
        if let Some(eff) = self
            .effects
            .iter_mut()
            .find(|e| matches!(e.kind, EffectKind::HueShift { .. }))
        {
            eff.enabled = active;
            eff.kind = EffectKind::HueShift { degrees };
            return;
        }
        if active {
            self.effects.push(EffectInstance {
                id: EffectId::new(),
                enabled: true,
                kind: EffectKind::HueShift { degrees },
            });
        }
    }

    /// Updates or inserts the `Blur` effect without clobbering unrelated effects.
    pub fn set_blur(&mut self, radius: f32) {
        let active = radius.abs() >= 1e-6;
        if let Some(eff) = self
            .effects
            .iter_mut()
            .find(|e| matches!(e.kind, EffectKind::Blur { .. }))
        {
            eff.enabled = active;
            eff.kind = EffectKind::Blur { radius };
            return;
        }
        if active {
            self.effects.push(EffectInstance {
                id: EffectId::new(),
                enabled: true,
                kind: EffectKind::Blur { radius },
            });
        }
    }

    /// Updates or inserts the `Sharpen` effect without clobbering unrelated effects.
    pub fn set_sharpen(&mut self, amount: f32) {
        let active = amount.abs() >= 1e-6;
        if let Some(eff) = self
            .effects
            .iter_mut()
            .find(|e| matches!(e.kind, EffectKind::Sharpen { .. }))
        {
            eff.enabled = active;
            eff.kind = EffectKind::Sharpen { amount };
            return;
        }
        if active {
            self.effects.push(EffectInstance {
                id: EffectId::new(),
                enabled: true,
                kind: EffectKind::Sharpen { amount },
            });
        }
    }

    /// Updates or inserts the `ColorWheels` effect without clobbering unrelated effects.
    pub fn set_color_wheels(&mut self, lift: [f32; 3], gamma: [f32; 3], gain: [f32; 3]) {
        let active = lift.iter().any(|v| v.abs() >= 1e-6)
            || gamma.iter().any(|v| (v - 1.0).abs() >= 1e-6)
            || gain.iter().any(|v| (v - 1.0).abs() >= 1e-6);
        if let Some(eff) = self
            .effects
            .iter_mut()
            .find(|e| matches!(e.kind, EffectKind::ColorWheels { .. }))
        {
            eff.enabled = active;
            eff.kind = EffectKind::ColorWheels { lift, gamma, gain };
            return;
        }
        if active {
            self.effects.push(EffectInstance {
                id: EffectId::new(),
                enabled: true,
                kind: EffectKind::ColorWheels { lift, gamma, gain },
            });
        }
    }

    /// Updates or inserts the `BlendMode` effect without clobbering unrelated effects.
    pub fn set_blend_mode(&mut self, mode: BlendMode) {
        let active = mode != BlendMode::Normal;
        if let Some(eff) = self
            .effects
            .iter_mut()
            .find(|e| matches!(e.kind, EffectKind::BlendMode { .. }))
        {
            eff.enabled = active;
            eff.kind = EffectKind::BlendMode { mode };
            return;
        }
        if active {
            self.effects.push(EffectInstance {
                id: EffectId::new(),
                enabled: true,
                kind: EffectKind::BlendMode { mode },
            });
        }
    }

    /// Applies all aggregated video effect parameters without clobbering `ColorAdjust` or audio DSP effects.
    pub fn set_effects_params(&mut self, params: ClipEffectsParams) {
        self.set_vignette(params.vignette);
        self.set_white_balance(params.temperature, params.tint);
        self.set_chroma_key(
            params.chroma_key_enabled,
            params.chroma_key_rgb,
            params.chroma_key_similarity,
            params.chroma_key_smoothness,
        );
        self.set_crop(
            params.crop_left,
            params.crop_right,
            params.crop_top,
            params.crop_bottom,
        );
        self.set_flip(params.flip_h, params.flip_v);
        self.set_hue_shift(params.hue_shift_deg);
        self.set_blur(params.blur_radius);
        self.set_sharpen(params.sharpen_amount);
        self.set_color_wheels(params.lift, params.gamma, params.gain);
        self.set_blend_mode(params.blend_mode);
    }

    /// Updates or inserts `AudioEq`, `AudioDynamics`, and `AudioFades` without clobbering video effects or `ColorAdjust`.
    pub fn set_audio_dsp(&mut self, dsp: ClipAudioDsp) {
        let eq_active = dsp.has_eq();
        if let Some(eff) = self
            .effects
            .iter_mut()
            .find(|e| matches!(e.kind, EffectKind::AudioEq { .. }))
        {
            eff.enabled = eq_active;
            eff.kind = EffectKind::AudioEq {
                low_db: dsp.low_db,
                mid_db: dsp.mid_db,
                high_db: dsp.high_db,
            };
        } else if eq_active {
            self.effects.push(EffectInstance {
                id: EffectId::new(),
                enabled: true,
                kind: EffectKind::AudioEq {
                    low_db: dsp.low_db,
                    mid_db: dsp.mid_db,
                    high_db: dsp.high_db,
                },
            });
        }

        let dyn_active = dsp.has_dynamics();
        if let Some(eff) = self
            .effects
            .iter_mut()
            .find(|e| matches!(e.kind, EffectKind::AudioDynamics { .. }))
        {
            eff.enabled = dyn_active;
            eff.kind = EffectKind::AudioDynamics {
                gate_threshold_db: dsp.gate_threshold_db,
                comp_threshold_db: dsp.comp_threshold_db,
                comp_ratio: dsp.comp_ratio,
            };
        } else if dyn_active {
            self.effects.push(EffectInstance {
                id: EffectId::new(),
                enabled: true,
                kind: EffectKind::AudioDynamics {
                    gate_threshold_db: dsp.gate_threshold_db,
                    comp_threshold_db: dsp.comp_threshold_db,
                    comp_ratio: dsp.comp_ratio,
                },
            });
        }

        let fade_in_ms = rescale_i128(dsp.fade_in.0.max(0), 1, TICKS_PER_SECOND, 1, 1_000)
            .clamp(0, u32::MAX as i64) as u32;
        let fade_out_ms = rescale_i128(dsp.fade_out.0.max(0), 1, TICKS_PER_SECOND, 1, 1_000)
            .clamp(0, u32::MAX as i64) as u32;
        let fades_active = fade_in_ms > 0 || fade_out_ms > 0;
        if let Some(eff) = self
            .effects
            .iter_mut()
            .find(|e| matches!(e.kind, EffectKind::AudioFades { .. }))
        {
            eff.enabled = fades_active;
            eff.kind = EffectKind::AudioFades {
                fade_in_ms,
                fade_out_ms,
            };
        } else if fades_active {
            self.effects.push(EffectInstance {
                id: EffectId::new(),
                enabled: true,
                kind: EffectKind::AudioFades {
                    fade_in_ms,
                    fade_out_ms,
                },
            });
        }
    }
}

use crate::media::MediaPool;
use crate::time::Rational;
use crate::timeline::{Timeline, Track, TrackKind};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const PROJECT_SCHEMA_VERSION: u32 = 1;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AspectPreset {
    Landscape1080p,
    Landscape4K,
    VerticalShorts,
    Square1080,
    Classic4x3,
    Ultrawide21x9,
}

impl AspectPreset {
    pub const ALL: [Self; 6] = [
        Self::Landscape1080p,
        Self::Landscape4K,
        Self::VerticalShorts,
        Self::Square1080,
        Self::Classic4x3,
        Self::Ultrawide21x9,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Landscape1080p => "16:9 1080p (1920x1080)",
            Self::Landscape4K => "16:9 4K (3840x2160)",
            Self::VerticalShorts => "9:16 Vertical (1080x1920)",
            Self::Square1080 => "1:1 Square (1080x1080)",
            Self::Classic4x3 => "4:3 Classic (1440x1080)",
            Self::Ultrawide21x9 => "21:9 Ultrawide (2560x1080)",
        }
    }

    pub const fn dimensions(self) -> (u32, u32) {
        match self {
            Self::Landscape1080p => (1920, 1080),
            Self::Landscape4K => (3840, 2160),
            Self::VerticalShorts => (1080, 1920),
            Self::Square1080 => (1080, 1080),
            Self::Classic4x3 => (1440, 1080),
            Self::Ultrawide21x9 => (2560, 1080),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SequenceSettings {
    pub width: u32,
    pub height: u32,
    pub fps: Rational,
    pub sample_rate: u32,
}

impl Default for SequenceSettings {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            fps: Rational::fps(30, 1),
            sample_rate: 48_000,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub version: u32,
    pub id: Uuid,
    pub name: String,
    pub settings: SequenceSettings,
    pub media: MediaPool,
    pub timeline: Timeline,
}

impl SequenceSettings {
    pub fn validate(&self) -> Result<(), String> {
        if self.width < 16 || self.height < 16 {
            return Err(format!(
                "invalid sequence dimensions {}x{} (must be >= 16x16)",
                self.width, self.height
            ));
        }
        if self.fps.num <= 0 || self.fps.den <= 0 {
            return Err(format!(
                "invalid sequence fps {}/{} (must be strictly positive)",
                self.fps.num, self.fps.den
            ));
        }
        if self.sample_rate == 0 {
            return Err("invalid sequence sample_rate 0".to_string());
        }
        Ok(())
    }
}

impl Project {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            version: PROJECT_SCHEMA_VERSION,
            id: Uuid::new_v4(),
            name: name.into(),
            settings: SequenceSettings::default(),
            media: MediaPool::default(),
            timeline: Timeline {
                video_tracks: vec![
                    Track::new("V1", TrackKind::Video),
                    Track::new("V2", TrackKind::Video),
                ],
                audio_tracks: vec![
                    Track::new("A1", TrackKind::Audio),
                    Track::new("A2", TrackKind::Audio),
                ],
                markers: Vec::new(),
                captions: Vec::new(),
                caption_style: crate::captions::CaptionStyle::default(),
                caption_appearance: crate::captions::CaptionAppearance::default(),
                captions_hidden: false,
                captions_locked: false,
                titles: Vec::new(),
            },
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        self.settings.validate()?;
        for asset in self.media.assets.values() {
            if let Some(v) = &asset.video
                && (v.fps.num <= 0 || v.fps.den <= 0)
            {
                return Err(format!(
                    "media '{}' has invalid video fps {}/{}",
                    asset.name, v.fps.num, v.fps.den
                ));
            }
        }
        let mut seen_title_ids =
            std::collections::HashSet::with_capacity(self.timeline.titles.len());
        for title in &self.timeline.titles {
            if !seen_title_ids.insert(title.id) {
                return Err(format!("duplicate title id {:?}", title.id));
            }
            if title.start.0 < 0 || title.duration.0 <= 0 {
                return Err(format!(
                    "title {:?} has invalid timing (start={}, duration={})",
                    title.id, title.start.0, title.duration.0
                ));
            }
            if title.checked_end().is_none() {
                return Err(format!(
                    "title {:?} has overflowing end timestamp (start={}, duration={})",
                    title.id, title.start.0, title.duration.0
                ));
            }
            if !(title.pos_x.is_finite()
                && title.pos_y.is_finite()
                && title.font_size.is_finite()
                && title.outline_px.is_finite())
            {
                return Err(format!(
                    "title {:?} contains non-finite float value",
                    title.id
                ));
            }
            if title.font_size <= 0.0 || title.outline_px < 0.0 {
                return Err(format!(
                    "title {:?} has invalid font_size ({}) or outline_px ({})",
                    title.id, title.font_size, title.outline_px
                ));
            }
        }
        let mut seen_caption_ids =
            std::collections::HashSet::with_capacity(self.timeline.captions.len());
        for caption in &self.timeline.captions {
            if !seen_caption_ids.insert(caption.id) {
                return Err(format!("duplicate caption id {:?}", caption.id));
            }
            if caption.start.0 < 0 || caption.end <= caption.start {
                return Err(format!(
                    "caption {:?} has invalid timing (start={}, end={})",
                    caption.id, caption.start.0, caption.end.0
                ));
            }
            for w in &caption.words {
                if w.start < caption.start || w.end < w.start || w.end > caption.end {
                    return Err(format!(
                        "caption {:?} word '{}' has out-of-bounds timing",
                        caption.id, w.text
                    ));
                }
            }
        }
        let mut seen_track_ids = std::collections::HashSet::new();
        let mut seen_clip_ids = std::collections::HashSet::new();
        let mut seen_transition_ids = std::collections::HashSet::new();
        let mut seen_effect_ids = std::collections::HashSet::new();
        for trk in self.timeline.all_tracks() {
            if !seen_track_ids.insert(trk.id) {
                return Err(format!("duplicate track id {:?}", trk.id));
            }
            for tr in &trk.transitions {
                if !seen_transition_ids.insert(tr.id) {
                    return Err(format!("duplicate transition id {:?}", tr.id));
                }
            }
            for clip in &trk.clips {
                if !seen_clip_ids.insert(clip.id) {
                    return Err(format!("duplicate clip id {:?}", clip.id));
                }
                let t = &clip.transform;
                if !(t.x.is_finite()
                    && t.y.is_finite()
                    && t.scale_x.is_finite()
                    && t.scale_y.is_finite()
                    && t.rotation_deg.is_finite()
                    && clip.opacity.is_finite()
                    && clip.audio.gain_db.is_finite()
                    && clip.audio.pan.is_finite())
                {
                    return Err(format!(
                        "clip {:?} contains non-finite float value",
                        clip.id
                    ));
                }
                for eff in &clip.effects {
                    if !seen_effect_ids.insert(eff.id) {
                        return Err(format!(
                            "duplicate effect id {:?} on clip {:?}",
                            eff.id, clip.id
                        ));
                    }
                    let ok = match &eff.kind {
                        crate::clip::EffectKind::ColorAdjust {
                            brightness,
                            contrast,
                            saturation,
                        } => {
                            brightness.is_finite() && contrast.is_finite() && saturation.is_finite()
                        }
                        crate::clip::EffectKind::Vignette { strength } => strength.is_finite(),
                        crate::clip::EffectKind::WhiteBalance { temperature, tint } => {
                            temperature.is_finite() && tint.is_finite()
                        }
                        crate::clip::EffectKind::ChromaKey {
                            key_rgb,
                            similarity,
                            smoothness,
                        } => {
                            key_rgb.iter().all(|c| c.is_finite())
                                && similarity.is_finite()
                                && smoothness.is_finite()
                        }
                        crate::clip::EffectKind::Crop {
                            left,
                            right,
                            top,
                            bottom,
                        } => {
                            left.is_finite()
                                && right.is_finite()
                                && top.is_finite()
                                && bottom.is_finite()
                                && *left >= 0.0
                                && *right >= 0.0
                                && *top >= 0.0
                                && *bottom >= 0.0
                                && (*left + *right) < 1.0
                                && (*top + *bottom) < 1.0
                        }
                        crate::clip::EffectKind::Flip { .. } => true,
                        crate::clip::EffectKind::HueShift { degrees } => degrees.is_finite(),
                        crate::clip::EffectKind::Blur { radius } => {
                            radius.is_finite() && *radius >= 0.0
                        }
                        crate::clip::EffectKind::Sharpen { amount } => amount.is_finite(),
                        crate::clip::EffectKind::ColorWheels { lift, gamma, gain } => {
                            lift.iter().all(|c| c.is_finite())
                                && gamma.iter().all(|c| c.is_finite())
                                && gain.iter().all(|c| c.is_finite())
                        }
                        crate::clip::EffectKind::BlendMode { .. } => true,
                        crate::clip::EffectKind::AudioEq {
                            low_db,
                            mid_db,
                            high_db,
                        } => low_db.is_finite() && mid_db.is_finite() && high_db.is_finite(),
                        crate::clip::EffectKind::AudioDynamics {
                            gate_threshold_db,
                            comp_threshold_db,
                            comp_ratio,
                        } => {
                            gate_threshold_db.is_finite()
                                && comp_threshold_db.is_finite()
                                && comp_ratio.is_finite()
                                && *comp_ratio > 0.0
                        }
                        crate::clip::EffectKind::AudioFades { .. } => true,
                    };
                    if !ok {
                        return Err(format!(
                            "clip {:?} effect contains non-finite float value",
                            clip.id
                        ));
                    }
                }
                let kf_tracks = [
                    &clip.keyframes.pos_x,
                    &clip.keyframes.pos_y,
                    &clip.keyframes.scale_x,
                    &clip.keyframes.scale_y,
                    &clip.keyframes.rotation_deg,
                    &clip.keyframes.opacity,
                    &clip.keyframes.brightness,
                    &clip.keyframes.contrast,
                    &clip.keyframes.saturation,
                    &clip.keyframes.volume_db,
                ];
                for kf_trk in kf_tracks {
                    if kf_trk.keys.iter().any(|k| !k.value.is_finite()) {
                        return Err(format!(
                            "clip {:?} keyframe contains non-finite float value",
                            clip.id
                        ));
                    }
                    if kf_trk.keys.iter().any(|k| k.time.0 < 0) {
                        return Err(format!(
                            "clip {:?} keyframe contains negative timestamp",
                            clip.id
                        ));
                    }
                    if kf_trk.keys.windows(2).any(|w| w[0].time > w[1].time) {
                        return Err(format!(
                            "clip {:?} keyframe track is not sorted by timestamp",
                            clip.id
                        ));
                    }
                }
            }
        }
        self.timeline
            .validate_with_clips(&self.media, &seen_clip_ids)
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

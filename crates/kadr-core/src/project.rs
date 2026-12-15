use crate::media::MediaPool;
use crate::time::Rational;
use crate::timeline::{Timeline, Track, TrackKind};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const PROJECT_SCHEMA_VERSION: u32 = 1;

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
        if self.width < 2 || self.height < 2 {
            return Err(format!(
                "invalid sequence dimensions {}x{} (must be >= 2x2)",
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
        for trk in self.timeline.all_tracks() {
            for clip in &trk.clips {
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
                }
            }
        }
        self.timeline
            .validate(&self.media)
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

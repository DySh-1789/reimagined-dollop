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
            },
        }
    }
}

use serde::{Deserialize, Serialize};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum MemoryBudgetPreset {
    Low,
    #[default]
    Balanced,
    High,
}

impl MemoryBudgetPreset {
    pub const fn all() -> [Self; 3] {
        [Self::Low, Self::Balanced, Self::High]
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Low => "Low (4-8 GB RAM)",
            Self::Balanced => "Balanced",
            Self::High => "High (16+ GB RAM)",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Balanced => "Balanced",
            Self::High => "High",
        }
    }

    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Balanced => "balanced",
            Self::High => "high",
        }
    }

    pub fn from_key(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "low" => Some(Self::Low),
            "balanced" => Some(Self::Balanced),
            "high" => Some(Self::High),
            _ => None,
        }
    }

    pub const fn budget(self) -> MemoryBudget {
        MemoryBudget::from_preset(self)
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryBudget {
    pub preset: MemoryBudgetPreset,
    pub frame_cache_bytes: usize,
    pub max_active_video_workers: usize,
    pub max_gop_frames: usize,
    pub max_gop_bytes: usize,
    pub image_cache_bytes: usize,
    pub audio_chunk_cache_bytes: usize,
    pub max_audio_decoders: usize,
    pub compact_vram: bool,
}

impl MemoryBudget {
    pub const fn from_preset(preset: MemoryBudgetPreset) -> Self {
        match preset {
            MemoryBudgetPreset::Low => Self {
                preset,
                frame_cache_bytes: 96 * 1024 * 1024,
                max_active_video_workers: 2,
                max_gop_frames: 48,
                max_gop_bytes: 24 * 1024 * 1024,
                image_cache_bytes: 24 * 1024 * 1024,
                audio_chunk_cache_bytes: 16 * 1024 * 1024,
                max_audio_decoders: 2,
                compact_vram: true,
            },
            MemoryBudgetPreset::Balanced => Self {
                preset,
                frame_cache_bytes: 256 * 1024 * 1024,
                max_active_video_workers: 4,
                max_gop_frames: 96,
                max_gop_bytes: 48 * 1024 * 1024,
                image_cache_bytes: 64 * 1024 * 1024,
                audio_chunk_cache_bytes: 48 * 1024 * 1024,
                max_audio_decoders: 4,
                compact_vram: false,
            },
            MemoryBudgetPreset::High => Self {
                preset,
                frame_cache_bytes: 512 * 1024 * 1024,
                max_active_video_workers: 6,
                max_gop_frames: 144,
                max_gop_bytes: 96 * 1024 * 1024,
                image_cache_bytes: 128 * 1024 * 1024,
                audio_chunk_cache_bytes: 96 * 1024 * 1024,
                max_audio_decoders: 6,
                compact_vram: false,
            },
        }
    }
}

impl Default for MemoryBudget {
    fn default() -> Self {
        Self::from_preset(MemoryBudgetPreset::Balanced)
    }
}

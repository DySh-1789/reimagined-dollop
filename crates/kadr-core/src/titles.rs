use crate::time::Time;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TitleId(pub Uuid);

impl TitleId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for TitleId {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TitleAlign {
    Left,
    #[default]
    Center,
    Right,
}

impl TitleAlign {
    pub const ALL: [Self; 3] = [Self::Left, Self::Center, Self::Right];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Left => "Left",
            Self::Center => "Center",
            Self::Right => "Right",
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TitleAnimation {
    #[default]
    None,
    FadeInOut,
    SlideUp,
    Typewriter,
}

impl TitleAnimation {
    pub const ALL: [Self; 4] = [Self::None, Self::FadeInOut, Self::SlideUp, Self::Typewriter];

    pub const fn name(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::FadeInOut => "Fade In / Out",
            Self::SlideUp => "Slide Up",
            Self::Typewriter => "Typewriter",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TitlePreset {
    LowerThird,
    CenterTitle,
    CornerTag,
    CinematicCredits,
}

impl TitlePreset {
    pub const ALL: [Self; 4] = [
        Self::LowerThird,
        Self::CenterTitle,
        Self::CornerTag,
        Self::CinematicCredits,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::LowerThird => "Lower Third",
            Self::CenterTitle => "Center Title",
            Self::CornerTag => "Corner Tag",
            Self::CinematicCredits => "Cinematic Credits",
        }
    }

    pub fn build(self, start: Time, duration: Time, text: impl Into<String>) -> TitleOverlay {
        let text = text.into();
        match self {
            Self::LowerThird => TitleOverlay {
                id: TitleId::new(),
                text,
                start,
                duration,
                pos_x: 0.08,
                pos_y: 0.82,
                font_size: 42.0,
                color_rgba: [255, 255, 255, 255],
                bg_rgba: [16, 20, 28, 200],
                outline_px: 0.0,
                bold: true,
                align: TitleAlign::Left,
                animation: TitleAnimation::SlideUp,
            },
            Self::CenterTitle => TitleOverlay {
                id: TitleId::new(),
                text,
                start,
                duration,
                pos_x: 0.5,
                pos_y: 0.5,
                font_size: 72.0,
                color_rgba: [255, 255, 255, 255],
                bg_rgba: [0, 0, 0, 0],
                outline_px: 3.0,
                bold: true,
                align: TitleAlign::Center,
                animation: TitleAnimation::FadeInOut,
            },
            Self::CornerTag => TitleOverlay {
                id: TitleId::new(),
                text,
                start,
                duration,
                pos_x: 0.92,
                pos_y: 0.08,
                font_size: 28.0,
                color_rgba: [240, 244, 248, 235],
                bg_rgba: [15, 23, 42, 165],
                outline_px: 0.0,
                bold: false,
                align: TitleAlign::Right,
                animation: TitleAnimation::FadeInOut,
            },
            Self::CinematicCredits => TitleOverlay {
                id: TitleId::new(),
                text,
                start,
                duration,
                pos_x: 0.5,
                pos_y: 0.75,
                font_size: 36.0,
                color_rgba: [245, 245, 240, 255],
                bg_rgba: [0, 0, 0, 0],
                outline_px: 1.5,
                bold: false,
                align: TitleAlign::Center,
                animation: TitleAnimation::SlideUp,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TitleOverlay {
    pub id: TitleId,
    pub text: String,
    pub start: Time,
    pub duration: Time,
    pub pos_x: f32,
    pub pos_y: f32,
    pub font_size: f32,
    pub color_rgba: [u8; 4],
    pub bg_rgba: [u8; 4],
    pub outline_px: f32,
    pub bold: bool,
    #[serde(default)]
    pub align: TitleAlign,
    #[serde(default)]
    pub animation: TitleAnimation,
}

impl TitleOverlay {
    #[inline]
    pub fn end(&self) -> Time {
        self.start.saturating_add(self.duration)
    }

    #[inline]
    pub fn checked_end(&self) -> Option<Time> {
        self.start.checked_add(self.duration)
    }

    #[inline]
    pub fn is_active_at(&self, t: Time) -> bool {
        self.duration.0 > 0 && t >= self.start && t < self.end()
    }
}

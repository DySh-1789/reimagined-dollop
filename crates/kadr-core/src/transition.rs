use crate::clip::ClipId;
use crate::time::Time;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TransitionId(pub Uuid);

impl TransitionId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for TransitionId {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TransitionKind {
    #[default]
    CrossDissolve,
    DipToBlack,
    DipToWhite,
    WipeLeft,
    WipeRight,
    WipeUp,
    WipeDown,
    ZoomIn,
}

impl TransitionKind {
    pub const ALL: [Self; 8] = [
        Self::CrossDissolve,
        Self::DipToBlack,
        Self::DipToWhite,
        Self::WipeLeft,
        Self::WipeRight,
        Self::WipeUp,
        Self::WipeDown,
        Self::ZoomIn,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::CrossDissolve => "Cross Dissolve",
            Self::DipToBlack => "Dip to Black",
            Self::DipToWhite => "Dip to White",
            Self::WipeLeft => "Wipe Left",
            Self::WipeRight => "Wipe Right",
            Self::WipeUp => "Wipe Up",
            Self::WipeDown => "Wipe Down",
            Self::ZoomIn => "Zoom In",
        }
    }

    pub const fn to_u32(self) -> u32 {
        match self {
            Self::CrossDissolve => 0,
            Self::DipToBlack => 1,
            Self::DipToWhite => 2,
            Self::WipeLeft => 3,
            Self::WipeRight => 4,
            Self::WipeUp => 5,
            Self::WipeDown => 6,
            Self::ZoomIn => 7,
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TransitionAlign {
    #[default]
    Center,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transition {
    pub id: TransitionId,
    pub kind: TransitionKind,
    pub left: ClipId,
    pub right: ClipId,
    pub duration: Time,
    pub alignment: TransitionAlign,
}

impl Transition {
    pub fn new(left: ClipId, right: ClipId, duration: Time) -> Self {
        Self {
            id: TransitionId::new(),
            kind: TransitionKind::CrossDissolve,
            left,
            right,
            duration,
            alignment: TransitionAlign::Center,
        }
    }

    pub fn left_half(&self) -> Time {
        Time(self.duration.0 / 2)
    }

    pub fn right_half(&self) -> Time {
        Time(self.duration.0.saturating_sub(self.duration.0 / 2))
    }

    /// Returns `[start, end)` timeline span centered on `junction`.
    pub fn span_at_junction(&self, junction: Time) -> (Time, Time) {
        let start = junction.saturating_sub(self.left_half());
        let end = junction.saturating_add(self.right_half());
        (start, end)
    }
}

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
        Time(self.duration.0 - self.duration.0 / 2)
    }

    /// Returns `[start, end)` timeline span centered on `junction`.
    pub fn span_at_junction(&self, junction: Time) -> (Time, Time) {
        let start = junction - self.left_half();
        let end = junction + self.right_half();
        (start, end)
    }
}

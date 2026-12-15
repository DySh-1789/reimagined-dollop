use crate::clip::ClipId;
use crate::time::{TICKS_PER_SECOND, Time};
use crate::timeline::Timeline;
use serde::{Deserialize, Serialize};
use std::fmt::Write;
use uuid::Uuid;

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct MarkerId(pub Uuid);

impl MarkerId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for MarkerId {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MarkerColor {
    #[default]
    Cyan,
    Green,
    Yellow,
    Red,
    Purple,
    Blue,
}

impl MarkerColor {
    pub const ALL: [Self; 6] = [
        Self::Cyan,
        Self::Green,
        Self::Yellow,
        Self::Red,
        Self::Purple,
        Self::Blue,
    ];

    pub const fn rgb(self) -> [u8; 3] {
        match self {
            Self::Cyan => [56, 189, 248],
            Self::Green => [52, 211, 153],
            Self::Yellow => [250, 204, 21],
            Self::Red => [248, 113, 113],
            Self::Purple => [192, 132, 252],
            Self::Blue => [96, 165, 250],
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Cyan => "Cyan",
            Self::Green => "Green",
            Self::Yellow => "Yellow",
            Self::Red => "Red",
            Self::Purple => "Purple",
            Self::Blue => "Blue",
        }
    }
}

/// Timeline or clip marker (`M` shortcut) with color and comment label.
///
/// When `clip_id` is `None`, `time` is a timeline timestamp.
/// When `clip_id` is `Some(id)`, `time` is a source-media timestamp so the marker travels with
/// the clip's content across moves, trims, splits, and slips (mapped into timeline space via
/// `clip.timeline_start + (time - clip.source_in) / clip.speed`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    pub id: MarkerId,
    /// Timeline timestamp when `clip_id.is_none()`, or source-time offset relative to
    /// `Time::ZERO` of the clip's media when `clip_id.is_some()`.
    pub time: Time,
    pub label: String,
    #[serde(default)]
    pub color: MarkerColor,
    #[serde(default)]
    pub clip_id: Option<ClipId>,
}

impl Marker {
    pub fn timeline(time: Time, label: impl Into<String>, color: MarkerColor) -> Self {
        Self {
            id: MarkerId::new(),
            time,
            label: label.into(),
            color,
            clip_id: None,
        }
    }

    pub fn on_clip(
        clip_id: ClipId,
        source_time: Time,
        label: impl Into<String>,
        color: MarkerColor,
    ) -> Self {
        Self {
            id: MarkerId::new(),
            time: source_time,
            label: label.into(),
            color,
            clip_id: Some(clip_id),
        }
    }
}

/// Sorts timeline markers chronologically and formats them as YouTube chapter timestamps
/// (`MM:SS Label` for under 1 hour, `H:MM:SS Label` for 1 hour and above).
pub fn format_youtube_chapters(timeline: &Timeline) -> String {
    let resolved = timeline.resolved_markers();
    let mut out = String::new();
    for (idx, (t, marker)) in resolved.into_iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let total_secs = t.0.max(0) / TICKS_PER_SECOND;
        let secs = total_secs % 60;
        let mins = (total_secs / 60) % 60;
        let hours = total_secs / 3_600;
        let single_line = marker.label.replace(['\r', '\n'], " ");
        let label = single_line.trim();
        let display_label = if label.is_empty() { "Chapter" } else { label };
        if hours > 0 {
            let _ = write!(out, "{hours}:{mins:02}:{secs:02} {display_label}");
        } else {
            let _ = write!(out, "{mins:02}:{secs:02} {display_label}");
        }
    }
    out
}

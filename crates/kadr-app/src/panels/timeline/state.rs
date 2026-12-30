use egui::{CursorIcon, PointerButton, Pos2, Rect, Vec2};
use kadr_core::{CaptionId, ClipId, Project, Time, TrackId, TrackKind, TrimEdge};

pub(super) const HEADER_W: f32 = 236.0;
pub(super) const RULER_H: f32 = 28.0;
pub(super) const TRACK_H: f32 = 54.0;
pub(super) const TRACK_GAP: f32 = 4.0;
pub(super) const DIVIDER_H: f32 = 6.0;
pub(super) const TRIM_HANDLE_PX: f32 = 9.0;
pub(super) const HSCROLL_H: f32 = 12.0;
pub(super) const STATUS_BAR_H: f32 = 26.0;
pub(super) const HSCROLL_ROW_H: f32 = HSCROLL_H + STATUS_BAR_H + 6.0;
pub(super) const HSCROLL_MIN_THUMB_W: f32 = 28.0;
pub(super) const AUDIO_GAIN_MIN_DB: f32 = -48.0;
pub(super) const AUDIO_GAIN_MAX_DB: f32 = 12.0;
pub(super) const AUDIO_FADE_MAX_SECS: f64 = 5.0;

#[derive(Clone, Debug)]
pub(super) enum ActiveTimelineDrag {
    Move {
        clip_id: ClipId,
        group_ids: Vec<ClipId>,
        orig_track: TrackId,
        orig_start: Time,
        grab_offset_secs: f32,
        preview_track: TrackId,
        preview_start: Time,
        snap_secs: Option<f64>,
    },
    Trim {
        clip_id: ClipId,
        edge: TrimEdge,
        ripple: bool,
        orig_start: Time,
        orig_dur: Time,
        preview_delta: Time,
        snap_secs: Option<f64>,
    },
    Rolling {
        track_id: TrackId,
        left_clip_id: ClipId,
        right_clip_id: ClipId,
        orig_junction: Time,
        preview_delta: Time,
        snap_secs: Option<f64>,
    },
    Slip {
        clip_id: ClipId,
        anchor_x: f32,
        preview_delta: Time,
    },
    Slide {
        clip_id: ClipId,
        anchor_x: f32,
        orig_start: Time,
        preview_delta: Time,
        snap_secs: Option<f64>,
    },
    Marquee {
        start: Pos2,
        current: Pos2,
        additive: bool,
    },
    FadeIn {
        track_id: TrackId,
        clip_id: ClipId,
        orig_fade: Time,
        preview_fade: Time,
    },
    FadeOut {
        track_id: TrackId,
        clip_id: ClipId,
        orig_fade: Time,
        preview_fade: Time,
    },
    VolumeDrag {
        clip_id: ClipId,
        orig_gain_db: f32,
        preview_gain_db: f32,
        start_y: f32,
    },
    CaptionMove {
        caption_id: CaptionId,
        orig_start: Time,
        orig_end: Time,
        grab_offset_secs: f32,
        preview_start: Time,
        preview_end: Time,
        snap_secs: Option<f64>,
    },
    CaptionTrim {
        caption_id: CaptionId,
        edge: TrimEdge,
        orig_start: Time,
        orig_end: Time,
        preview_start: Time,
        preview_end: Time,
        snap_secs: Option<f64>,
    },
}

#[derive(Copy, Clone, Debug)]
pub(super) struct HScrollDrag {
    pub(super) grab_offset_x: f32,
    pub(super) anchor_total_secs: f32,
}

#[derive(Copy, Clone, Debug, PartialEq)]
pub(super) struct HScrollMetrics {
    pub(super) total_secs: f32,
    pub(super) max_scroll: f32,
    pub(super) thumb_w: f32,
    pub(super) thumb_offset_x: f32,
    pub(super) travel: f32,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum WheelAction {
    None,
    Zoomed,
    ScrolledHorizontal { consumed_all: bool },
}

#[derive(Debug)]
pub struct TimelineViewState {
    pub px_per_sec: f32,
    pub scroll_secs: f32,
    /// When `true`, automatically scrolls the timeline viewport to keep the playhead in view during playback.
    pub follow_playhead: bool,
    /// When `true`, magnetic snapping to clip edges, markers, and subtitles is enabled.
    pub snap_enabled: bool,
    pub(super) active_drag: Option<ActiveTimelineDrag>,
    pub(super) pan_drag: Option<(f32, f32)>,
    pub(super) hscroll_drag: Option<HScrollDrag>,
    pub(super) context_menu_time: Option<Time>,
    pub(super) wave_scratch: Vec<(f32, f32)>,
}

impl Default for TimelineViewState {
    fn default() -> Self {
        Self {
            px_per_sec: 90.0,
            scroll_secs: 0.0,
            follow_playhead: true,
            snap_enabled: true,
            active_drag: None,
            pan_drag: None,
            hscroll_drag: None,
            context_menu_time: None,
            wave_scratch: Vec::new(),
        }
    }
}

impl TimelineViewState {
    pub fn clear_interaction(&mut self) {
        self.active_drag = None;
        self.pan_drag = None;
        self.hscroll_drag = None;
        self.context_menu_time = None;
    }

    pub(super) fn time_to_x(&self, t: Time, canvas_left: f32) -> f32 {
        canvas_left + (t.as_secs_f64() as f32 - self.scroll_secs) * self.px_per_sec
    }

    pub(super) fn x_to_secs(&self, x: f32, canvas_left: f32) -> f64 {
        ((x - canvas_left) / self.px_per_sec.max(1.0) + self.scroll_secs).max(0.0) as f64
    }

    pub(super) fn active_snap_secs(&self) -> Option<f64> {
        match &self.active_drag {
            Some(ActiveTimelineDrag::Move { snap_secs, .. })
            | Some(ActiveTimelineDrag::Trim { snap_secs, .. })
            | Some(ActiveTimelineDrag::Rolling { snap_secs, .. })
            | Some(ActiveTimelineDrag::Slide { snap_secs, .. })
            | Some(ActiveTimelineDrag::CaptionMove { snap_secs, .. })
            | Some(ActiveTimelineDrag::CaptionTrim { snap_secs, .. }) => *snap_secs,
            Some(ActiveTimelineDrag::Slip { .. })
            | Some(ActiveTimelineDrag::Marquee { .. })
            | Some(ActiveTimelineDrag::FadeIn { .. })
            | Some(ActiveTimelineDrag::FadeOut { .. })
            | Some(ActiveTimelineDrag::VolumeDrag { .. })
            | None => None,
        }
    }

    pub(super) fn dragged_clip_id(&self) -> Option<ClipId> {
        match &self.active_drag {
            Some(ActiveTimelineDrag::Move { clip_id, .. })
            | Some(ActiveTimelineDrag::Trim { clip_id, .. })
            | Some(ActiveTimelineDrag::Slip { clip_id, .. })
            | Some(ActiveTimelineDrag::Slide { clip_id, .. })
            | Some(ActiveTimelineDrag::FadeIn { clip_id, .. })
            | Some(ActiveTimelineDrag::FadeOut { clip_id, .. })
            | Some(ActiveTimelineDrag::VolumeDrag { clip_id, .. }) => Some(*clip_id),
            Some(ActiveTimelineDrag::Rolling { left_clip_id, .. }) => Some(*left_clip_id),
            Some(ActiveTimelineDrag::Marquee { .. })
            | Some(ActiveTimelineDrag::CaptionMove { .. })
            | Some(ActiveTimelineDrag::CaptionTrim { .. })
            | None => None,
        }
    }

    pub(super) fn dragged_caption_id(&self) -> Option<CaptionId> {
        match &self.active_drag {
            Some(ActiveTimelineDrag::CaptionMove { caption_id, .. })
            | Some(ActiveTimelineDrag::CaptionTrim { caption_id, .. }) => Some(*caption_id),
            _ => None,
        }
    }
}

/// Page-turn auto-scroll helper: keeps `playhead_secs` visible while playing by advancing
/// `state.scroll_secs` whenever the playhead crosses past the right trigger zone (88% of viewport)
/// or jumps behind the left edge, placing it comfortably near the left margin (12% of viewport).
pub(super) fn apply_follow_playhead_scroll(
    state: &mut TimelineViewState,
    playhead_secs: f32,
    visible_secs: f32,
    is_playing: bool,
) -> bool {
    if !state.follow_playhead
        || !is_playing
        || !playhead_secs.is_finite()
        || !visible_secs.is_finite()
        || visible_secs <= 0.05
        || state.active_drag.is_some()
        || state.pan_drag.is_some()
        || state.hscroll_drag.is_some()
    {
        return false;
    }
    let playhead = playhead_secs.max(0.0);
    let left_edge = state.scroll_secs.max(0.0);
    let right_trigger = left_edge + visible_secs * 0.88;
    if playhead > right_trigger || playhead < left_edge {
        let next = (playhead - visible_secs * 0.12).max(0.0);
        if (next - state.scroll_secs).abs() > 1e-4 {
            state.scroll_secs = next;
            return true;
        }
    }
    false
}

pub(super) struct TrackSlot {
    pub(super) id: TrackId,
    pub(super) name: String,
    pub(super) kind: TrackKind,
    pub(super) muted: bool,
    pub(super) locked: bool,
    pub(super) solo: bool,
    pub(super) rect: Rect,
}

pub(super) struct PointerSnapshot {
    pub(super) primary_down: bool,
    pub(super) ptr_pos: Option<Pos2>,
}

/// Resets stale drag states on focus loss / button release / undo removal, and updates MMB panning.
pub(super) fn update_pointer_and_pan_state(
    ui: &egui::Ui,
    project: &Project,
    canvas_rect: Rect,
    enabled: bool,
    state: &mut TimelineViewState,
) -> PointerSnapshot {
    let (primary_down, mmb_pressed, mmb_down, ptr_pos, focused) = if enabled {
        ui.input(|i| {
            (
                i.pointer.primary_down(),
                i.pointer.button_pressed(PointerButton::Middle),
                i.pointer.button_down(PointerButton::Middle),
                i.pointer.interact_pos().or_else(|| i.pointer.hover_pos()),
                i.focused,
            )
        })
    } else {
        (false, false, false, None, false)
    };

    if enabled {
        if !focused || !primary_down {
            if state.active_drag.is_some()
                && !matches!(state.active_drag, Some(ActiveTimelineDrag::Marquee { .. }))
                && (!focused || ui.input(|i| !i.pointer.primary_released()))
            {
                state.active_drag = None;
            }
            if state.hscroll_drag.is_some() {
                state.hscroll_drag = None;
            }
        }
        if !focused {
            state.pan_drag = None;
            if matches!(state.active_drag, Some(ActiveTimelineDrag::Marquee { .. })) {
                state.active_drag = None;
            }
        }
        let drag_valid = match &state.active_drag {
            None | Some(ActiveTimelineDrag::Marquee { .. }) => true,
            Some(ActiveTimelineDrag::Move { clip_id, .. })
            | Some(ActiveTimelineDrag::Trim { clip_id, .. })
            | Some(ActiveTimelineDrag::Slip { clip_id, .. })
            | Some(ActiveTimelineDrag::Slide { clip_id, .. })
            | Some(ActiveTimelineDrag::FadeIn { clip_id, .. })
            | Some(ActiveTimelineDrag::FadeOut { clip_id, .. })
            | Some(ActiveTimelineDrag::VolumeDrag { clip_id, .. }) => {
                project.timeline.find_clip(*clip_id).is_some()
            }
            Some(ActiveTimelineDrag::Rolling {
                left_clip_id,
                right_clip_id,
                ..
            }) => {
                project.timeline.find_clip(*left_clip_id).is_some()
                    && project.timeline.find_clip(*right_clip_id).is_some()
            }
            Some(ActiveTimelineDrag::CaptionMove { caption_id, .. })
            | Some(ActiveTimelineDrag::CaptionTrim { caption_id, .. }) => {
                !project.timeline.captions_locked
                    && project.timeline.find_caption(*caption_id).is_some()
            }
        };
        if !drag_valid {
            state.active_drag = None;
        }
        if mmb_pressed
            && state.active_drag.is_none()
            && state.hscroll_drag.is_none()
            && ui.rect_contains_pointer(canvas_rect)
            && let Some(ptr) = ptr_pos
        {
            state.pan_drag = Some((ptr.x, state.scroll_secs));
        }
        if let Some((anchor_x, start_scroll)) = state.pan_drag {
            if mmb_down {
                if let Some(ptr) = ptr_pos {
                    state.scroll_secs =
                        apply_pan_drag(start_scroll, anchor_x, ptr.x, state.px_per_sec);
                }
                ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            } else {
                state.pan_drag = None;
            }
        }
    }

    PointerSnapshot {
        primary_down,
        ptr_pos,
    }
}

pub(super) fn apply_pan_drag(
    start_scroll: f32,
    anchor_x: f32,
    current_x: f32,
    px_per_sec: f32,
) -> f32 {
    (start_scroll - (current_x - anchor_x) / px_per_sec.max(1.0)).max(0.0)
}

pub(super) fn compute_hscroll_metrics_for_total(
    total_secs: f32,
    visible_secs: f32,
    scroll_secs: f32,
    track_w: f32,
) -> HScrollMetrics {
    let visible = visible_secs.max(0.001);
    let total = total_secs.max(visible);
    let max_scroll = (total - visible).max(0.0);
    let thumb_frac = (visible / total).clamp(0.0, 1.0);
    let min_thumb = HSCROLL_MIN_THUMB_W.min(track_w);
    let thumb_w = (track_w * thumb_frac).clamp(min_thumb, track_w);
    let travel = (track_w - thumb_w).max(0.0);
    let pos_frac = if max_scroll > 1e-4 {
        (scroll_secs.max(0.0) / max_scroll).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let thumb_offset_x = pos_frac * travel;
    HScrollMetrics {
        total_secs: total,
        max_scroll,
        thumb_w,
        thumb_offset_x,
        travel,
    }
}

pub(super) fn compute_hscroll_metrics(
    timeline_dur_secs: f32,
    visible_secs: f32,
    scroll_secs: f32,
    track_w: f32,
) -> HScrollMetrics {
    let visible = visible_secs.max(0.001);
    let total_secs = (timeline_dur_secs.max(0.0) + 10.0).max(visible + scroll_secs.max(0.0));
    compute_hscroll_metrics_for_total(total_secs, visible, scroll_secs, track_w)
}

pub(super) fn scroll_secs_from_thumb_left(
    thumb_left: f32,
    track_left: f32,
    travel: f32,
    max_scroll: f32,
) -> f32 {
    if travel > 0.5 && max_scroll > 1e-4 {
        (((thumb_left - track_left) / travel).clamp(0.0, 1.0) * max_scroll).max(0.0)
    } else {
        0.0
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_timeline_wheel(
    state: &mut TimelineViewState,
    scroll_delta: Vec2,
    zoom_delta: f32,
    ctrl_or_cmd: bool,
    shift: bool,
    over_ruler: bool,
    hover_x: f32,
    canvas_left: f32,
) -> WheelAction {
    if (zoom_delta - 1.0).abs() > 0.001 || (ctrl_or_cmd && scroll_delta.y.abs() > 0.1) {
        let factor = if (zoom_delta - 1.0).abs() > 0.001 {
            zoom_delta.clamp(0.5, 2.0)
        } else {
            (1.0 + scroll_delta.y * 0.0025).clamp(0.5, 2.0)
        };
        let anchor_t = state.x_to_secs(hover_x, canvas_left);
        state.px_per_sec = (state.px_per_sec * factor).clamp(15.0, 400.0);
        let rel_x = (hover_x - canvas_left).max(0.0);
        state.scroll_secs = (anchor_t as f32 - rel_x / state.px_per_sec).max(0.0);
        return WheelAction::Zoomed;
    }

    if (shift || over_ruler) && (scroll_delta.x.abs() > 0.1 || scroll_delta.y.abs() > 0.1) {
        let h_delta = scroll_delta.x + scroll_delta.y;
        state.scroll_secs = (state.scroll_secs - h_delta / state.px_per_sec).max(0.0);
        return WheelAction::ScrolledHorizontal { consumed_all: true };
    }

    if scroll_delta.x.abs() > 0.1 {
        state.scroll_secs = (state.scroll_secs - scroll_delta.x / state.px_per_sec).max(0.0);
        return WheelAction::ScrolledHorizontal {
            consumed_all: false,
        };
    }

    WheelAction::None
}

pub(super) fn max_audio_fade_for_clip(clip_dur: Time) -> Time {
    Time((clip_dur.0 / 2).max(0)).min(Time::from_secs_f64(AUDIO_FADE_MAX_SECS))
}

/// Maps clip audio gain in dB (`-48.0..=+12.0`, with `0.0 dB` at 60% height from the bottom
/// of the waveform band) to a screen-space `y` coordinate inside `clip_rect`.
pub(super) fn audio_gain_db_to_y(gain_db: f32, clip_rect: Rect) -> f32 {
    let y_top = (clip_rect.top() + 16.0).min(clip_rect.bottom() - 2.0);
    let y_bot = (clip_rect.bottom() - 3.0).max(y_top);
    let db = gain_db.clamp(AUDIO_GAIN_MIN_DB, AUDIO_GAIN_MAX_DB);
    let norm = if db >= 0.0 {
        0.60 + (db / AUDIO_GAIN_MAX_DB) * 0.40
    } else {
        0.60 * (1.0 + db / AUDIO_GAIN_MIN_DB.abs())
    };
    y_bot - norm.clamp(0.0, 1.0) * (y_bot - y_top)
}

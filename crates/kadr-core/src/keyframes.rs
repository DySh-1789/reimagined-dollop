use crate::time::Time;
use serde::{Deserialize, Serialize};

/// Interpolation curve used between a keyframe and the following keyframe.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Easing {
    #[default]
    Linear,
    EaseIn,
    EaseOut,
    EaseInOut,
    Hold,
}

/// Single keyframe sample at a clip-local timestamp.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Keyframe {
    pub time: Time,
    pub value: f32,
    #[serde(default)]
    pub easing: Easing,
}

/// Animatable clip parameter identifier.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum KeyframeParam {
    PosX,
    PosY,
    ScaleX,
    ScaleY,
    RotationDeg,
    Opacity,
    Brightness,
    Contrast,
    Saturation,
    VolumeDb,
}

/// Sorted sequence of keyframes for a single scalar parameter.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KeyframeTrack {
    pub keys: Vec<Keyframe>,
}

impl KeyframeTrack {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// Inserts or replaces a keyframe at `time` (clamped to `>= Time::ZERO`, replacing any
    /// existing key within `<= 1` tick), keeping `keys` sorted by `time`. Non-finite values are ignored.
    pub fn set(&mut self, time: Time, value: f32, easing: Easing) {
        if !value.is_finite() {
            return;
        }
        let time = time.max(Time::ZERO);
        let pos = self.keys.partition_point(|k| k.time < time);
        if pos > 0 && self.keys[pos - 1].time.0.abs_diff(time.0) <= 1 {
            let existing = &mut self.keys[pos - 1];
            existing.time = time;
            existing.value = value;
            existing.easing = easing;
            return;
        }
        if pos < self.keys.len() && self.keys[pos].time.0.abs_diff(time.0) <= 1 {
            let existing = &mut self.keys[pos];
            existing.time = time;
            existing.value = value;
            existing.easing = easing;
            return;
        }
        self.keys.insert(
            pos,
            Keyframe {
                time,
                value,
                easing,
            },
        );
    }

    /// Removes the keyframe at `time` (clamped to `>= Time::ZERO`, within `<= 1` tick).
    /// Returns `true` if a key was removed.
    pub fn remove(&mut self, time: Time) -> bool {
        let time = time.max(Time::ZERO);
        if let Some(idx) = self
            .keys
            .iter()
            .position(|k| k.time.0.abs_diff(time.0) <= 1)
        {
            self.keys.remove(idx);
            true
        } else {
            false
        }
    }

    pub fn clear(&mut self) {
        self.keys.clear();
    }

    /// Evaluates the track at clip-local timestamp `local_t` without heap allocations.
    #[inline]
    pub fn sample(&self, local_t: Time, default: f32) -> f32 {
        let safe_default = if default.is_finite() { default } else { 0.0 };
        if self.keys.is_empty() {
            return safe_default;
        }
        let local_t = local_t.max(Time::ZERO);
        let idx = self.keys.partition_point(|k| k.time <= local_t);
        if idx == 0 {
            let v = self.keys[0].value;
            return if v.is_finite() { v } else { safe_default };
        }
        if idx >= self.keys.len() {
            let v = self.keys[self.keys.len() - 1].value;
            return if v.is_finite() { v } else { safe_default };
        }
        let a = self.keys[idx - 1];
        let b = self.keys[idx];
        if a.easing == Easing::Hold {
            return if a.value.is_finite() {
                a.value
            } else {
                safe_default
            };
        }
        let dt = (b.time.0 as i128) - (a.time.0 as i128);
        if dt <= 0 {
            return if b.value.is_finite() {
                b.value
            } else {
                safe_default
            };
        }
        if !a.value.is_finite() || !b.value.is_finite() {
            return if a.value.is_finite() {
                a.value
            } else if b.value.is_finite() {
                b.value
            } else {
                safe_default
            };
        }
        let elapsed = (local_t.0 as i128) - (a.time.0 as i128);
        let t = ((elapsed as f64) / (dt as f64)).clamp(0.0, 1.0);
        let u = match a.easing {
            Easing::Linear => t,
            Easing::EaseIn => t * t,
            Easing::EaseOut => {
                let inv = 1.0 - t;
                1.0 - inv * inv
            }
            Easing::EaseInOut => t * t * (3.0 - 2.0 * t),
            Easing::Hold => 0.0,
        };
        let out = (a.value as f64 + (b.value as f64 - a.value as f64) * u) as f32;
        if out.is_finite() { out } else { safe_default }
    }

    /// Returns the timestamp of the closest keyframe strictly before `local_t`.
    pub fn nearest_prev(&self, local_t: Time) -> Option<Time> {
        let local_t = local_t.max(Time::ZERO);
        let idx = self.keys.partition_point(|k| k.time < local_t);
        (idx > 0).then(|| self.keys[idx - 1].time)
    }

    /// Returns the timestamp of the closest keyframe strictly after `local_t`.
    pub fn nearest_next(&self, local_t: Time) -> Option<Time> {
        let local_t = local_t.max(Time::ZERO);
        let idx = self.keys.partition_point(|k| k.time <= local_t);
        self.keys.get(idx).map(|k| k.time)
    }

    /// Splits keys into `(< local_split)` and `(>= local_split)` shifted by `-local_split`.
    ///
    /// Note: When `local_split` falls strictly between two keyframes, the inserted boundary
    /// keyframe at `Time::ZERO` preserves the sampled value and copies the preceding keyframe's
    /// `Easing` variant. Because [`Easing`] has no Bezier control points or tangent handles,
    /// nonlinear curves (`EaseIn`, `EaseOut`, `EaseInOut`) are approximated rather than subdivided.
    pub fn split_at(&self, local_split: Time) -> (Self, Self) {
        let local_split = local_split.max(Time::ZERO);
        let mut left = Vec::new();
        let mut right = Vec::new();
        let mut has_exact_split = false;
        for k in &self.keys {
            if k.time < local_split {
                left.push(*k);
            } else {
                if k.time.0.abs_diff(local_split.0) <= 1 {
                    has_exact_split = true;
                }
                right.push(Keyframe {
                    time: k.time.saturating_sub(local_split),
                    value: k.value,
                    easing: k.easing,
                });
            }
        }
        if !has_exact_split && !left.is_empty() && !right.is_empty() {
            let boundary_val = self.sample(local_split, 0.0);
            let boundary_easing = left[left.len() - 1].easing;
            if boundary_val.is_finite() {
                right.insert(
                    0,
                    Keyframe {
                        time: Time::ZERO,
                        value: boundary_val,
                        easing: boundary_easing,
                    },
                );
            }
        }
        (Self { keys: left }, Self { keys: right })
    }

    /// Shifts clip-local keyframes when the clip's left edge is trimmed by `delta`
    /// (`delta > 0` trims inward, `delta < 0` extends outward), keeping all timestamps `>= Time::ZERO`
    /// and preserving the curve value at the new `Time::ZERO` boundary.
    ///
    /// Note: When trimming into the interior of an easing span, the inserted `Time::ZERO` keyframe
    /// copies the preceding keyframe's `Easing` variant; nonlinear curves are approximated rather
    /// than subdivided (see [`Self::split_at`]).
    pub(crate) fn shift_on_left_trim(&mut self, delta: Time) {
        if self.keys.is_empty() || delta == Time::ZERO {
            return;
        }
        if delta < Time::ZERO {
            let add = Time(delta.0.saturating_neg());
            for k in &mut self.keys {
                k.time = k.time.saturating_add(add);
            }
            return;
        }
        let first_keep = self.keys.partition_point(|k| k.time < delta);
        if first_keep == 0 {
            for k in &mut self.keys {
                k.time = k.time.saturating_sub(delta).max(Time::ZERO);
            }
            return;
        }
        let has_exact_boundary = self
            .keys
            .get(first_keep)
            .is_some_and(|k| k.time.0.abs_diff(delta.0) <= 1);
        let boundary_val = self.sample(delta, 0.0);
        let boundary_easing = self.keys[first_keep - 1].easing;
        self.keys.drain(..first_keep);
        for k in &mut self.keys {
            k.time = k.time.saturating_sub(delta).max(Time::ZERO);
        }
        if !has_exact_boundary && boundary_val.is_finite() {
            self.keys.insert(
                0,
                Keyframe {
                    time: Time::ZERO,
                    value: boundary_val,
                    easing: boundary_easing,
                },
            );
        }
    }
}

/// Collection of all animatable parameter tracks belonging to a `Clip`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ClipKeyframes {
    #[serde(default)]
    pub pos_x: KeyframeTrack,
    #[serde(default)]
    pub pos_y: KeyframeTrack,
    #[serde(default)]
    pub scale_x: KeyframeTrack,
    #[serde(default)]
    pub scale_y: KeyframeTrack,
    #[serde(default)]
    pub rotation_deg: KeyframeTrack,
    #[serde(default)]
    pub opacity: KeyframeTrack,
    #[serde(default)]
    pub brightness: KeyframeTrack,
    #[serde(default)]
    pub contrast: KeyframeTrack,
    #[serde(default)]
    pub saturation: KeyframeTrack,
    #[serde(default)]
    pub volume_db: KeyframeTrack,
}

impl ClipKeyframes {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.pos_x.is_empty()
            && self.pos_y.is_empty()
            && self.scale_x.is_empty()
            && self.scale_y.is_empty()
            && self.rotation_deg.is_empty()
            && self.opacity.is_empty()
            && self.brightness.is_empty()
            && self.contrast.is_empty()
            && self.saturation.is_empty()
            && self.volume_db.is_empty()
    }

    pub fn track(&self, param: KeyframeParam) -> &KeyframeTrack {
        match param {
            KeyframeParam::PosX => &self.pos_x,
            KeyframeParam::PosY => &self.pos_y,
            KeyframeParam::ScaleX => &self.scale_x,
            KeyframeParam::ScaleY => &self.scale_y,
            KeyframeParam::RotationDeg => &self.rotation_deg,
            KeyframeParam::Opacity => &self.opacity,
            KeyframeParam::Brightness => &self.brightness,
            KeyframeParam::Contrast => &self.contrast,
            KeyframeParam::Saturation => &self.saturation,
            KeyframeParam::VolumeDb => &self.volume_db,
        }
    }

    pub fn track_mut(&mut self, param: KeyframeParam) -> &mut KeyframeTrack {
        match param {
            KeyframeParam::PosX => &mut self.pos_x,
            KeyframeParam::PosY => &mut self.pos_y,
            KeyframeParam::ScaleX => &mut self.scale_x,
            KeyframeParam::ScaleY => &mut self.scale_y,
            KeyframeParam::RotationDeg => &mut self.rotation_deg,
            KeyframeParam::Opacity => &mut self.opacity,
            KeyframeParam::Brightness => &mut self.brightness,
            KeyframeParam::Contrast => &mut self.contrast,
            KeyframeParam::Saturation => &mut self.saturation,
            KeyframeParam::VolumeDb => &mut self.volume_db,
        }
    }

    /// Returns a sorted, deduplicated list of all keyframe timestamps across all tracks.
    pub fn all_times(&self) -> Vec<Time> {
        let tracks = [
            &self.pos_x,
            &self.pos_y,
            &self.scale_x,
            &self.scale_y,
            &self.rotation_deg,
            &self.opacity,
            &self.brightness,
            &self.contrast,
            &self.saturation,
            &self.volume_db,
        ];
        let mut times = Vec::new();
        for trk in tracks {
            for k in &trk.keys {
                times.push(k.time);
            }
        }
        times.sort_unstable();
        times.dedup();
        times
    }

    /// Splits all tracks at `local_split`: left receives keys `< local_split`,
    /// right receives keys `>= local_split` shifted by `-local_split`.
    pub fn split_at(&self, local_split: Time) -> (ClipKeyframes, ClipKeyframes) {
        let (pos_x_l, pos_x_r) = self.pos_x.split_at(local_split);
        let (pos_y_l, pos_y_r) = self.pos_y.split_at(local_split);
        let (scale_x_l, scale_x_r) = self.scale_x.split_at(local_split);
        let (scale_y_l, scale_y_r) = self.scale_y.split_at(local_split);
        let (rot_l, rot_r) = self.rotation_deg.split_at(local_split);
        let (op_l, op_r) = self.opacity.split_at(local_split);
        let (br_l, br_r) = self.brightness.split_at(local_split);
        let (con_l, con_r) = self.contrast.split_at(local_split);
        let (sat_l, sat_r) = self.saturation.split_at(local_split);
        let (vol_l, vol_r) = self.volume_db.split_at(local_split);
        (
            ClipKeyframes {
                pos_x: pos_x_l,
                pos_y: pos_y_l,
                scale_x: scale_x_l,
                scale_y: scale_y_l,
                rotation_deg: rot_l,
                opacity: op_l,
                brightness: br_l,
                contrast: con_l,
                saturation: sat_l,
                volume_db: vol_l,
            },
            ClipKeyframes {
                pos_x: pos_x_r,
                pos_y: pos_y_r,
                scale_x: scale_x_r,
                scale_y: scale_y_r,
                rotation_deg: rot_r,
                opacity: op_r,
                brightness: br_r,
                contrast: con_r,
                saturation: sat_r,
                volume_db: vol_r,
            },
        )
    }

    /// Shifts all tracks when the clip's left edge is trimmed by `delta`.
    pub(crate) fn shift_on_left_trim(&mut self, delta: Time) {
        if delta == Time::ZERO || self.is_empty() {
            return;
        }
        self.pos_x.shift_on_left_trim(delta);
        self.pos_y.shift_on_left_trim(delta);
        self.scale_x.shift_on_left_trim(delta);
        self.scale_y.shift_on_left_trim(delta);
        self.rotation_deg.shift_on_left_trim(delta);
        self.opacity.shift_on_left_trim(delta);
        self.brightness.shift_on_left_trim(delta);
        self.contrast.shift_on_left_trim(delta);
        self.saturation.shift_on_left_trim(delta);
        self.volume_db.shift_on_left_trim(delta);
    }
}

use super::{
    Command, EditError, TimelineDelta, TrimEdge, ensure_unlocked, expand_linked,
    prune_invalid_transitions_on_track,
};
use crate::clip::{ClipId, LinkId};
use crate::project::Project;
use crate::time::Time;
use crate::timeline::TrackId;
use std::collections::{BTreeSet, HashMap};

// ---------------------------------------------------------------------------
// RippleDelete
// ---------------------------------------------------------------------------

/// Removes selected clips (and linked siblings unless `unlinked`) and closes the resulting gaps
/// on each affected track by shifting subsequent clips left while preserving A/V link sync and
/// valid transitions.
#[derive(Debug)]
pub struct RippleDelete {
    pub clip_ids: Vec<ClipId>,
    pub unlinked: bool,
    prev_delta: Option<TimelineDelta>,
}

impl RippleDelete {
    pub fn new(clip_ids: Vec<ClipId>, unlinked: bool) -> Self {
        Self {
            clip_ids,
            unlinked,
            prev_delta: None,
        }
    }
}

impl Command for RippleDelete {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        if self.clip_ids.is_empty() {
            return Ok(());
        }
        let targets: BTreeSet<ClipId> =
            expand_linked(&project.timeline, &self.clip_ids, self.unlinked)?
                .into_iter()
                .collect();
        for trk in project.timeline.all_tracks() {
            if trk.locked && trk.clips.iter().any(|c| targets.contains(&c.id)) {
                return Err(EditError::TrackLocked(trk.id));
            }
        }
        let backup = project.timeline.clone();

        // 1. Remove target clips and compute each surviving clip's initial per-track ripple shift.
        let mut shifts: HashMap<ClipId, Time> = HashMap::new();
        let mut all_removed_spans: Vec<(Time, Time)> = Vec::new();
        for trk in project.timeline.all_tracks_mut() {
            let mut removed_spans: Vec<(Time, Time)> = trk
                .clips
                .iter()
                .filter(|c| targets.contains(&c.id))
                .map(|c| (c.timeline_start, c.duration))
                .collect();
            all_removed_spans.extend(removed_spans.iter().copied());
            trk.clips.retain(|c| !targets.contains(&c.id));
            removed_spans.sort_by_key(|(start, _)| *start);
            for c in &trk.clips {
                let mut s = Time::ZERO;
                for &(rem_start, rem_dur) in &removed_spans {
                    if c.timeline_start >= rem_start {
                        s = s.saturating_add(rem_dur);
                    }
                }
                shifts.insert(c.id, s);
            }
        }

        // 2. When linked editing is active, propagate shifts across surviving LinkId groups so
        //    asymmetric deletions (e.g. silent video or trimmed audio) never desync downstream A/V.
        let mut link_groups: HashMap<LinkId, Vec<(TrackId, ClipId)>> = HashMap::new();
        if !self.unlinked {
            for trk in project.timeline.all_tracks() {
                for c in &trk.clips {
                    if let Some(lid) = c.link {
                        link_groups.entry(lid).or_default().push((trk.id, c.id));
                    }
                }
            }
            for members in link_groups.values() {
                let max_s = members
                    .iter()
                    .filter_map(|(_, cid)| shifts.get(cid).copied())
                    .max()
                    .unwrap_or(Time::ZERO);
                if max_s > Time::ZERO {
                    for &(trk_id, cid) in members {
                        if project
                            .timeline
                            .find_track(trk_id)
                            .is_some_and(|t| t.locked)
                        {
                            project.timeline = backup;
                            return Err(EditError::TrackLocked(trk_id));
                        }
                        shifts.insert(cid, max_s);
                    }
                }
            }
        }

        // 3. Monotonic fixed-point clamp: guarantee non-negative start and zero overlap on every
        //    track while keeping every linked group strictly synchronized (`shift[v] == shift[a]`).
        let raw_shifts = shifts.clone();
        let mut changed = true;
        while changed {
            changed = false;
            for trk in project.timeline.all_tracks() {
                let mut prev_new_end = Time::ZERO;
                for c in &trk.clips {
                    let cur = shifts.get(&c.id).copied().unwrap_or(Time::ZERO);
                    let max_allowed =
                        Time(c.timeline_start.0.saturating_sub(prev_new_end.0).max(0));
                    let clamped = Time(cur.0.min(max_allowed.0));
                    if clamped != cur {
                        shifts.insert(c.id, clamped);
                        changed = true;
                    }
                    prev_new_end = c
                        .timeline_start
                        .saturating_sub(clamped)
                        .saturating_add(c.duration);
                }
            }
            if !self.unlinked {
                for members in link_groups.values() {
                    let min_s = members
                        .iter()
                        .filter_map(|(_, cid)| shifts.get(cid).copied())
                        .min()
                        .unwrap_or(Time::ZERO);
                    for &(_, cid) in members {
                        if let Some(s) = shifts.get_mut(&cid)
                            && *s > min_s
                        {
                            *s = min_s;
                            changed = true;
                        }
                    }
                }
            }
        }

        // Compute effective removed spans matching the actual post-clamp shifts before mutating
        // clip starts so captions and titles stay synchronized when Step 3 clamps a ripple.
        let mut sorted_spans = all_removed_spans;
        sorted_spans.sort_by_key(|(start, _)| *start);
        let was_clamped = raw_shifts
            .iter()
            .any(|(cid, &raw_s)| shifts.get(cid).copied().unwrap_or(Time::ZERO) < raw_s);
        let effective_spans: Vec<(Time, Time)> = if was_clamped {
            let mut eff = Vec::new();
            let mut cum_eff = Time::ZERO;
            for (rem_start, rem_dur) in sorted_spans {
                if rem_dur <= Time::ZERO {
                    continue;
                }
                let min_actual = shifts
                    .iter()
                    .filter(|(cid, _)| {
                        raw_shifts.get(cid).copied().unwrap_or(Time::ZERO) > Time::ZERO
                    })
                    .filter_map(|(cid, &actual)| {
                        let (_, c) = project.timeline.find_clip(*cid)?;
                        (c.timeline_start >= rem_start).then_some(actual)
                    })
                    .min();
                let eff_dur = if let Some(actual) = min_actual {
                    actual.saturating_sub(cum_eff).min(rem_dur).max(Time::ZERO)
                } else {
                    rem_dur
                };
                if eff_dur > Time::ZERO {
                    eff.push((rem_start, eff_dur));
                    cum_eff = cum_eff.saturating_add(eff_dur);
                }
            }
            eff
        } else {
            sorted_spans
        };

        // 4. Commit computed shifts and prune invalidated transitions/markers.
        let mut rollback_err: Option<EditError> = None;
        'tracks: for trk in project.timeline.all_tracks_mut() {
            for c in &mut trk.clips {
                if let Some(&s) = shifts.get(&c.id)
                    && s > Time::ZERO
                {
                    let Some(next_start) = c.timeline_start.checked_sub(s) else {
                        rollback_err =
                            Some(EditError::InvalidEdit("ripple delete timestamp underflow"));
                        break 'tracks;
                    };
                    c.timeline_start = next_start;
                }
            }
            trk.sort_clips();
            prune_invalid_transitions_on_track(trk, &project.media);
        }
        if let Some(err) = rollback_err {
            project.timeline = backup;
            return Err(err);
        }
        project.timeline.prune_orphan_clip_markers();
        if !effective_spans.is_empty() {
            project
                .timeline
                .shift_captions_for_removed_spans(&effective_spans);
            project
                .timeline
                .shift_titles_for_removed_spans(&effective_spans);
        }

        if let Err(e) = project.timeline.validate(&project.media) {
            project.timeline = backup;
            return Err(e.into());
        }
        self.prev_delta = Some(TimelineDelta::from_diff(backup, &project.timeline));
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(delta) = self.prev_delta.take() {
            delta.restore(&mut project.timeline);
        }
    }

    fn label(&self) -> &str {
        "Ripple Delete"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// RippleTrim
// ---------------------------------------------------------------------------

/// Trims a clip's left or right edge and ripples all subsequent clips on affected tracks
/// so no gap or overlap is created.
#[derive(Debug)]
pub struct RippleTrim {
    pub clip_id: ClipId,
    pub edge: TrimEdge,
    pub delta: Time,
    pub unlinked: bool,
    prev_delta: Option<TimelineDelta>,
}

impl RippleTrim {
    pub fn new(clip_id: ClipId, edge: TrimEdge, delta: Time, unlinked: bool) -> Self {
        Self {
            clip_id,
            edge,
            delta,
            unlinked,
            prev_delta: None,
        }
    }
}

impl Command for RippleTrim {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        if self.delta == Time::ZERO {
            return Ok(());
        }
        let targets: BTreeSet<ClipId> =
            expand_linked(&project.timeline, &[self.clip_id], self.unlinked)?
                .into_iter()
                .collect();
        for trk in project.timeline.all_tracks() {
            if trk.locked && trk.clips.iter().any(|c| targets.contains(&c.id)) {
                return Err(EditError::TrackLocked(trk.id));
            }
        }
        let backup = project.timeline.clone();
        let primary_bounds = project
            .timeline
            .find_clip(self.clip_id)
            .map(|(_, c)| (c.timeline_start, c.timeline_end()));
        let shift_per_target = match self.edge {
            TrimEdge::Right => self.delta,
            TrimEdge::Left => -self.delta,
        };

        // 1. Apply the edge trim directly to each target clip and compute initial per-clip
        //    downstream ripple shifts on the tracks containing those targets.
        let mut shifts: HashMap<ClipId, Time> = HashMap::new();
        let mut primary_actual_delta = self.delta;
        let mut trim_overflow = false;
        for trk in project.timeline.all_tracks_mut() {
            let mut cumulative = Time::ZERO;
            for c in &mut trk.clips {
                if targets.contains(&c.id) {
                    if cumulative != Time::ZERO {
                        shifts.insert(c.id, cumulative);
                    }
                    let this_shift = match self.edge {
                        TrimEdge::Right => {
                            let Some(new_dur) = c.duration.checked_add(self.delta) else {
                                trim_overflow = true;
                                break;
                            };
                            c.duration = new_dur;
                            if c.id == self.clip_id {
                                primary_actual_delta = self.delta;
                            }
                            self.delta
                        }
                        TrimEdge::Left => {
                            let speed = c.speed;
                            let prev_source_in = c.source_in;
                            let mut new_source_in =
                                prev_source_in.saturating_add(self.delta.scale(speed));
                            let Some(tentative_dur) = c.duration.checked_sub(self.delta) else {
                                trim_overflow = true;
                                break;
                            };
                            let mut clamped = false;
                            if let Some(asset) = project.media.get(c.source)
                                && !asset.is_image
                                && new_source_in.saturating_add(tentative_dur.scale(speed))
                                    > asset.duration
                            {
                                let max_in =
                                    asset.duration.saturating_sub(tentative_dur.scale(speed));
                                if new_source_in > max_in {
                                    new_source_in = max_in;
                                    clamped = true;
                                }
                            }
                            let actual_delta = if clamped && speed.num > 0 && speed.den > 0 {
                                let src_delta =
                                    (new_source_in.0 as i128) - (prev_source_in.0 as i128);
                                let tl_delta =
                                    (src_delta * (speed.den as i128)) / (speed.num as i128);
                                Time(tl_delta.clamp(i64::MIN as i128, i64::MAX as i128) as i64)
                            } else {
                                self.delta
                            };
                            let Some(new_dur) = c.duration.checked_sub(actual_delta) else {
                                trim_overflow = true;
                                break;
                            };
                            c.source_in = new_source_in;
                            c.duration = new_dur;
                            c.keyframes.shift_on_left_trim(actual_delta);
                            if c.id == self.clip_id {
                                primary_actual_delta = actual_delta;
                            }
                            Time(actual_delta.0.saturating_neg())
                        }
                    };
                    cumulative = cumulative.saturating_add(this_shift);
                } else if cumulative != Time::ZERO {
                    shifts.insert(c.id, cumulative);
                }
            }
            if trim_overflow {
                break;
            }
        }
        if trim_overflow {
            project.timeline = backup;
            return Err(EditError::InvalidEdit("ripple trim duration overflow"));
        }

        // 2. Collect surviving LinkId groups so linked downstream A/V clips stay synchronized.
        let mut link_groups: HashMap<LinkId, Vec<(TrackId, ClipId)>> = HashMap::new();
        if !self.unlinked {
            for trk in project.timeline.all_tracks() {
                for c in &trk.clips {
                    if let Some(lid) = c.link {
                        link_groups.entry(lid).or_default().push((trk.id, c.id));
                    }
                }
            }
        }

        // 3. Propagate shifts across LinkId groups & resolve overlaps/locks via monotonic
        //    fixed-point iteration for both pull-left (< 0) and push-right (> 0) trims.
        if shift_per_target < Time::ZERO {
            // Pull-left: propagate largest-magnitude negative shift across linked groups first.
            if !self.unlinked {
                for members in link_groups.values() {
                    let min_s = members
                        .iter()
                        .filter_map(|(_, cid)| shifts.get(cid).copied())
                        .min()
                        .unwrap_or(Time::ZERO);
                    if min_s < Time::ZERO {
                        for &(trk_id, cid) in members {
                            if project
                                .timeline
                                .find_track(trk_id)
                                .is_some_and(|t| t.locked)
                            {
                                project.timeline = backup;
                                return Err(EditError::TrackLocked(trk_id));
                            }
                            shifts.insert(cid, min_s);
                        }
                    }
                }
            }

            // Monotonic clamp toward 0 so no clip becomes negative or overlaps its predecessor,
            // while keeping every linked group on the exact same shift.
            let mut changed = true;
            while changed {
                changed = false;
                for trk in project.timeline.all_tracks() {
                    let mut prev_new_end = Time::ZERO;
                    for c in &trk.clips {
                        let cur = shifts.get(&c.id).copied().unwrap_or(Time::ZERO);
                        let min_start = prev_new_end;
                        let candidate = c.timeline_start.saturating_add(cur);
                        let clamped = if candidate < min_start {
                            Time((min_start - c.timeline_start).0.min(0))
                        } else {
                            cur
                        };
                        if clamped != cur {
                            shifts.insert(c.id, clamped);
                            changed = true;
                        }
                        prev_new_end = c
                            .timeline_start
                            .saturating_add(clamped)
                            .saturating_add(c.duration);
                    }
                }
                if !self.unlinked {
                    for members in link_groups.values() {
                        let least_neg = members
                            .iter()
                            .filter_map(|(_, cid)| shifts.get(cid).copied())
                            .max()
                            .unwrap_or(Time::ZERO);
                        for &(_, cid) in members {
                            let cur = shifts.get(&cid).copied().unwrap_or(Time::ZERO);
                            if cur < least_neg {
                                shifts.insert(cid, least_neg);
                                changed = true;
                            }
                        }
                    }
                }
            }
        } else {
            // Push-right: monotonically propagate positive shifts through LinkId groups and
            // downstream track collisions until no overlaps remain.
            let mut changed = true;
            while changed {
                changed = false;
                if !self.unlinked {
                    for members in link_groups.values() {
                        let max_s = members
                            .iter()
                            .filter_map(|(_, cid)| shifts.get(cid).copied())
                            .max()
                            .unwrap_or(Time::ZERO);
                        if max_s > Time::ZERO {
                            for &(trk_id, cid) in members {
                                let cur = shifts.get(&cid).copied().unwrap_or(Time::ZERO);
                                if cur < max_s {
                                    if project
                                        .timeline
                                        .find_track(trk_id)
                                        .is_some_and(|t| t.locked)
                                    {
                                        project.timeline = backup;
                                        return Err(EditError::TrackLocked(trk_id));
                                    }
                                    shifts.insert(cid, max_s);
                                    changed = true;
                                }
                            }
                        }
                    }
                }
                let mut locked_track: Option<TrackId> = None;
                for trk in project.timeline.all_tracks() {
                    let mut prev_new_end = Time::ZERO;
                    for c in &trk.clips {
                        let mut cur = shifts.get(&c.id).copied().unwrap_or(Time::ZERO);
                        let new_start = c.timeline_start.saturating_add(cur);
                        if new_start < prev_new_end {
                            if trk.locked {
                                locked_track = Some(trk.id);
                                break;
                            }
                            cur = prev_new_end - c.timeline_start;
                            shifts.insert(c.id, cur);
                            changed = true;
                        }
                        prev_new_end = c
                            .timeline_start
                            .saturating_add(cur)
                            .saturating_add(c.duration);
                    }
                    if locked_track.is_some() {
                        break;
                    }
                }
                if let Some(tid) = locked_track {
                    project.timeline = backup;
                    return Err(EditError::TrackLocked(tid));
                }
            }
        }

        // Compute effective downstream shift from Step 3 before mutating clip starts.
        let primary_downstream_shift: Option<Time> = project
            .timeline
            .find_clip(self.clip_id)
            .and_then(|(trk, c)| {
                let idx = trk.clips.iter().position(|x| x.id == c.id)?;
                trk.clips
                    .get(idx + 1)
                    .and_then(|next| shifts.get(&next.id).copied())
            });

        // 4. Commit computed shifts and prune invalidated transitions.
        for trk in project.timeline.all_tracks_mut() {
            let mut track_touched = trk.clips.iter().any(|c| targets.contains(&c.id));
            for c in &mut trk.clips {
                if let Some(&s) = shifts.get(&c.id)
                    && s != Time::ZERO
                {
                    c.timeline_start = c.timeline_start.saturating_add(s);
                    track_touched = true;
                }
            }
            if track_touched {
                trk.sort_clips();
                prune_invalid_transitions_on_track(trk, &project.media);
            }
        }

        if let Some((old_start, old_end)) = primary_bounds {
            match self.edge {
                TrimEdge::Right => {
                    let eff_delta = primary_downstream_shift.unwrap_or(primary_actual_delta);
                    if eff_delta != Time::ZERO {
                        project.timeline.shift_captions_after(old_end, eff_delta);
                        project.timeline.shift_titles_after(old_end, eff_delta);
                    }
                }
                TrimEdge::Left => {
                    let eff_shift = primary_downstream_shift
                        .unwrap_or(Time(primary_actual_delta.0.saturating_neg()));
                    if eff_shift < Time::ZERO {
                        let span_dur = Time(eff_shift.0.saturating_neg());
                        project
                            .timeline
                            .shift_captions_for_removed_spans(&[(old_start, span_dur)]);
                        project
                            .timeline
                            .shift_titles_for_removed_spans(&[(old_start, span_dur)]);
                    } else if eff_shift > Time::ZERO {
                        project.timeline.shift_captions_after(old_start, eff_shift);
                        project.timeline.shift_titles_after(old_start, eff_shift);
                    }
                }
            }
        }

        if let Err(e) = project.timeline.validate(&project.media) {
            project.timeline = backup;
            return Err(e.into());
        }
        self.prev_delta = Some(TimelineDelta::from_diff(backup, &project.timeline));
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(delta) = self.prev_delta.take() {
            delta.restore(&mut project.timeline);
        }
    }

    fn label(&self) -> &str {
        "Ripple Trim"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// RollingEdit
// ---------------------------------------------------------------------------

/// Moves the edit point between two adjacent touching clips `(left, right)` by `delta`,
/// keeping the combined duration unchanged. Also rolls matching linked junctions unless `unlinked`.
#[derive(Debug)]
pub struct RollingEdit {
    pub track_id: TrackId,
    pub left_clip_id: ClipId,
    pub right_clip_id: ClipId,
    pub delta: Time,
    pub unlinked: bool,
    prev_delta: Option<TimelineDelta>,
}

impl RollingEdit {
    pub fn new(
        track_id: TrackId,
        left_clip_id: ClipId,
        right_clip_id: ClipId,
        delta: Time,
        unlinked: bool,
    ) -> Self {
        Self {
            track_id,
            left_clip_id,
            right_clip_id,
            delta,
            unlinked,
            prev_delta: None,
        }
    }
}

impl Command for RollingEdit {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        if self.delta == Time::ZERO {
            return Ok(());
        }
        ensure_unlocked(&project.timeline, self.track_id)?;

        // Collect (track_id, left_id, right_id) pairs to roll.
        let mut pairs: Vec<(TrackId, ClipId, ClipId)> = Vec::new();
        let (junction_time, left_link, right_link) = {
            let trk = project
                .timeline
                .find_track(self.track_id)
                .ok_or(EditError::TrackNotFound(self.track_id))?;
            let li = trk
                .clips
                .iter()
                .position(|c| c.id == self.left_clip_id)
                .ok_or(EditError::ClipNotFound(self.left_clip_id))?;
            let right = trk
                .clips
                .get(li + 1)
                .filter(|c| c.id == self.right_clip_id)
                .ok_or(EditError::InvalidEdit(
                    "rolling edit requires two adjacent clips",
                ))?;
            let left = &trk.clips[li];
            if left.timeline_end() != right.timeline_start {
                return Err(EditError::InvalidEdit(
                    "rolling edit requires touching clips",
                ));
            }
            (left.timeline_end(), left.link, right.link)
        };
        pairs.push((self.track_id, self.left_clip_id, self.right_clip_id));

        let mut paired_ids: BTreeSet<ClipId> = BTreeSet::new();
        paired_ids.insert(self.left_clip_id);
        paired_ids.insert(self.right_clip_id);

        if !self.unlinked {
            for trk in project.timeline.all_tracks() {
                if trk.id == self.track_id {
                    continue;
                }
                for w in trk.clips.windows(2) {
                    let (l, r) = (&w[0], &w[1]);
                    if l.timeline_end() == junction_time
                        && r.timeline_start == junction_time
                        && ((left_link.is_some() && l.link == left_link)
                            || (right_link.is_some() && r.link == right_link))
                    {
                        if trk.locked {
                            return Err(EditError::TrackLocked(trk.id));
                        }
                        paired_ids.insert(l.id);
                        paired_ids.insert(r.id);
                        pairs.push((trk.id, l.id, r.id));
                    }
                }
            }
            for trk in project.timeline.all_tracks() {
                for c in &trk.clips {
                    let shares_link = (left_link.is_some() && c.link == left_link)
                        || (right_link.is_some() && c.link == right_link);
                    if shares_link && !paired_ids.contains(&c.id) {
                        return Err(EditError::InvalidEdit(
                            "linked clip does not share an exact rolling edit junction",
                        ));
                    }
                }
            }
        }

        let backup = project.timeline.clone();
        for (tid, lid, rid) in pairs {
            if let Some(trk) = project.timeline.find_track_mut(tid) {
                if let Some(li) = trk.clips.iter().position(|c| c.id == lid)
                    && trk.clips.get(li + 1).is_some_and(|c| c.id == rid)
                {
                    let Some(left_dur) = trk.clips[li].duration.checked_add(self.delta) else {
                        project.timeline = backup;
                        return Err(EditError::InvalidEdit("rolling edit duration overflow"));
                    };
                    let r_speed = trk.clips[li + 1].speed;
                    let Some(right_start) =
                        trk.clips[li + 1].timeline_start.checked_add(self.delta)
                    else {
                        project.timeline = backup;
                        return Err(EditError::InvalidEdit("rolling edit timestamp overflow"));
                    };
                    let Some(right_src_in) = trk.clips[li + 1]
                        .source_in
                        .checked_add(self.delta.scale(r_speed))
                    else {
                        project.timeline = backup;
                        return Err(EditError::InvalidEdit("rolling edit source_in overflow"));
                    };
                    let Some(right_dur) = trk.clips[li + 1].duration.checked_sub(self.delta) else {
                        project.timeline = backup;
                        return Err(EditError::InvalidEdit("rolling edit duration overflow"));
                    };
                    trk.clips[li].duration = left_dur;
                    trk.clips[li + 1].timeline_start = right_start;
                    trk.clips[li + 1].source_in = right_src_in;
                    trk.clips[li + 1].duration = right_dur;
                    trk.clips[li + 1].keyframes.shift_on_left_trim(self.delta);
                }
                prune_invalid_transitions_on_track(trk, &project.media);
            }
        }

        if let Err(e) = project.timeline.validate(&project.media) {
            project.timeline = backup;
            return Err(e.into());
        }
        self.prev_delta = Some(TimelineDelta::from_diff(backup, &project.timeline));
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(delta) = self.prev_delta.take() {
            delta.restore(&mut project.timeline);
        }
    }

    fn label(&self) -> &str {
        "Rolling Edit"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// SlipClip
// ---------------------------------------------------------------------------

/// Shifts a clip's `source_in` by `delta` (scaled by clip speed) without moving its
/// `timeline_start` or changing `duration`.
#[derive(Debug)]
pub struct SlipClip {
    pub clip_id: ClipId,
    pub delta: Time,
    pub unlinked: bool,
    prev_delta: Option<TimelineDelta>,
}

impl SlipClip {
    pub fn new(clip_id: ClipId, delta: Time, unlinked: bool) -> Self {
        Self {
            clip_id,
            delta,
            unlinked,
            prev_delta: None,
        }
    }
}

impl Command for SlipClip {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        if self.delta == Time::ZERO {
            return Ok(());
        }
        let targets: BTreeSet<ClipId> =
            expand_linked(&project.timeline, &[self.clip_id], self.unlinked)?
                .into_iter()
                .collect();
        for trk in project.timeline.all_tracks() {
            if trk.locked && trk.clips.iter().any(|c| targets.contains(&c.id)) {
                return Err(EditError::TrackLocked(trk.id));
            }
        }
        let backup = project.timeline.clone();
        let mut slip_overflow = false;
        for trk in project.timeline.all_tracks_mut() {
            let mut touched = false;
            for c in &mut trk.clips {
                if targets.contains(&c.id) {
                    touched = true;
                    let Some(next_in) = c.source_in.checked_add(self.delta.scale(c.speed)) else {
                        slip_overflow = true;
                        break;
                    };
                    c.source_in = next_in;
                }
            }
            if slip_overflow {
                break;
            }
            if touched {
                prune_invalid_transitions_on_track(trk, &project.media);
            }
        }
        if slip_overflow {
            project.timeline = backup;
            return Err(EditError::InvalidEdit("slip source_in overflow"));
        }
        if let Err(e) = project.timeline.validate(&project.media) {
            project.timeline = backup;
            return Err(e.into());
        }
        self.prev_delta = Some(TimelineDelta::from_diff(backup, &project.timeline));
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(delta) = self.prev_delta.take() {
            delta.restore(&mut project.timeline);
        }
    }

    fn label(&self) -> &str {
        "Slip Clip"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

// ---------------------------------------------------------------------------
// SlideClip
// ---------------------------------------------------------------------------

/// Slides a clip along its track by `delta` while compensating immediately touching left/right
/// neighbor edges so overall timeline length stays constant.
#[derive(Debug)]
pub struct SlideClip {
    pub clip_id: ClipId,
    pub delta: Time,
    pub unlinked: bool,
    prev_delta: Option<TimelineDelta>,
}

impl SlideClip {
    pub fn new(clip_id: ClipId, delta: Time, unlinked: bool) -> Self {
        Self {
            clip_id,
            delta,
            unlinked,
            prev_delta: None,
        }
    }
}

impl Command for SlideClip {
    fn apply(&mut self, project: &mut Project) -> Result<(), EditError> {
        if self.delta == Time::ZERO {
            return Ok(());
        }
        let targets: BTreeSet<ClipId> =
            expand_linked(&project.timeline, &[self.clip_id], self.unlinked)?
                .into_iter()
                .collect();
        for trk in project.timeline.all_tracks() {
            if trk.locked && trk.clips.iter().any(|c| targets.contains(&c.id)) {
                return Err(EditError::TrackLocked(trk.id));
            }
        }

        // Collect neighbor edge trims (left neighbors trim Right, right neighbors trim Left)
        // and expand across their LinkId groups when linked editing is enabled.
        let mut left_neighbors: BTreeSet<ClipId> = BTreeSet::new();
        let mut right_neighbors: BTreeSet<ClipId> = BTreeSet::new();
        for trk in project.timeline.all_tracks() {
            for (idx, c) in trk.clips.iter().enumerate() {
                if !targets.contains(&c.id) {
                    continue;
                }
                if idx > 0
                    && !targets.contains(&trk.clips[idx - 1].id)
                    && trk.clips[idx - 1].timeline_end() == c.timeline_start
                {
                    left_neighbors.insert(trk.clips[idx - 1].id);
                }
                if idx + 1 < trk.clips.len()
                    && !targets.contains(&trk.clips[idx + 1].id)
                    && trk.clips[idx + 1].timeline_start == c.timeline_end()
                {
                    right_neighbors.insert(trk.clips[idx + 1].id);
                }
            }
        }
        if !self.unlinked {
            let ln_vec: Vec<ClipId> = left_neighbors.iter().copied().collect();
            for sid in expand_linked(&project.timeline, &ln_vec, false)? {
                if !targets.contains(&sid) {
                    left_neighbors.insert(sid);
                }
            }
            let rn_vec: Vec<ClipId> = right_neighbors.iter().copied().collect();
            for sid in expand_linked(&project.timeline, &rn_vec, false)? {
                if !targets.contains(&sid) {
                    right_neighbors.insert(sid);
                }
            }
        }
        for trk in project.timeline.all_tracks() {
            if trk.locked
                && trk
                    .clips
                    .iter()
                    .any(|c| left_neighbors.contains(&c.id) || right_neighbors.contains(&c.id))
            {
                return Err(EditError::TrackLocked(trk.id));
            }
        }

        let backup = project.timeline.clone();
        let mut slide_overflow: Option<&'static str> = None;
        for trk in project.timeline.all_tracks_mut() {
            let mut touched = false;
            for c in &mut trk.clips {
                if targets.contains(&c.id) {
                    let Some(next_start) = c.timeline_start.checked_add(self.delta) else {
                        slide_overflow = Some("slide clip timestamp overflow");
                        break;
                    };
                    c.timeline_start = next_start;
                    touched = true;
                } else {
                    if left_neighbors.contains(&c.id) {
                        let Some(next_dur) = c.duration.checked_add(self.delta) else {
                            slide_overflow = Some("slide clip neighbor duration overflow");
                            break;
                        };
                        c.duration = next_dur;
                        touched = true;
                    }
                    if right_neighbors.contains(&c.id) {
                        let r_speed = c.speed;
                        let Some(next_start) = c.timeline_start.checked_add(self.delta) else {
                            slide_overflow = Some("slide clip neighbor timestamp overflow");
                            break;
                        };
                        let Some(next_in) = c.source_in.checked_add(self.delta.scale(r_speed))
                        else {
                            slide_overflow = Some("slide clip neighbor source_in overflow");
                            break;
                        };
                        let Some(next_dur) = c.duration.checked_sub(self.delta) else {
                            slide_overflow = Some("slide clip neighbor duration overflow");
                            break;
                        };
                        c.timeline_start = next_start;
                        c.source_in = next_in;
                        c.duration = next_dur;
                        c.keyframes.shift_on_left_trim(self.delta);
                        touched = true;
                    }
                }
            }
            if slide_overflow.is_some() {
                break;
            }
            if touched {
                prune_invalid_transitions_on_track(trk, &project.media);
            }
        }
        if let Some(msg) = slide_overflow {
            project.timeline = backup;
            return Err(EditError::InvalidEdit(msg));
        }

        if let Err(e) = project.timeline.validate(&project.media) {
            project.timeline = backup;
            return Err(e.into());
        }
        self.prev_delta = Some(TimelineDelta::from_diff(backup, &project.timeline));
        Ok(())
    }

    fn revert(&mut self, project: &mut Project) {
        if let Some(delta) = self.prev_delta.take() {
            delta.restore(&mut project.timeline);
        }
    }

    fn label(&self) -> &str {
        "Slide Clip"
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

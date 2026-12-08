use super::AppAction;
use kadr_core::{
    ClipId, ClipPropsSnapshot, LinkClips, Project, RemoveTransition, SetClipProps,
    SetTransitionDuration, Time, TrackId, TransitionId, UnlinkClips,
};

pub fn show(
    ui: &mut egui::Ui,
    project: &Project,
    selected_clip: Option<ClipId>,
    selected_transition: Option<(TrackId, TransitionId)>,
    actions: &mut Vec<AppAction>,
) {
    ui.heading("Inspector");
    ui.separator();

    if let Some((trk_id, tr_id)) = selected_transition
        && let Some(trk) = project.timeline.find_track(trk_id)
        && let Some(tr) = trk.transitions.iter().find(|t| t.id == tr_id)
    {
        ui.strong("Transition: Cross Dissolve");
        ui.add_space(6.0);
        let mut secs = tr.duration.as_secs_f64() as f32;
        let resp = ui.add(
            egui::Slider::new(&mut secs, 0.1..=3.0)
                .text("Duration (s)")
                .fixed_decimals(2),
        );
        if resp.changed() {
            actions.push(AppAction::ExecuteCommand(Box::new(
                SetTransitionDuration::new(
                    trk_id,
                    tr_id,
                    Time::from_secs_f64(secs as f64),
                    Some(0x7777),
                ),
            )));
        }
        ui.add_space(8.0);
        if ui.button("Remove Transition").clicked() {
            actions.push(AppAction::ExecuteCommand(Box::new(RemoveTransition::new(
                trk_id, tr_id,
            ))));
            actions.push(AppAction::SelectTransition(None));
        }
        return;
    }

    let Some(clip_id) = selected_clip else {
        ui.weak("Select a clip or transition on the timeline to inspect properties.");
        return;
    };

    let Some((trk, clip)) = project.timeline.find_clip(clip_id) else {
        ui.weak("Selection no longer exists.");
        return;
    };

    let asset_name = project
        .media
        .get(clip.source)
        .map(|a| a.name.as_str())
        .unwrap_or("Unknown");
    ui.strong(asset_name);
    ui.small(format!(
        "Track: {} · Start: {} · Dur: {}",
        trk.name,
        clip.timeline_start.format_timecode(project.settings.fps),
        clip.duration.format_timecode(project.settings.fps)
    ));
    ui.add_space(6.0);

    let mut transform = clip.transform;
    let mut opacity = clip.opacity;
    let mut audio = clip.audio;
    let (mut brightness, mut contrast, mut saturation) = clip.color_adjust();
    let mut changed = false;

    egui::ScrollArea::vertical().show(ui, |ui| {
        ui.collapsing("Transform", |ui| {
            changed |= ui
                .add(egui::Slider::new(&mut transform.x, -1.5..=1.5).text("Pos X"))
                .changed();
            changed |= ui
                .add(egui::Slider::new(&mut transform.y, -1.5..=1.5).text("Pos Y"))
                .changed();
            changed |= ui
                .add(egui::Slider::new(&mut transform.scale_x, 0.1..=3.0).text("Scale X"))
                .changed();
            changed |= ui
                .add(egui::Slider::new(&mut transform.scale_y, 0.1..=3.0).text("Scale Y"))
                .changed();
            changed |= ui
                .add(
                    egui::Slider::new(&mut transform.rotation_deg, -180.0..=180.0)
                        .text("Rotation °"),
                )
                .changed();
            changed |= ui
                .add(egui::Slider::new(&mut opacity, 0.0..=1.0).text("Opacity"))
                .changed();
            if ui.small_button("Reset Transform").clicked() {
                transform = Default::default();
                opacity = 1.0;
                changed = true;
            }
        });

        ui.collapsing("Color Adjust", |ui| {
            changed |= ui
                .add(egui::Slider::new(&mut brightness, -0.5..=0.5).text("Brightness"))
                .changed();
            changed |= ui
                .add(egui::Slider::new(&mut contrast, 0.2..=2.5).text("Contrast"))
                .changed();
            changed |= ui
                .add(egui::Slider::new(&mut saturation, 0.0..=2.5).text("Saturation"))
                .changed();
            if ui.small_button("Reset Color").clicked() {
                brightness = 0.0;
                contrast = 1.0;
                saturation = 1.0;
                changed = true;
            }
        });

        ui.collapsing("Audio", |ui| {
            changed |= ui
                .add(egui::Slider::new(&mut audio.gain_db, -48.0..=12.0).text("Gain (dB)"))
                .changed();
            changed |= ui
                .add(egui::Slider::new(&mut audio.pan, -1.0..=1.0).text("Pan"))
                .changed();
        });

        ui.add_space(6.0);
        if let Some(link) = clip.link {
            let linked_count = project.timeline.linked_clip_ids(link).len();
            ui.horizontal(|ui| {
                ui.label(format!("Linked ({linked_count} clips)"));
                if ui.button("Unlink").clicked() {
                    actions.push(AppAction::ExecuteCommand(Box::new(UnlinkClips::new(vec![
                        clip_id,
                    ]))));
                }
            });
        } else {
            ui.weak("Unlinked clip");
            let _ = LinkClips::new;
        }
    });

    if changed {
        actions.push(AppAction::ExecuteCommand(Box::new(SetClipProps::new(
            clip_id,
            ClipPropsSnapshot {
                transform,
                opacity,
                audio,
                color_adjust: (brightness, contrast, saturation),
            },
            Some(clip_id.0.as_u128() as u64),
        ))));
    }
}

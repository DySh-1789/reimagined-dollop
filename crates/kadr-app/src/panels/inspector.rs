use super::AppAction;
use crate::i18n::Language;
use crate::workspace::WorkspacePreset;
use kadr_core::{
    ClipId, ClipPropsSnapshot, LinkClips, Project, RemoveTransition, SetClipProps,
    SetTransitionDuration, Time, TrackId, TransitionId, UnlinkClips,
};
use std::collections::BTreeSet;

#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut egui::Ui,
    project: &Project,
    selected_clips: &BTreeSet<ClipId>,
    primary_selected: Option<ClipId>,
    selected_transition: Option<(TrackId, TransitionId)>,
    workspace: WorkspacePreset,
    lang: Language,
    actions: &mut Vec<AppAction>,
) {
    ui.heading(lang.t("Inspector", "Инспектор"));
    ui.separator();

    if let Some((trk_id, tr_id)) = selected_transition
        && let Some(trk) = project.timeline.find_track(trk_id)
        && let Some(tr) = trk.transitions.iter().find(|t| t.id == tr_id)
    {
        ui.strong(lang.t(
            "Transition: Cross Dissolve",
            "Переход: Наплыв (Cross Dissolve)",
        ));
        ui.add_space(6.0);
        let mut secs = tr.duration.as_secs_f64() as f32;
        let resp = ui.add(
            egui::Slider::new(&mut secs, 0.1..=3.0)
                .text(lang.t("Duration (s)", "Длительность (с)"))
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
        if ui
            .button(lang.t("Remove Transition", "Удалить переход"))
            .clicked()
        {
            actions.push(AppAction::ExecuteCommand(Box::new(RemoveTransition::new(
                trk_id, tr_id,
            ))));
            actions.push(AppAction::SelectTransition(None));
        }
        return;
    }

    if selected_clips.is_empty() {
        ui.weak(lang.t(
            "Select a clip or transition on the timeline to inspect properties.",
            "Выберите клип или переход на таймлайне для редактирования свойств.",
        ));
        return;
    }

    if selected_clips.len() > 1 {
        ui.strong(format!(
            "{} {}",
            selected_clips.len(),
            lang.t("clips selected", "клип(а/ов) выбрано")
        ));
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui
                .button(lang.t("Link Selected", "Связать выбранные"))
                .clicked()
            {
                actions.push(AppAction::ExecuteCommand(Box::new(LinkClips::new(
                    selected_clips.iter().copied().collect(),
                ))));
            }
            if ui.button(lang.t("Unlink", "Развязать")).clicked() {
                actions.push(AppAction::ExecuteCommand(Box::new(UnlinkClips::new(
                    selected_clips.iter().copied().collect(),
                ))));
            }
        });
        ui.horizontal(|ui| {
            if ui.button(lang.t("Delete (Del)", "Удалить (Del)")).clicked() {
                actions.push(AppAction::DeleteSelected);
            }
            if ui
                .button(lang.t("Ripple Delete", "Удалить со сдвигом"))
                .clicked()
            {
                actions.push(AppAction::RippleDeleteSelected);
            }
        });
        ui.separator();
    }

    let Some(clip_id) = primary_selected
        .filter(|id| selected_clips.contains(id))
        .or_else(|| selected_clips.iter().next().copied())
    else {
        return;
    };

    let Some((trk, clip)) = project.timeline.find_clip(clip_id) else {
        ui.weak(lang.t(
            "Selection no longer exists.",
            "Выбранный клип больше не существует.",
        ));
        return;
    };

    let asset_name = project
        .media
        .get(clip.source)
        .map(|a| a.name.as_str())
        .unwrap_or(lang.t("Unknown", "Неизвестно"));
    ui.strong(asset_name);
    ui.small(format!(
        "{}: {} · {}: {} · {}: {}",
        lang.t("Track", "Дорожка"),
        trk.name,
        lang.t("Start", "Начало"),
        clip.timeline_start.format_timecode(project.settings.fps),
        lang.t("Dur", "Длит"),
        clip.duration.format_timecode(project.settings.fps)
    ));
    ui.add_space(6.0);

    let mut transform = clip.transform;
    let mut opacity = clip.opacity;
    let mut audio = clip.audio;
    let (mut brightness, mut contrast, mut saturation) = clip.color_adjust();
    let mut changed = false;

    egui::ScrollArea::vertical().show(ui, |ui| {
        egui::CollapsingHeader::new(lang.t("Transform", "Трансформация"))
            .id_salt(("insp_transform", workspace.as_key()))
            .default_open(matches!(workspace, WorkspacePreset::Edit))
            .show(ui, |ui| {
                changed |= ui
                    .add(
                        egui::Slider::new(&mut transform.x, -1.5..=1.5)
                            .text(lang.t("Pos X", "Поз. X")),
                    )
                    .changed();
                changed |= ui
                    .add(
                        egui::Slider::new(&mut transform.y, -1.5..=1.5)
                            .text(lang.t("Pos Y", "Поз. Y")),
                    )
                    .changed();
                changed |= ui
                    .add(
                        egui::Slider::new(&mut transform.scale_x, 0.1..=3.0)
                            .text(lang.t("Scale X", "Масштаб X")),
                    )
                    .changed();
                changed |= ui
                    .add(
                        egui::Slider::new(&mut transform.scale_y, 0.1..=3.0)
                            .text(lang.t("Scale Y", "Масштаб Y")),
                    )
                    .changed();
                changed |= ui
                    .add(
                        egui::Slider::new(&mut transform.rotation_deg, -180.0..=180.0)
                            .text(lang.t("Rotation °", "Поворот °")),
                    )
                    .changed();
                changed |= ui
                    .add(
                        egui::Slider::new(&mut opacity, 0.0..=1.0)
                            .text(lang.t("Opacity", "Непрозрачн.")),
                    )
                    .changed();
                if ui
                    .small_button(lang.t("Reset Transform", "Сбросить трансформацию"))
                    .clicked()
                {
                    transform = Default::default();
                    opacity = 1.0;
                    changed = true;
                }
            });

        egui::CollapsingHeader::new(lang.t("Color Adjust", "Цветокоррекция"))
            .id_salt(("insp_color", workspace.as_key()))
            .default_open(matches!(
                workspace,
                WorkspacePreset::Edit | WorkspacePreset::Color
            ))
            .show(ui, |ui| {
                changed |= ui
                    .add(
                        egui::Slider::new(&mut brightness, -0.5..=0.5)
                            .text(lang.t("Brightness", "Яркость")),
                    )
                    .changed();
                changed |= ui
                    .add(
                        egui::Slider::new(&mut contrast, 0.2..=2.5)
                            .text(lang.t("Contrast", "Контраст")),
                    )
                    .changed();
                changed |= ui
                    .add(
                        egui::Slider::new(&mut saturation, 0.0..=2.5)
                            .text(lang.t("Saturation", "Насыщенность")),
                    )
                    .changed();
                if ui
                    .small_button(lang.t("Reset Color", "Сбросить цвет"))
                    .clicked()
                {
                    brightness = 0.0;
                    contrast = 1.0;
                    saturation = 1.0;
                    changed = true;
                }
            });

        egui::CollapsingHeader::new(lang.t("Audio", "Аудио"))
            .id_salt(("insp_audio", workspace.as_key()))
            .default_open(matches!(
                workspace,
                WorkspacePreset::Edit | WorkspacePreset::Audio
            ))
            .show(ui, |ui| {
                changed |= ui
                    .add(
                        egui::Slider::new(&mut audio.gain_db, -48.0..=12.0)
                            .text(lang.t("Gain (dB)", "Громкость (дБ)")),
                    )
                    .changed();
                changed |= ui
                    .add(
                        egui::Slider::new(&mut audio.pan, -1.0..=1.0)
                            .text(lang.t("Pan", "Панорама")),
                    )
                    .changed();
            });

        ui.add_space(6.0);
        if let Some(link) = clip.link {
            let linked_count = project.timeline.linked_clip_ids(link).len();
            ui.horizontal(|ui| {
                ui.label(format!(
                    "{} ({linked_count})",
                    lang.t("Linked clips", "Связано клипов")
                ));
                if ui.button(lang.t("Unlink", "Развязать")).clicked() {
                    actions.push(AppAction::ExecuteCommand(Box::new(UnlinkClips::new(vec![
                        clip_id,
                    ]))));
                }
            });
        } else {
            ui.weak(lang.t("Unlinked clip", "Несвязанный клип"));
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

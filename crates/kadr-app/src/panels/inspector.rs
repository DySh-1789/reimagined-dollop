use super::AppAction;
use crate::i18n::Language;
use crate::workspace::WorkspacePreset;
use egui::Color32;
use kadr_core::{
    Clip, ClipEffectsParams, ClipId, ClipPropsSnapshot, Easing, KeyframeParam, LinkClips, Project,
    RemoveTransition, SetClipProps, SetTransitionDuration, TICKS_PER_SECOND, Time, TrackId,
    TransitionId, UnlinkClips,
};
use std::collections::BTreeSet;
use std::ops::RangeInclusive;

/// 5 ms tolerance when matching the playhead against an existing keyframe timestamp.
const KEYFRAME_EPS_TICKS: i64 = TICKS_PER_SECOND / 200;

const ALL_EASINGS: [Easing; 5] = [
    Easing::Linear,
    Easing::EaseIn,
    Easing::EaseOut,
    Easing::EaseInOut,
    Easing::Hold,
];

const fn easing_label(easing: Easing, lang: Language) -> &'static str {
    match easing {
        Easing::Linear => lang.t("Linear", "Линейная"),
        Easing::EaseIn => lang.t("Ease In", "Ускорение"),
        Easing::EaseOut => lang.t("Ease Out", "Замедление"),
        Easing::EaseInOut => lang.t("Ease In/Out", "Плавно"),
        Easing::Hold => lang.t("Hold", "Ступенька"),
    }
}

const fn easing_to_u8(easing: Easing) -> u8 {
    match easing {
        Easing::Linear => 0,
        Easing::EaseIn => 1,
        Easing::EaseOut => 2,
        Easing::EaseInOut => 3,
        Easing::Hold => 4,
    }
}

const fn easing_from_u8(v: u8) -> Easing {
    match v {
        1 => Easing::EaseIn,
        2 => Easing::EaseOut,
        3 => Easing::EaseInOut,
        4 => Easing::Hold,
        _ => Easing::Linear,
    }
}

#[allow(clippy::too_many_arguments)]
fn keyframed_slider_row(
    ui: &mut egui::Ui,
    clip: &Clip,
    param: KeyframeParam,
    local_t: Time,
    default_easing: Easing,
    value: &mut f32,
    range: RangeInclusive<f32>,
    label: &str,
    lang: Language,
    actions: &mut Vec<AppAction>,
) -> bool {
    let track = clip.keyframes.track(param);
    let has_keys = !track.is_empty();
    let active_kf = track
        .keys
        .iter()
        .find(|k| (k.time.0 - local_t.0).abs() <= KEYFRAME_EPS_TICKS);
    let anchor_t = active_kf.map_or(local_t, |k| k.time);
    let prev_kf_time = track.nearest_prev(anchor_t);
    let next_kf_time = track.nearest_next(anchor_t);

    let mut base_prop_changed = false;

    ui.horizontal(|ui| {
        let slider_resp = ui.add(egui::Slider::new(value, range).text(label));
        if slider_resp.changed() {
            if has_keys {
                let easing = active_kf.map_or(default_easing, |k| k.easing);
                actions.push(AppAction::SetKeyframe {
                    clip_id: clip.id,
                    param,
                    time: anchor_t,
                    value: *value,
                    easing,
                });
            } else {
                base_prop_changed = true;
            }
        }

        if has_keys
            && ui
                .add_enabled(prev_kf_time.is_some(), egui::Button::new("<").small())
                .on_hover_text(lang.t("Previous keyframe", "Предыдущий ключевой кадр"))
                .clicked()
            && let Some(prev_t) = prev_kf_time
        {
            actions.push(AppAction::SeekTo(clip.timeline_start + prev_t));
        }

        let diamond_color = if active_kf.is_some() {
            Color32::from_rgb(250, 204, 21)
        } else if has_keys {
            Color32::from_rgb(217, 165, 32)
        } else {
            Color32::from_rgb(148, 163, 184)
        };
        let kf_btn = ui
            .add(
                egui::Button::new(egui::RichText::new("◆").color(diamond_color))
                    .small()
                    .frame(false),
            )
            .on_hover_text(if active_kf.is_some() {
                lang.t(
                    "Remove keyframe (right-click to clear track)",
                    "Удалить ключевой кадр (ПКМ — очистить трек)",
                )
            } else {
                lang.t(
                    "Add keyframe at playhead (right-click to clear track)",
                    "Добавить ключевой кадр (ПКМ — очистить трек)",
                )
            });

        if kf_btn.clicked() {
            if let Some(kf) = active_kf {
                actions.push(AppAction::RemoveKeyframe {
                    clip_id: clip.id,
                    param,
                    time: kf.time,
                });
            } else {
                actions.push(AppAction::SetKeyframe {
                    clip_id: clip.id,
                    param,
                    time: local_t,
                    value: *value,
                    easing: default_easing,
                });
            }
        } else if kf_btn.secondary_clicked() && has_keys {
            actions.push(AppAction::ClearKeyframes {
                clip_id: clip.id,
                param,
            });
        }

        if has_keys
            && ui
                .add_enabled(next_kf_time.is_some(), egui::Button::new(">").small())
                .on_hover_text(lang.t("Next keyframe", "Следующий ключевой кадр"))
                .clicked()
            && let Some(next_t) = next_kf_time
        {
            actions.push(AppAction::SeekTo(clip.timeline_start + next_t));
        }
    });

    base_prop_changed
}

#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut egui::Ui,
    project: &Project,
    playhead: Time,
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
    ui.add_space(4.0);

    let local_t = Time((playhead.0 - clip.timeline_start.0).clamp(0, clip.duration.0.max(0)));

    let easing_id = egui::Id::unique("kadr_inspector_kf_easing");
    let mut default_easing =
        easing_from_u8(ui.ctx().data(|d| d.get_temp::<u8>(easing_id).unwrap_or(0)));
    ui.horizontal(|ui| {
        ui.small(lang.t("Easing:", "Интерполяция:"));
        egui::ComboBox::from_id_salt("insp_kf_easing")
            .width(108.0)
            .selected_text(easing_label(default_easing, lang))
            .show_ui(ui, |ui| {
                for e in ALL_EASINGS {
                    ui.selectable_value(&mut default_easing, e, easing_label(e, lang));
                }
            });
    });
    ui.ctx()
        .data_mut(|d| d.insert_temp(easing_id, easing_to_u8(default_easing)));
    ui.add_space(4.0);

    let mut transform = clip.eval_transform(local_t);
    let mut opacity = clip.eval_opacity(local_t);
    let mut audio = clip.audio;
    audio.gain_db = clip.eval_gain_db(local_t);
    let (mut brightness, mut contrast, mut saturation) = clip.eval_color_adjust(local_t);
    let mut effects = clip.effects_params();
    let mut changed = false;
    let mut reset_transform = false;
    let mut reset_color = false;
    let mut effects_changed = false;

    egui::ScrollArea::vertical().show(ui, |ui| {
        egui::CollapsingHeader::new(lang.t("Transform", "Трансформация"))
            .id_salt(("insp_transform", workspace.as_key()))
            .default_open(matches!(workspace, WorkspacePreset::Edit))
            .show(ui, |ui| {
                changed |= keyframed_slider_row(
                    ui,
                    clip,
                    KeyframeParam::PosX,
                    local_t,
                    default_easing,
                    &mut transform.x,
                    -1.5..=1.5,
                    lang.t("Pos X", "Поз. X"),
                    lang,
                    actions,
                );
                changed |= keyframed_slider_row(
                    ui,
                    clip,
                    KeyframeParam::PosY,
                    local_t,
                    default_easing,
                    &mut transform.y,
                    -1.5..=1.5,
                    lang.t("Pos Y", "Поз. Y"),
                    lang,
                    actions,
                );
                changed |= keyframed_slider_row(
                    ui,
                    clip,
                    KeyframeParam::ScaleX,
                    local_t,
                    default_easing,
                    &mut transform.scale_x,
                    0.1..=3.0,
                    lang.t("Scale X", "Масштаб X"),
                    lang,
                    actions,
                );
                changed |= keyframed_slider_row(
                    ui,
                    clip,
                    KeyframeParam::ScaleY,
                    local_t,
                    default_easing,
                    &mut transform.scale_y,
                    0.1..=3.0,
                    lang.t("Scale Y", "Масштаб Y"),
                    lang,
                    actions,
                );
                changed |= keyframed_slider_row(
                    ui,
                    clip,
                    KeyframeParam::RotationDeg,
                    local_t,
                    default_easing,
                    &mut transform.rotation_deg,
                    -180.0..=180.0,
                    lang.t("Rotation °", "Поворот °"),
                    lang,
                    actions,
                );
                changed |= keyframed_slider_row(
                    ui,
                    clip,
                    KeyframeParam::Opacity,
                    local_t,
                    default_easing,
                    &mut opacity,
                    0.0..=1.0,
                    lang.t("Opacity", "Непрозрачн."),
                    lang,
                    actions,
                );
                if ui
                    .small_button(lang.t("Reset Transform", "Сбросить трансформацию"))
                    .clicked()
                {
                    transform = Default::default();
                    opacity = 1.0;
                    reset_transform = true;
                    changed = true;
                    for param in [
                        KeyframeParam::PosX,
                        KeyframeParam::PosY,
                        KeyframeParam::ScaleX,
                        KeyframeParam::ScaleY,
                        KeyframeParam::RotationDeg,
                        KeyframeParam::Opacity,
                    ] {
                        if !clip.keyframes.track(param).is_empty() {
                            actions.push(AppAction::ClearKeyframes { clip_id, param });
                        }
                    }
                }
            });

        egui::CollapsingHeader::new(lang.t("Color Adjust", "Цветокоррекция"))
            .id_salt(("insp_color", workspace.as_key()))
            .default_open(matches!(
                workspace,
                WorkspacePreset::Edit | WorkspacePreset::Color
            ))
            .show(ui, |ui| {
                changed |= keyframed_slider_row(
                    ui,
                    clip,
                    KeyframeParam::Brightness,
                    local_t,
                    default_easing,
                    &mut brightness,
                    -0.5..=0.5,
                    lang.t("Brightness", "Яркость"),
                    lang,
                    actions,
                );
                changed |= keyframed_slider_row(
                    ui,
                    clip,
                    KeyframeParam::Contrast,
                    local_t,
                    default_easing,
                    &mut contrast,
                    0.2..=2.5,
                    lang.t("Contrast", "Контраст"),
                    lang,
                    actions,
                );
                changed |= keyframed_slider_row(
                    ui,
                    clip,
                    KeyframeParam::Saturation,
                    local_t,
                    default_easing,
                    &mut saturation,
                    0.0..=2.5,
                    lang.t("Saturation", "Насыщенность"),
                    lang,
                    actions,
                );
                if ui
                    .small_button(lang.t("Reset Color", "Сбросить цвет"))
                    .clicked()
                {
                    brightness = 0.0;
                    contrast = 1.0;
                    saturation = 1.0;
                    reset_color = true;
                    changed = true;
                    for param in [
                        KeyframeParam::Brightness,
                        KeyframeParam::Contrast,
                        KeyframeParam::Saturation,
                    ] {
                        if !clip.keyframes.track(param).is_empty() {
                            actions.push(AppAction::ClearKeyframes { clip_id, param });
                        }
                    }
                }
            });

        egui::CollapsingHeader::new(lang.t("Effects", "Эффекты"))
            .id_salt(("insp_effects", workspace.as_key()))
            .default_open(matches!(
                workspace,
                WorkspacePreset::Edit | WorkspacePreset::Color
            ))
            .show(ui, |ui| {
                effects_changed |= ui
                    .add(
                        egui::Slider::new(&mut effects.vignette, 0.0..=1.0)
                            .text(lang.t("Vignette", "Виньетка")),
                    )
                    .changed();
                ui.add_space(4.0);
                ui.small(lang.t("White Balance", "Баланс белого"));
                effects_changed |= ui
                    .add(
                        egui::Slider::new(&mut effects.temperature, -1.0..=1.0)
                            .text(lang.t("Temperature", "Температура")),
                    )
                    .changed();
                effects_changed |= ui
                    .add(
                        egui::Slider::new(&mut effects.tint, -1.0..=1.0)
                            .text(lang.t("Tint", "Оттенок")),
                    )
                    .changed();
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    effects_changed |= ui
                        .checkbox(
                            &mut effects.chroma_key_enabled,
                            lang.t("Chroma Key", "Хромакей"),
                        )
                        .changed();
                    if effects.chroma_key_enabled {
                        effects_changed |= ui
                            .color_edit_button_rgb(&mut effects.chroma_key_rgb)
                            .changed();
                    }
                });
                if effects.chroma_key_enabled {
                    effects_changed |= ui
                        .add(
                            egui::Slider::new(&mut effects.chroma_key_similarity, 0.0..=1.0)
                                .text(lang.t("Similarity", "Сходство")),
                        )
                        .changed();
                    effects_changed |= ui
                        .add(
                            egui::Slider::new(&mut effects.chroma_key_smoothness, 0.0..=0.5)
                                .text(lang.t("Smoothness", "Плавность")),
                        )
                        .changed();
                }
                if !effects.is_default()
                    && ui
                        .small_button(lang.t("Reset Effects", "Сбросить эффекты"))
                        .clicked()
                {
                    effects = ClipEffectsParams::default();
                    effects_changed = true;
                }
            });

        egui::CollapsingHeader::new(lang.t("Audio", "Аудио"))
            .id_salt(("insp_audio", workspace.as_key()))
            .default_open(matches!(
                workspace,
                WorkspacePreset::Edit | WorkspacePreset::Audio
            ))
            .show(ui, |ui| {
                changed |= keyframed_slider_row(
                    ui,
                    clip,
                    KeyframeParam::VolumeDb,
                    local_t,
                    default_easing,
                    &mut audio.gain_db,
                    -48.0..=12.0,
                    lang.t("Gain (dB)", "Громкость (дБ)"),
                    lang,
                    actions,
                );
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
        let mut base_transform = clip.transform;
        if reset_transform || clip.keyframes.pos_x.is_empty() {
            base_transform.x = transform.x;
        }
        if reset_transform || clip.keyframes.pos_y.is_empty() {
            base_transform.y = transform.y;
        }
        if reset_transform || clip.keyframes.scale_x.is_empty() {
            base_transform.scale_x = transform.scale_x;
        }
        if reset_transform || clip.keyframes.scale_y.is_empty() {
            base_transform.scale_y = transform.scale_y;
        }
        if reset_transform || clip.keyframes.rotation_deg.is_empty() {
            base_transform.rotation_deg = transform.rotation_deg;
        }
        let base_opacity = if reset_transform || clip.keyframes.opacity.is_empty() {
            opacity
        } else {
            clip.opacity
        };
        let mut base_audio = audio;
        if !clip.keyframes.volume_db.is_empty() {
            base_audio.gain_db = clip.audio.gain_db;
        }
        let (orig_b, orig_c, orig_s) = clip.color_adjust();
        let base_color = (
            if reset_color || clip.keyframes.brightness.is_empty() {
                brightness
            } else {
                orig_b
            },
            if reset_color || clip.keyframes.contrast.is_empty() {
                contrast
            } else {
                orig_c
            },
            if reset_color || clip.keyframes.saturation.is_empty() {
                saturation
            } else {
                orig_s
            },
        );
        actions.push(AppAction::ExecuteCommand(Box::new(SetClipProps::new(
            clip_id,
            ClipPropsSnapshot {
                transform: base_transform,
                opacity: base_opacity,
                audio: base_audio,
                color_adjust: base_color,
            },
            Some(clip_id.0.as_u128() as u64),
        ))));
    }

    if effects_changed {
        actions.push(AppAction::SetClipEffects { clip_id, effects });
    }
}

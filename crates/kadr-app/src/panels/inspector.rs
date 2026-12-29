use super::AppAction;
use crate::i18n::Language;
use crate::theme;
use egui::{Color32, RichText};
use kadr_core::captions::{CaptionId, CaptionStyle};
use kadr_core::lut::{CinemaLutPreset, LutGradeParams, parse_cube_lut};
use kadr_core::{
    BlendMode, Clip, ClipAudioDsp, ClipId, ClipPropsSnapshot, ColorPreset, Easing, KeyframeParam,
    LinkClips, Project, Rational, RemoveCaption, RemoveTransition, SetCaptionsTrackFlags,
    SetClipProps, SetTransitionDuration, TICKS_PER_SECOND, Time, TitleAlign, TitleAnimation,
    TitleId, TitlePreset, TrackId, TransitionId, TransitionKind, UnlinkClips, UpdateCaption,
};
use std::collections::BTreeSet;
use std::ops::RangeInclusive;

/// Contextual tabs in the right-hand Inspector panel.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum InspectorTab {
    #[default]
    Transform,
    Color,
    Fx,
    Audio,
}

impl InspectorTab {
    pub const ALL: [Self; 4] = [Self::Transform, Self::Color, Self::Fx, Self::Audio];

    pub const fn label(self, lang: Language) -> &'static str {
        match self {
            Self::Transform => lang.t("Transform", "Трансформ."),
            Self::Color => lang.t("Color", "Цвет"),
            Self::Fx => "FX",
            Self::Audio => lang.t("Audio", "Аудио"),
        }
    }
}

/// 5 ms tolerance when matching the playhead against an existing keyframe timestamp.
const KEYFRAME_EPS_TICKS: i64 = TICKS_PER_SECOND / 200;

const ALL_EASINGS: [Easing; 5] = [
    Easing::Linear,
    Easing::EaseIn,
    Easing::EaseOut,
    Easing::EaseInOut,
    Easing::Hold,
];

const SPEED_PRESETS: [(&str, i64, i64); 6] = [
    ("0.25x", 1, 4),
    ("0.5x", 1, 2),
    ("1x", 1, 1),
    ("1.5x", 3, 2),
    ("2x", 2, 1),
    ("4x", 4, 1),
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

/// Computes the uniform scale factor (`>= 1.0`, clamped to `1.0..=8.0`) needed
/// for a clip of size `(src_w, src_h)` (with optional 90/270-degree base rotation)
/// to completely fill a `(seq_w, seq_h)` sequence frame with zero black bars.
pub fn compute_cover_scale(
    seq_w: u32,
    seq_h: u32,
    src_w: u32,
    src_h: u32,
    base_rotation_deg: i16,
) -> f32 {
    if seq_w == 0 || seq_h == 0 || src_w == 0 || src_h == 0 {
        return 1.0;
    }
    let rotated = base_rotation_deg.rem_euclid(180) == 90;
    let (eff_w, eff_h) = if rotated {
        (src_h, src_w)
    } else {
        (src_w, src_h)
    };
    let seq_ar = seq_w as f32 / seq_h as f32;
    let src_ar = eff_w as f32 / eff_h as f32;
    let ratio = if src_ar >= seq_ar {
        src_ar / seq_ar
    } else {
        seq_ar / src_ar
    };
    ratio.clamp(1.0, 8.0)
}

fn apply_lut_grade(clip: &Clip, grade: LutGradeParams, actions: &mut Vec<AppAction>) {
    actions.push(AppAction::ApplyLutGrade {
        clip_id: clip.id,
        grade,
    });
}

fn show_caption_style_card(
    ui: &mut egui::Ui,
    project: &Project,
    lang: Language,
    actions: &mut Vec<AppAction>,
) {
    if project.timeline.captions.is_empty() {
        return;
    }
    let mut style = project.timeline.caption_style;
    let current_lbl = lang.t_str(style.label(), style.label_ru());
    let hidden = project.timeline.captions_hidden;
    let locked = project.timeline.captions_locked;
    theme::section_card(
        ui,
        lang.t(
            "Caption Style (Shorts/Reels)",
            "Стиль субтитров (Shorts/Reels)",
        ),
        false,
        None,
        |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(lang.t("Style:", "Стиль:"))
                        .size(11.0)
                        .color(theme::TEXT_MUTED),
                );
                egui::ComboBox::from_id_salt("insp_caption_style")
                    .selected_text(current_lbl)
                    .width(150.0)
                    .show_ui(ui, |ui| {
                        for &preset in CaptionStyle::ALL {
                            let lbl = lang.t_str(preset.label(), preset.label_ru());
                            if ui.selectable_value(&mut style, preset, lbl).changed() {
                                actions.push(AppAction::SetCaptionStyle(style));
                            }
                        }
                    });
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if theme::pill_toggle(
                    ui,
                    if hidden {
                        lang.t("Hidden", "Скрыты")
                    } else {
                        lang.t("Visible", "Видимы")
                    },
                    !hidden,
                    theme::ACCENT_AMBER,
                )
                .clicked()
                {
                    actions.push(AppAction::ExecuteCommand(Box::new(
                        SetCaptionsTrackFlags::new(Some(!hidden), None),
                    )));
                }
                if theme::pill_toggle(
                    ui,
                    if locked {
                        lang.t("Locked", "Заблок.")
                    } else {
                        lang.t("Unlocked", "Разблок.")
                    },
                    locked,
                    theme::ACCENT_BLUE,
                )
                .clicked()
                {
                    actions.push(AppAction::ExecuteCommand(Box::new(
                        SetCaptionsTrackFlags::new(None, Some(!locked)),
                    )));
                }
            });
        },
    );
}

/// Slider with double-click-to-reset support.
fn slider_f32_reset(
    ui: &mut egui::Ui,
    value: &mut f32,
    range: RangeInclusive<f32>,
    default_val: f32,
    label: &str,
    decimals: Option<usize>,
) -> bool {
    let mut slider = egui::Slider::new(value, range).text(label);
    if let Some(d) = decimals {
        slider = slider.fixed_decimals(d);
    }
    let resp = ui.add(slider);
    if resp.double_clicked() && (*value - default_val).abs() > 1e-5 {
        *value = default_val;
        return true;
    }
    resp.changed()
}

fn rgb_wheel_sliders(
    ui: &mut egui::Ui,
    label: &str,
    rgb: &mut [f32; 3],
    range: RangeInclusive<f32>,
    neutral: f32,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(11.0).color(theme::TEXT_MUTED));
        if (rgb[0] - neutral).abs() > 1e-3
            || (rgb[1] - neutral).abs() > 1e-3
            || (rgb[2] - neutral).abs() > 1e-3
        {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("R").clicked() {
                    *rgb = [neutral; 3];
                    changed = true;
                }
            });
        }
    });
    for (idx, (ch_lbl, ch_col)) in [
        ("R", Color32::from_rgb(248, 113, 113)),
        ("G", Color32::from_rgb(74, 222, 128)),
        ("B", Color32::from_rgb(96, 165, 250)),
    ]
    .into_iter()
    .enumerate()
    {
        ui.horizontal(|ui| {
            ui.colored_label(ch_col, ch_lbl);
            let resp = ui.add(egui::Slider::new(&mut rgb[idx], range.clone()).fixed_decimals(2));
            if resp.double_clicked() && (rgb[idx] - neutral).abs() > 1e-5 {
                rgb[idx] = neutral;
                changed = true;
            } else if resp.changed() {
                changed = true;
            }
        });
    }
    changed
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
    default_val: f32,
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
        let mut edited = slider_resp.changed();
        if slider_resp.double_clicked() && (*value - default_val).abs() > 1e-5 {
            *value = default_val;
            edited = true;
        }
        if edited {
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
            theme::ACCENT_AMBER
        } else if has_keys {
            Color32::from_rgb(217, 165, 32)
        } else {
            theme::TEXT_MUTED
        };
        let kf_btn = ui
            .add(
                egui::Button::new(RichText::new("◆").color(diamond_color))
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

fn show_title_inspector(
    ui: &mut egui::Ui,
    project: &Project,
    title_id: TitleId,
    lang: Language,
    actions: &mut Vec<AppAction>,
) -> bool {
    let Some(existing) = project.timeline.titles.iter().find(|t| t.id == title_id) else {
        return false;
    };

    let mut edited = existing.clone();
    let mut changed = false;

    egui::ScrollArea::vertical().show(ui, |ui| {
        let reset = theme::section_card(
            ui,
            lang.t("Title Overlay", "Титр (Title Overlay)"),
            false,
            None,
            |ui| {
                ui.label(
                    RichText::new(lang.t("Text", "Текст"))
                        .size(11.0)
                        .color(theme::TEXT_MUTED),
                );
                changed |= ui
                    .add(
                        egui::TextEdit::multiline(&mut edited.text)
                            .desired_rows(3)
                            .desired_width(f32::INFINITY),
                    )
                    .changed();

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(lang.t("Preset:", "Пресет:"));
                    egui::ComboBox::from_id_salt("title_preset_apply")
                        .selected_text(lang.t("Apply preset...", "Применить пресет..."))
                        .width(145.0)
                        .show_ui(ui, |ui| {
                            for preset in TitlePreset::ALL {
                                if ui.selectable_label(false, preset.name()).clicked() {
                                    let built = preset.build(
                                        edited.start,
                                        edited.duration,
                                        edited.text.clone(),
                                    );
                                    edited.pos_x = built.pos_x;
                                    edited.pos_y = built.pos_y;
                                    edited.font_size = built.font_size;
                                    edited.color_rgba = built.color_rgba;
                                    edited.bg_rgba = built.bg_rgba;
                                    edited.outline_px = built.outline_px;
                                    edited.bold = built.bold;
                                    edited.align = built.align;
                                    edited.animation = built.animation;
                                    changed = true;
                                }
                            }
                        });
                });

                ui.add_space(6.0);
                let mut start_s = edited.start.as_secs_f64();
                let mut dur_s = edited.duration.as_secs_f64();
                ui.horizontal(|ui| {
                    ui.label(lang.t("Start:", "Старт:"));
                    if ui
                        .add(
                            egui::DragValue::new(&mut start_s)
                                .speed(0.05)
                                .range(0.0..=36_000.0)
                                .fixed_decimals(2)
                                .suffix("s"),
                        )
                        .changed()
                    {
                        edited.start = Time::from_secs_f64(start_s.max(0.0));
                        changed = true;
                    }
                    ui.label(lang.t("Dur:", "Длит:"));
                    if ui
                        .add(
                            egui::DragValue::new(&mut dur_s)
                                .speed(0.05)
                                .range(0.1..=3600.0)
                                .fixed_decimals(2)
                                .suffix("s"),
                        )
                        .changed()
                    {
                        edited.duration = Time::from_secs_f64(dur_s.max(0.1));
                        changed = true;
                    }
                });

                ui.add_space(6.0);
                changed |= slider_f32_reset(
                    ui,
                    &mut edited.pos_x,
                    0.0..=1.0,
                    0.5,
                    lang.t("Pos X", "Поз. X"),
                    Some(2),
                );
                changed |= slider_f32_reset(
                    ui,
                    &mut edited.pos_y,
                    0.0..=1.0,
                    0.82,
                    lang.t("Pos Y", "Поз. Y"),
                    Some(2),
                );
                changed |= slider_f32_reset(
                    ui,
                    &mut edited.font_size,
                    12.0..=160.0,
                    48.0,
                    lang.t("Font Size", "Шрифт"),
                    Some(0),
                );
                changed |= slider_f32_reset(
                    ui,
                    &mut edited.outline_px,
                    0.0..=10.0,
                    2.0,
                    lang.t("Outline (px)", "Обводка (px)"),
                    Some(1),
                );

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label(lang.t("Text:", "Цвет:"));
                    changed |= ui
                        .color_edit_button_srgba_unmultiplied(&mut edited.color_rgba)
                        .changed();
                    ui.add_space(8.0);
                    ui.label(lang.t("BG:", "Фон:"));
                    changed |= ui
                        .color_edit_button_srgba_unmultiplied(&mut edited.bg_rgba)
                        .changed();
                });

                ui.add_space(4.0);
                changed |= ui
                    .checkbox(&mut edited.bold, lang.t("Bold", "Жирный"))
                    .changed();

                ui.horizontal(|ui| {
                    ui.label(lang.t("Align:", "Выравн.:"));
                    for (al, lbl) in [
                        (TitleAlign::Left, lang.t("Left", "Лево")),
                        (TitleAlign::Center, lang.t("Center", "Центр")),
                        (TitleAlign::Right, lang.t("Right", "Право")),
                    ] {
                        if ui.selectable_label(edited.align == al, lbl).clicked() {
                            edited.align = al;
                            changed = true;
                        }
                    }
                });

                ui.horizontal(|ui| {
                    ui.label(lang.t("Anim:", "Аним.:"));
                    egui::ComboBox::from_id_salt("title_anim")
                        .selected_text(edited.animation.name())
                        .width(130.0)
                        .show_ui(ui, |ui| {
                            for anim in TitleAnimation::ALL {
                                if ui
                                    .selectable_value(&mut edited.animation, anim, anim.name())
                                    .changed()
                                {
                                    changed = true;
                                }
                            }
                        });
                });

                ui.add_space(8.0);
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(lang.t("Remove Title", "Удалить титр"))
                                .color(theme::ACCENT_RED),
                        )
                        .fill(Color32::from_rgba_unmultiplied(239, 68, 68, 28))
                        .stroke(egui::Stroke::new(1.0, theme::ACCENT_RED)),
                    )
                    .clicked()
                {
                    actions.push(AppAction::RemoveTitle(title_id));
                    actions.push(AppAction::SelectTitle(None));
                }
            },
        );
        let _ = reset;
        show_caption_style_card(ui, project, lang, actions);
    });

    if changed {
        actions.push(AppAction::UpdateTitle(edited));
    }
    true
}

fn show_caption_inspector(
    ui: &mut egui::Ui,
    project: &Project,
    caption_id: CaptionId,
    lang: Language,
    actions: &mut Vec<AppAction>,
) -> bool {
    let Some(cue) = project.timeline.find_caption(caption_id) else {
        return false;
    };

    let locked = project.timeline.captions_locked;
    let mut text = cue.text.clone();
    let mut start_s = cue.start.as_secs_f64();
    let mut end_s = cue.end.as_secs_f64();
    let mut changed = false;

    egui::ScrollArea::vertical().show(ui, |ui| {
        theme::section_card(
            ui,
            lang.t("Caption Cue", "Субтитр"),
            false,
            None,
            |ui| {
                if locked {
                    ui.label(
                        RichText::new(lang.t(
                            "Captions track is locked (unlock to edit).",
                            "Дорожка субтитров заблокирована (разблокируйте для правки).",
                        ))
                        .size(11.0)
                        .color(theme::ACCENT_AMBER),
                    );
                    ui.add_space(4.0);
                }

                ui.add_enabled_ui(!locked, |ui| {
                    ui.label(
                        RichText::new(lang.t("Text", "Текст"))
                            .size(11.0)
                            .color(theme::TEXT_MUTED),
                    );
                    changed |= ui
                        .add(
                            egui::TextEdit::multiline(&mut text)
                                .desired_rows(3)
                                .desired_width(f32::INFINITY),
                        )
                        .changed();

                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(lang.t("Start:", "Старт:"));
                        if ui
                            .add(
                                egui::DragValue::new(&mut start_s)
                                    .speed(0.05)
                                    .range(0.0..=36_000.0)
                                    .fixed_decimals(2)
                                    .suffix("s"),
                            )
                            .changed()
                        {
                            start_s = start_s.max(0.0);
                            if end_s < start_s + 0.1 {
                                end_s = start_s + 0.1;
                            }
                            changed = true;
                        }
                        ui.label(lang.t("End:", "Конец:"));
                        if ui
                            .add(
                                egui::DragValue::new(&mut end_s)
                                    .speed(0.05)
                                    .range(0.1..=36_000.0)
                                    .fixed_decimals(2)
                                    .suffix("s"),
                            )
                            .changed()
                        {
                            end_s = end_s.max(start_s + 0.1);
                            changed = true;
                        }
                    });
                });

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.small_button(lang.t("Jump to Cue", "К началу")).clicked() {
                        actions.push(AppAction::SeekTo(cue.start));
                    }
                    if !locked
                        && ui
                            .add(
                                egui::Button::new(
                                    RichText::new(lang.t("Delete Caption", "Удалить субтитр"))
                                        .color(theme::ACCENT_RED),
                                )
                                .fill(Color32::from_rgba_unmultiplied(239, 68, 68, 28))
                                .stroke(egui::Stroke::new(1.0, theme::ACCENT_RED)),
                            )
                            .clicked()
                    {
                        actions.push(AppAction::ExecuteCommand(Box::new(RemoveCaption::new(
                            caption_id,
                        ))));
                        actions.push(AppAction::SelectCaption(None));
                    }
                });
            },
        );
        show_caption_style_card(ui, project, lang, actions);
    });

    if changed && !locked {
        let next_start = Time::from_secs_f64(start_s.max(0.0));
        let next_end = Time::from_secs_f64(end_s.max(start_s + 0.1));
        actions.push(AppAction::ExecuteCommand(Box::new(UpdateCaption::new(
            caption_id, next_start, next_end, text,
        ))));
    }
    true
}

#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut egui::Ui,
    project: &Project,
    playhead: Time,
    selected_clips: &BTreeSet<ClipId>,
    primary_selected: Option<ClipId>,
    selected_transition: Option<(TrackId, TransitionId)>,
    selected_title: Option<TitleId>,
    selected_caption: Option<CaptionId>,
    has_attr_clipboard: bool,
    active_tab: &mut InspectorTab,
    lang: Language,
    actions: &mut Vec<AppAction>,
) {
    // Smart context: Caption Cue editor takes immediate focus when a caption is selected
    if let Some(caption_id) = selected_caption
        && show_caption_inspector(ui, project, caption_id, lang, actions)
    {
        return;
    }

    // Smart context: Title Overlay editor takes immediate focus when a title is selected
    if let Some(title_id) = selected_title
        && show_title_inspector(ui, project, title_id, lang, actions)
    {
        return;
    }

    // Smart context: Transition editor takes immediate focus when a transition is selected
    if let Some((trk_id, tr_id)) = selected_transition
        && let Some(trk) = project.timeline.find_track(trk_id)
        && let Some(tr) = trk.transitions.iter().find(|t| t.id == tr_id)
    {
        let mut secs = tr.duration.as_secs_f64() as f32;
        let reset_tr = theme::section_card(
            ui,
            lang.t("Transition", "Переход"),
            (secs - 0.5).abs() > 0.01,
            Some(lang.t("Reset duration to 0.5s", "Сбросить длительность (0.5с)")),
            |ui| {
                ui.label(
                    RichText::new(lang.t("Type (8 presets)", "Тип (8 переходов)"))
                        .size(11.0)
                        .color(theme::TEXT_MUTED),
                );
                ui.add_space(4.0);
                egui::Grid::new("insp_transition_grid")
                    .num_columns(2)
                    .spacing([4.0, 4.0])
                    .show(ui, |ui| {
                        for (idx, k) in TransitionKind::ALL.iter().copied().enumerate() {
                            if theme::pill_toggle(ui, k.name(), tr.kind == k, theme::ACCENT_BLUE)
                                .clicked()
                                && tr.kind != k
                            {
                                actions.push(AppAction::SetTransitionKind {
                                    track_id: trk_id,
                                    transition_id: tr_id,
                                    kind: k,
                                });
                            }
                            if idx % 2 == 1 {
                                ui.end_row();
                            }
                        }
                    });
                ui.add_space(6.0);
                if slider_f32_reset(
                    ui,
                    &mut secs,
                    0.1..=3.0,
                    0.5,
                    lang.t("Duration (s)", "Длительность (с)"),
                    Some(2),
                ) {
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
                    .add(
                        egui::Button::new(
                            RichText::new(lang.t("Remove Transition", "Удалить переход"))
                                .color(theme::ACCENT_RED),
                        )
                        .fill(Color32::from_rgba_unmultiplied(239, 68, 68, 28))
                        .stroke(egui::Stroke::new(1.0, theme::ACCENT_RED)),
                    )
                    .clicked()
                {
                    actions.push(AppAction::ExecuteCommand(Box::new(RemoveTransition::new(
                        trk_id, tr_id,
                    ))));
                    actions.push(AppAction::SelectTransition(None));
                }
            },
        );
        if reset_tr {
            actions.push(AppAction::ExecuteCommand(Box::new(
                SetTransitionDuration::new(trk_id, tr_id, Time::from_secs_f64(0.5), Some(0x7777)),
            )));
        }
        if !project.timeline.captions.is_empty() {
            ui.add_space(6.0);
            show_caption_style_card(ui, project, lang, actions);
        }
        return;
    }

    if selected_clips.is_empty() {
        ui.add_space(12.0);
        ui.vertical_centered(|ui| {
            ui.label(
                RichText::new(lang.t("Inspector", "Инспектор"))
                    .strong()
                    .color(theme::TEXT_PRIMARY),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new(lang.t(
                    "Select a clip, title, or transition on the timeline to inspect properties.",
                    "Выберите клип, титр или переход на таймлайне для редактирования свойств.",
                ))
                .size(11.5)
                .color(theme::TEXT_MUTED),
            );
        });
        if !project.timeline.captions.is_empty() {
            ui.add_space(10.0);
            show_caption_style_card(ui, project, lang, actions);
        }
        return;
    }

    if selected_clips.len() > 1 {
        theme::section_card(
            ui,
            &format!(
                "{} {}",
                selected_clips.len(),
                lang.t("clips selected", "клип(а/ов) выбрано")
            ),
            false,
            None,
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui.small_button(lang.t("Link", "Связать")).clicked() {
                        actions.push(AppAction::ExecuteCommand(Box::new(LinkClips::new(
                            selected_clips.iter().copied().collect(),
                        ))));
                    }
                    if ui.small_button(lang.t("Unlink", "Развязать")).clicked() {
                        actions.push(AppAction::ExecuteCommand(Box::new(UnlinkClips::new(
                            selected_clips.iter().copied().collect(),
                        ))));
                    }
                    if ui.small_button(lang.t("Delete", "Удалить")).clicked() {
                        actions.push(AppAction::DeleteSelected);
                    }
                    if ui
                        .small_button(lang.t("Ripple Del", "Со сдвигом"))
                        .clicked()
                    {
                        actions.push(AppAction::RippleDeleteSelected);
                    }
                });
            },
        );
    }

    let Some(clip_id) = primary_selected
        .filter(|id| selected_clips.contains(id))
        .or_else(|| selected_clips.iter().next().copied())
    else {
        return;
    };

    let Some((trk, clip)) = project.timeline.find_clip(clip_id) else {
        ui.label(
            RichText::new(lang.t(
                "Selection no longer exists.",
                "Выбранный клип больше не существует.",
            ))
            .color(theme::TEXT_MUTED),
        );
        return;
    };
    let track_id = trk.id;

    // Compact clip title & timecode header
    let asset_name = project
        .media
        .get(clip.source)
        .map(|a| a.name.as_str())
        .unwrap_or(lang.t("Unknown", "Неизвестно"));
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(asset_name)
                .strong()
                .size(12.5)
                .color(theme::TEXT_PRIMARY),
        );
    });
    ui.label(
        RichText::new(format!(
            "{} · {} · {}",
            trk.name,
            clip.timeline_start.format_timecode(project.settings.fps),
            clip.duration.format_timecode(project.settings.fps)
        ))
        .size(10.5)
        .monospace()
        .color(theme::TEXT_MUTED),
    );
    ui.add_space(6.0);

    // 4 compact inspector tabs: Transform | Color | FX | Audio
    egui::Frame::NONE
        .fill(theme::BG_CANVAS)
        .stroke(egui::Stroke::new(1.0, theme::BORDER_SUBTLE))
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::same(3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                for tab in InspectorTab::ALL {
                    if theme::tab_button(ui, tab.label(lang), *active_tab == tab).clicked() {
                        *active_tab = tab;
                    }
                }
            });
        });
    ui.add_space(6.0);

    let local_t = Time((playhead.0 - clip.timeline_start.0).clamp(0, clip.duration.0.max(0)));
    let easing_id = egui::Id::unique("kadr_inspector_kf_easing");
    let mut default_easing =
        easing_from_u8(ui.ctx().data(|d| d.get_temp::<u8>(easing_id).unwrap_or(0)));

    let linked_audio_target: Option<(TrackId, &kadr_core::Clip)> =
        if trk.kind == kadr_core::TrackKind::Audio {
            Some((track_id, clip))
        } else {
            clip.link.and_then(|link| {
                project
                    .timeline
                    .linked_clip_ids(link)
                    .into_iter()
                    .find_map(|(tid, cid)| {
                        project
                            .timeline
                            .find_track(tid)
                            .filter(|t| t.kind == kadr_core::TrackKind::Audio)
                            .and_then(|t| t.find_clip(cid).map(|c| (tid, c)))
                    })
            })
        };

    let mut transform = clip.eval_transform(local_t);
    let mut opacity = clip.eval_opacity(local_t);
    let (mut brightness, mut contrast, mut saturation) = clip.eval_color_adjust(local_t);
    let mut effects = clip.effects_params();

    let (audio_target_track_id, audio_target_clip_id, audio_local_t, mut audio, mut dsp) =
        if let Some((a_tid, a_clip)) = linked_audio_target {
            let a_local =
                Time((playhead.0 - a_clip.timeline_start.0).clamp(0, a_clip.duration.0.max(0)));
            let mut a_props = a_clip.audio;
            a_props.gain_db = a_clip.eval_gain_db(a_local);
            (
                Some(a_tid),
                Some(a_clip.id),
                a_local,
                a_props,
                a_clip.audio_dsp(),
            )
        } else {
            (None, None, local_t, clip.audio, clip.audio_dsp())
        };

    let mut changed = false;
    let mut audio_props_changed = false;
    let mut reset_transform = false;
    let mut reset_color = false;
    let mut reset_audio = false;
    let mut effects_changed = false;
    let mut dsp_changed = false;

    egui::ScrollArea::vertical().show(ui, |ui| {
        match *active_tab {
        InspectorTab::Transform => {
            let transform_modified = transform.x.abs() > 1e-4
                || transform.y.abs() > 1e-4
                || (transform.scale_x - 1.0).abs() > 1e-4
                || (transform.scale_y - 1.0).abs() > 1e-4
                || transform.rotation_deg.abs() > 1e-4
                || (opacity - 1.0).abs() > 1e-4
                || !clip.keyframes.pos_x.is_empty()
                || !clip.keyframes.pos_y.is_empty()
                || !clip.keyframes.scale_x.is_empty()
                || !clip.keyframes.scale_y.is_empty()
                || !clip.keyframes.rotation_deg.is_empty()
                || !clip.keyframes.opacity.is_empty();

            if theme::section_card(
                ui,
                lang.t("Position & Scale", "Позиция и масштаб"),
                transform_modified,
                Some(lang.t("Reset transform & opacity", "Сбросить трансформацию")),
                |ui| {
                    changed |= keyframed_slider_row(
                        ui,
                        clip,
                        KeyframeParam::PosX,
                        local_t,
                        default_easing,
                        &mut transform.x,
                        -1.5..=1.5,
                        0.0,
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
                        0.0,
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
                        0.1..=8.0,
                        1.0,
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
                        0.1..=8.0,
                        1.0,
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
                        0.0,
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
                        1.0,
                        lang.t("Opacity", "Непрозр."),
                        lang,
                        actions,
                    );
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(lang.t("Easing:", "Интерполяция:"))
                                .size(11.0)
                                .color(theme::TEXT_MUTED),
                        );
                        egui::ComboBox::from_id_salt("insp_kf_easing")
                            .width(108.0)
                            .selected_text(easing_label(default_easing, lang))
                            .show_ui(ui, |ui| {
                                for e in ALL_EASINGS {
                                    ui.selectable_value(
                                        &mut default_easing,
                                        e,
                                        easing_label(e, lang),
                                    );
                                }
                            });
                    });
                    ui.add_space(6.0);
                    let (src_w, src_h, src_rot) = project
                        .media
                        .get(clip.source)
                        .and_then(|a| a.video.as_ref())
                        .map(|v| (v.width, v.height, v.rotation_deg as i16))
                        .unwrap_or((project.settings.width, project.settings.height, 0));
                    let cover = compute_cover_scale(
                        project.settings.width,
                        project.settings.height,
                        src_w,
                        src_h,
                        src_rot,
                    );
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .small_button(lang.t("Fill Frame (9:16)", "Заполнить кадр (9:16)"))
                            .on_hover_text(lang.t(
                                "Scale clip to fill the sequence frame with no black bars (preserves X pan)",
                                "Масштабировать клип, чтобы заполнить кадр без черных полос (сохраняет X)",
                            ))
                            .clicked()
                        {
                            let mut t = clip.transform;
                            t.scale_x = cover;
                            t.scale_y = cover;
                            t.y = 0.0;
                            actions.push(AppAction::ExecuteCommand(Box::new(SetClipProps::new(
                                clip_id,
                                ClipPropsSnapshot {
                                    transform: t,
                                    opacity: clip.opacity,
                                    audio: clip.audio,
                                    color_adjust: clip.color_adjust(),
                                },
                                None,
                            ))));
                        }
                        if ui
                            .small_button(lang.t("Fit Frame", "Вписать"))
                            .on_hover_text(lang.t(
                                "Reset scale and position to fit inside frame",
                                "Сбросить масштаб и позицию по размеру кадра",
                            ))
                            .clicked()
                        {
                            let mut t = clip.transform;
                            t.scale_x = 1.0;
                            t.scale_y = 1.0;
                            t.x = 0.0;
                            t.y = 0.0;
                            actions.push(AppAction::ExecuteCommand(Box::new(SetClipProps::new(
                                clip_id,
                                ClipPropsSnapshot {
                                    transform: t,
                                    opacity: clip.opacity,
                                    audio: clip.audio,
                                    color_adjust: clip.color_adjust(),
                                },
                                None,
                            ))));
                        }
                    });
                },
            ) {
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

            let crop_modified = effects.has_crop() || effects.flip_h || effects.flip_v;
            if theme::section_card(
                ui,
                lang.t("Crop & Flip", "Кадрирование и отражение"),
                crop_modified,
                Some(lang.t("Reset crop & flip", "Сбросить кадрирование и отражение")),
                |ui| {
                    egui::Grid::new("insp_crop_2x2")
                        .num_columns(2)
                        .spacing([6.0, 4.0])
                        .show(ui, |ui| {
                            let drag_crop = |ui: &mut egui::Ui, lbl: &str, val: &mut f32| -> bool {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(lbl).size(10.5).color(theme::TEXT_MUTED),
                                    );
                                    let r = ui.add(
                                        egui::DragValue::new(val)
                                            .speed(0.005)
                                            .range(0.0..=0.45)
                                            .fixed_decimals(2),
                                    );
                                    if r.double_clicked() && val.abs() > 1e-5 {
                                        *val = 0.0;
                                        return true;
                                    }
                                    r.changed()
                                })
                                .inner
                            };
                            effects_changed |=
                                drag_crop(ui, lang.t("L", "Л"), &mut effects.crop_left);
                            effects_changed |=
                                drag_crop(ui, lang.t("R", "П"), &mut effects.crop_right);
                            ui.end_row();
                            effects_changed |=
                                drag_crop(ui, lang.t("T", "В"), &mut effects.crop_top);
                            effects_changed |=
                                drag_crop(ui, lang.t("B", "Н"), &mut effects.crop_bottom);
                            ui.end_row();
                        });
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        effects_changed |= ui
                            .checkbox(&mut effects.flip_h, lang.t("Flip H", "Отразить H"))
                            .changed();
                        effects_changed |= ui
                            .checkbox(&mut effects.flip_v, lang.t("Flip V", "Отразить V"))
                            .changed();
                    });
                },
            ) {
                effects.crop_left = 0.0;
                effects.crop_right = 0.0;
                effects.crop_top = 0.0;
                effects.crop_bottom = 0.0;
                effects.flip_h = false;
                effects.flip_v = false;
                effects_changed = true;
            }

            let speed_modified = (clip.speed.as_f64() - 1.0).abs() > 1e-3;
            if theme::section_card(
                ui,
                lang.t("Speed & Clip Actions", "Скорость и действия"),
                speed_modified,
                Some(lang.t("Reset speed to 1x", "Сбросить скорость до 1x")),
                |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for (lbl, num, den) in SPEED_PRESETS {
                            let r = Rational::new(num, den);
                            let active = (clip.speed.as_f64() - r.as_f64()).abs() < 1e-3;
                            if theme::pill_toggle(ui, lbl, active, theme::ACCENT_BLUE).clicked()
                                && !active
                            {
                                actions.push(AppAction::SetClipSpeed { clip_id, speed: r });
                            }
                        }
                    });
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .small_button(lang.t("Freeze 2s", "Стоп-кадр 2с"))
                            .on_hover_text(lang.t(
                                "Insert a 2-second freeze frame at playhead",
                                "Вставить 2-секундный стоп-кадр на курсоре",
                            ))
                            .clicked()
                        {
                            actions.push(AppAction::InsertFreezeFrame { track_id, clip_id });
                        }
                        if ui
                            .small_button(lang.t("Copy Attrs", "Коп. атрибуты"))
                            .on_hover_text("Ctrl+Shift+C")
                            .clicked()
                        {
                            actions.push(AppAction::CopyClipAttributes);
                        }
                        if ui
                            .add_enabled(
                                has_attr_clipboard,
                                egui::Button::new(lang.t("Paste Attrs", "Вст. атрибуты")).small(),
                            )
                            .on_hover_text("Ctrl+Shift+V")
                            .clicked()
                        {
                            actions.push(AppAction::PasteClipAttributes);
                        }
                    });
                    if let Some(link) = clip.link {
                        ui.add_space(4.0);
                        let linked_count = project.timeline.linked_clip_ids(link).len();
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "{} ({linked_count})",
                                    lang.t("Linked", "Связано")
                                ))
                                .size(11.0)
                                .color(theme::TEXT_MUTED),
                            );
                            if ui.small_button(lang.t("Unlink", "Развязать")).clicked() {
                                actions.push(AppAction::ExecuteCommand(Box::new(
                                    UnlinkClips::new(vec![clip_id]),
                                )));
                            }
                        });
                    }
                },
            ) {
                actions.push(AppAction::SetClipSpeed {
                    clip_id,
                    speed: Rational::new(1, 1),
                });
            }
        }

        InspectorTab::Color => {
            theme::section_card(
                ui,
                lang.t("Color Presets", "Цветовые пресеты"),
                false,
                None,
                |ui| {
                    egui::Grid::new("insp_color_presets_grid")
                        .num_columns(2)
                        .spacing([4.0, 4.0])
                        .show(ui, |ui| {
                            for (idx, preset) in ColorPreset::ALL.iter().copied().enumerate() {
                                if ui
                                    .add(
                                        egui::Button::new(RichText::new(preset.name()).size(10.5))
                                            .min_size(egui::vec2(106.0, 22.0)),
                                    )
                                    .clicked()
                                {
                                    actions.push(AppAction::ApplyColorPreset(preset));
                                }
                                if idx % 2 == 1 {
                                    ui.end_row();
                                }
                            }
                        });
                },
            );

            theme::section_card(
                ui,
                lang.t("LUT & Cinema Presets", "LUT и кинопресеты"),
                false,
                None,
                |ui| {
                    if ui
                        .button(lang.t("Load .cube LUT...", "Загрузить .cube LUT..."))
                        .clicked()
                        && let Some(path) = rfd::FileDialog::new()
                            .add_filter("3D LUT", &["cube"])
                            .pick_file()
                    {
                        const MAX_LUT_BYTES: u64 = 16 * 1024 * 1024;
                        let size_ok = std::fs::metadata(&path)
                            .map(|m| m.len() <= MAX_LUT_BYTES)
                            .unwrap_or(false);
                        let lut_read = if size_ok {
                            std::fs::read_to_string(&path)
                        } else {
                            Err(std::io::Error::other("LUT file exceeds 16 MiB limit"))
                        };
                        match lut_read {
                            Ok(content) => match parse_cube_lut(&content) {
                                Ok(lut) => {
                                    let grade = lut.fit_grade(1.0);
                                    apply_lut_grade(clip, grade, actions);
                                    let fname = path
                                        .file_name()
                                        .and_then(|n| n.to_str())
                                        .unwrap_or("LUT");
                                    actions.push(AppAction::SetStatus(format!(
                                        "{}: {fname}",
                                        lang.t("Applied 3D LUT", "Применен 3D LUT")
                                    )));
                                }
                                Err(err) => {
                                    actions.push(AppAction::SetStatus(format!(
                                        "{}: {err}",
                                        lang.t(
                                            "Failed to parse .cube LUT",
                                            "Ошибка чтения .cube LUT",
                                        )
                                    )));
                                }
                            },
                            Err(err) => {
                                actions.push(AppAction::SetStatus(format!(
                                    "{}: {err}",
                                    lang.t(
                                        "Failed to read LUT file",
                                        "Не удалось открыть файл LUT",
                                    )
                                )));
                            }
                        }
                    }

                    ui.add_space(6.0);
                    egui::Grid::new("insp_cinema_lut_grid")
                        .num_columns(2)
                        .spacing([4.0, 4.0])
                        .show(ui, |ui| {
                            for (idx, &preset) in CinemaLutPreset::ALL.iter().enumerate() {
                                let lbl = lang.t_str(preset.label(), preset.label_ru());
                                if ui
                                    .add(
                                        egui::Button::new(RichText::new(lbl).size(10.5))
                                            .min_size(egui::vec2(106.0, 22.0)),
                                    )
                                    .clicked()
                                {
                                    let grade = preset.grade(0.85);
                                    apply_lut_grade(clip, grade, actions);
                                    actions.push(AppAction::SetStatus(format!(
                                        "{}: {lbl}",
                                        lang.t("Applied cinema LUT", "Применен кинопресет LUT")
                                    )));
                                }
                                if idx % 2 == 1 {
                                    ui.end_row();
                                }
                            }
                        });
                },
            );

            let basic_modified = brightness.abs() > 1e-4
                || (contrast - 1.0).abs() > 1e-4
                || (saturation - 1.0).abs() > 1e-4
                || !clip.keyframes.brightness.is_empty()
                || !clip.keyframes.contrast.is_empty()
                || !clip.keyframes.saturation.is_empty();
            if theme::section_card(
                ui,
                lang.t("Basic Grade", "Базовая коррекция"),
                basic_modified,
                Some(lang.t("Reset basic grade", "Сбросить базовую коррекцию")),
                |ui| {
                    changed |= keyframed_slider_row(
                        ui,
                        clip,
                        KeyframeParam::Brightness,
                        local_t,
                        default_easing,
                        &mut brightness,
                        -0.5..=0.5,
                        0.0,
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
                        1.0,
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
                        1.0,
                        lang.t("Saturation", "Насыщ."),
                        lang,
                        actions,
                    );
                },
            ) {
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

            let wb_modified = effects.temperature.abs() > 1e-4 || effects.tint.abs() > 1e-4;
            if theme::section_card(
                ui,
                lang.t("White Balance", "Баланс белого"),
                wb_modified,
                Some(lang.t("Reset white balance", "Сбросить баланс белого")),
                |ui| {
                    effects_changed |= slider_f32_reset(
                        ui,
                        &mut effects.temperature,
                        -1.0..=1.0,
                        0.0,
                        lang.t("Temperature", "Температура"),
                        Some(2),
                    );
                    effects_changed |= slider_f32_reset(
                        ui,
                        &mut effects.tint,
                        -1.0..=1.0,
                        0.0,
                        lang.t("Tint", "Оттенок"),
                        Some(2),
                    );
                },
            ) {
                effects.temperature = 0.0;
                effects.tint = 0.0;
                effects_changed = true;
            }

            let wheels_modified = effects.lift.iter().any(|v| v.abs() > 1e-4)
                || effects.gamma.iter().any(|v| (v - 1.0).abs() > 1e-4)
                || effects.gain.iter().any(|v| (v - 1.0).abs() > 1e-4);
            if theme::section_card(
                ui,
                lang.t("3-Way Color Wheels", "Цветовые круги (Lift/Gamma/Gain)"),
                wheels_modified,
                Some(lang.t("Reset color wheels", "Сбросить цветовые круги")),
                |ui| {
                    effects_changed |= rgb_wheel_sliders(
                        ui,
                        lang.t("Lift (Shadows)", "Lift (Тени)"),
                        &mut effects.lift,
                        -0.5..=0.5,
                        0.0,
                    );
                    ui.add_space(3.0);
                    effects_changed |= rgb_wheel_sliders(
                        ui,
                        lang.t("Gamma (Midtones)", "Gamma (Средние)"),
                        &mut effects.gamma,
                        0.2..=2.5,
                        1.0,
                    );
                    ui.add_space(3.0);
                    effects_changed |= rgb_wheel_sliders(
                        ui,
                        lang.t("Gain (Highlights)", "Gain (Света)"),
                        &mut effects.gain,
                        0.0..=2.5,
                        1.0,
                    );
                },
            ) {
                effects.lift = [0.0; 3];
                effects.gamma = [1.0; 3];
                effects.gain = [1.0; 3];
                effects_changed = true;
            }

            let hv_modified = effects.hue_shift_deg.abs() > 1e-3 || effects.vignette.abs() > 1e-4;
            if theme::section_card(
                ui,
                lang.t("Hue & Vignette", "Оттенок и виньетка"),
                hv_modified,
                Some(lang.t("Reset hue & vignette", "Сбросить оттенок и виньетку")),
                |ui| {
                    effects_changed |= slider_f32_reset(
                        ui,
                        &mut effects.hue_shift_deg,
                        -180.0..=180.0,
                        0.0,
                        lang.t("Hue Shift °", "Оттенок °"),
                        Some(0),
                    );
                    effects_changed |= slider_f32_reset(
                        ui,
                        &mut effects.vignette,
                        0.0..=1.0,
                        0.0,
                        lang.t("Vignette", "Виньетка"),
                        Some(2),
                    );
                },
            ) {
                effects.hue_shift_deg = 0.0;
                effects.vignette = 0.0;
                effects_changed = true;
            }
        }

        InspectorTab::Fx => {
            let filters_modified = effects.blend_mode != BlendMode::Normal
                || effects.blur_radius.abs() > 1e-4
                || effects.sharpen_amount.abs() > 1e-4;
            if theme::section_card(
                ui,
                lang.t("Blend & Filters", "Наложение и фильтры"),
                filters_modified,
                Some(lang.t("Reset blend, blur & sharpen", "Сбросить наложение и фильтры")),
                |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(lang.t("Blend Mode:", "Наложение:"))
                                .size(11.0)
                                .color(theme::TEXT_MUTED),
                        );
                        egui::ComboBox::from_id_salt("insp_blend_mode")
                            .width(120.0)
                            .selected_text(effects.blend_mode.name())
                            .show_ui(ui, |ui| {
                                for mode in BlendMode::ALL {
                                    if ui
                                        .selectable_value(
                                            &mut effects.blend_mode,
                                            mode,
                                            mode.name(),
                                        )
                                        .changed()
                                    {
                                        effects_changed = true;
                                    }
                                }
                            });
                    });
                    ui.add_space(4.0);
                    effects_changed |= slider_f32_reset(
                        ui,
                        &mut effects.blur_radius,
                        0.0..=20.0,
                        0.0,
                        lang.t("Blur", "Размытие"),
                        Some(1),
                    );
                    effects_changed |= slider_f32_reset(
                        ui,
                        &mut effects.sharpen_amount,
                        0.0..=2.0,
                        0.0,
                        lang.t("Sharpen", "Резкость"),
                        Some(2),
                    );
                },
            ) {
                effects.blend_mode = BlendMode::Normal;
                effects.blur_radius = 0.0;
                effects.sharpen_amount = 0.0;
                effects_changed = true;
            }

            let chroma_modified = effects.chroma_key_enabled;
            if theme::section_card(
                ui,
                lang.t("Chroma Key", "Хромакей"),
                chroma_modified,
                Some(lang.t("Reset chroma key", "Сбросить хромакей")),
                |ui| {
                    ui.horizontal(|ui| {
                        effects_changed |= ui
                            .checkbox(
                                &mut effects.chroma_key_enabled,
                                lang.t("Enable Chroma Key", "Включить хромакей"),
                            )
                            .changed();
                        if effects.chroma_key_enabled {
                            effects_changed |= ui
                                .color_edit_button_rgb(&mut effects.chroma_key_rgb)
                                .changed();
                        }
                    });
                    if effects.chroma_key_enabled {
                        ui.add_space(4.0);
                        effects_changed |= slider_f32_reset(
                            ui,
                            &mut effects.chroma_key_similarity,
                            0.0..=1.0,
                            0.25,
                            lang.t("Similarity", "Сходство"),
                            Some(2),
                        );
                        effects_changed |= slider_f32_reset(
                            ui,
                            &mut effects.chroma_key_smoothness,
                            0.0..=0.5,
                            0.10,
                            lang.t("Smoothness", "Плавность"),
                            Some(2),
                        );
                    }
                },
            ) {
                effects.chroma_key_enabled = false;
                effects.chroma_key_rgb = [0.0, 1.0, 0.0];
                effects.chroma_key_similarity = 0.25;
                effects.chroma_key_smoothness = 0.10;
                effects_changed = true;
            }
        }

        InspectorTab::Audio => {
            // Audio source management card: Replace Audio, Detach Audio, Remove Audio Only
            theme::section_card(
                ui,
                lang.t("Clip Audio Track", "Аудиодорожка клипа"),
                linked_audio_target.is_some(),
                None,
                |ui| {
                    if let Some((a_tid, a_clip)) = linked_audio_target {
                        let a_trk_name = project
                            .timeline
                            .find_track(a_tid)
                            .map(|t| t.name.as_str())
                            .unwrap_or("A");
                        let a_asset_name = project
                            .media
                            .get(a_clip.source)
                            .map(|a| a.name.as_str())
                            .unwrap_or(lang.t("Unknown", "Неизвестно"));
                        ui.label(
                            RichText::new(format!("{a_trk_name} · {a_asset_name}"))
                                .size(11.0)
                                .color(theme::TEXT_MUTED),
                        );
                        ui.add_space(4.0);
                    } else {
                        ui.label(
                            RichText::new(lang.t(
                                "No audio attached to this video clip.",
                                "У этого видеоклипа нет звука.",
                            ))
                            .size(11.0)
                            .color(theme::TEXT_MUTED),
                        );
                        ui.add_space(4.0);
                    }

                    ui.horizontal_wrapped(|ui| {
                        let replace_lbl = if linked_audio_target.is_some() {
                            lang.t("Replace Audio...", "Заменить звук...")
                        } else {
                            lang.t("Add Audio...", "Добавить звук...")
                        };
                        if ui.small_button(replace_lbl).clicked() {
                            actions.push(AppAction::ReplaceClipAudioFromFile(clip_id));
                        }
                        if linked_audio_target.is_some() && clip.link.is_some()
                            && ui
                                .small_button(lang.t("Detach Audio", "Отделить звук"))
                                .clicked()
                        {
                            actions.push(AppAction::ExecuteCommand(Box::new(
                                UnlinkClips::new(vec![clip_id]),
                            )));
                        }
                        if linked_audio_target.is_some()
                            && ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(lang.t("Remove Audio", "Удалить звук"))
                                            .size(11.0)
                                            .color(Color32::WHITE),
                                    )
                                    .fill(theme::ACCENT_RED)
                                    .small(),
                                )
                                .clicked()
                        {
                            actions.push(AppAction::RemoveAudioOnly(clip_id));
                        }
                    });

                    let mut audio_assets: Vec<_> = project
                        .media
                        .assets
                        .values()
                        .filter(|a| a.audio.is_some())
                        .collect();
                    audio_assets.sort_by(|a, b| a.name.cmp(&b.name));
                    if !audio_assets.is_empty() {
                        ui.add_space(4.0);
                        egui::ComboBox::from_id_salt(("insp_replace_audio_pool", clip_id))
                            .width(190.0)
                            .selected_text(lang.t(
                                "Replace from Media Pool...",
                                "Заменить из медиатеки...",
                            ))
                            .show_ui(ui, |ui| {
                                for asset in audio_assets {
                                    if ui.selectable_label(false, &asset.name).clicked() {
                                        actions.push(AppAction::ReplaceClipAudioWithAsset {
                                            clip_id,
                                            media_id: asset.id,
                                        });
                                    }
                                }
                            });
                    }
                },
            );

            if let Some((_, a_clip)) = linked_audio_target {
            let a_clip_id = a_clip.id;
            let level_modified = audio.gain_db.abs() > 1e-3
                || audio.pan.abs() > 1e-3
                || !a_clip.keyframes.volume_db.is_empty();
            if theme::section_card(
                ui,
                lang.t("Volume & Pan", "Громкость и панорама"),
                level_modified,
                Some(lang.t("Reset volume & pan", "Сбросить громкость и панораму")),
                |ui| {
                    audio_props_changed |= keyframed_slider_row(
                        ui,
                        a_clip,
                        KeyframeParam::VolumeDb,
                        audio_local_t,
                        default_easing,
                        &mut audio.gain_db,
                        -48.0..=12.0,
                        0.0,
                        lang.t("Gain (dB)", "Громк. (дБ)"),
                        lang,
                        actions,
                    );
                    audio_props_changed |= slider_f32_reset(
                        ui,
                        &mut audio.pan,
                        -1.0..=1.0,
                        0.0,
                        lang.t("Pan", "Панорама"),
                        Some(2),
                    );
                },
            ) {
                audio.gain_db = 0.0;
                audio.pan = 0.0;
                reset_audio = true;
                audio_props_changed = true;
                if !a_clip.keyframes.volume_db.is_empty() {
                    actions.push(AppAction::ClearKeyframes {
                        clip_id: a_clip_id,
                        param: KeyframeParam::VolumeDb,
                    });
                }
            }

            if theme::section_card(
                ui,
                lang.t("Fade In / Out (ms)", "Фейды (мс)"),
                dsp.has_fades(),
                Some(lang.t("Reset fades", "Сбросить фейды")),
                |ui| {
                    let mut fade_in_ms = (dsp.fade_in.as_secs_f64() * 1000.0).round() as i64;
                    let r_in = ui.add(
                        egui::Slider::new(&mut fade_in_ms, 0..=5000)
                            .text(lang.t("Fade In", "Появление")),
                    );
                    if r_in.double_clicked() && fade_in_ms != 0 {
                        dsp.fade_in = Time::ZERO;
                        dsp_changed = true;
                    } else if r_in.changed() {
                        dsp.fade_in = Time::from_millis(fade_in_ms.max(0));
                        dsp_changed = true;
                    }

                    let mut fade_out_ms = (dsp.fade_out.as_secs_f64() * 1000.0).round() as i64;
                    let r_out = ui.add(
                        egui::Slider::new(&mut fade_out_ms, 0..=5000)
                            .text(lang.t("Fade Out", "Затухание")),
                    );
                    if r_out.double_clicked() && fade_out_ms != 0 {
                        dsp.fade_out = Time::ZERO;
                        dsp_changed = true;
                    } else if r_out.changed() {
                        dsp.fade_out = Time::from_millis(fade_out_ms.max(0));
                        dsp_changed = true;
                    }
                },
            ) {
                dsp.fade_in = Time::ZERO;
                dsp.fade_out = Time::ZERO;
                dsp_changed = true;
            }

            if theme::section_card(
                ui,
                lang.t("3-Band EQ (dB)", "3-полосный EQ (дБ)"),
                dsp.has_eq(),
                Some(lang.t("Reset 3-band EQ", "Сбросить эквалайзер")),
                |ui| {
                    dsp_changed |= slider_f32_reset(
                        ui,
                        &mut dsp.low_db,
                        -18.0..=18.0,
                        0.0,
                        lang.t("Low", "Низкие"),
                        Some(1),
                    );
                    dsp_changed |= slider_f32_reset(
                        ui,
                        &mut dsp.mid_db,
                        -18.0..=18.0,
                        0.0,
                        lang.t("Mid", "Средние"),
                        Some(1),
                    );
                    dsp_changed |= slider_f32_reset(
                        ui,
                        &mut dsp.high_db,
                        -18.0..=18.0,
                        0.0,
                        lang.t("High", "Высокие"),
                        Some(1),
                    );
                },
            ) {
                dsp.low_db = 0.0;
                dsp.mid_db = 0.0;
                dsp.high_db = 0.0;
                dsp_changed = true;
            }

            if theme::section_card(
                ui,
                lang.t("Gate & Compressor", "Шумоподавление и компрессор"),
                dsp.has_dynamics(),
                Some(lang.t("Reset dynamics", "Сбросить динамику")),
                |ui| {
                    dsp_changed |= slider_f32_reset(
                        ui,
                        &mut dsp.gate_threshold_db,
                        -80.0..=0.0,
                        -80.0,
                        lang.t("Noise Gate (dB)", "Шумоподав. (дБ)"),
                        Some(1),
                    );
                    dsp_changed |= slider_f32_reset(
                        ui,
                        &mut dsp.comp_threshold_db,
                        -60.0..=0.0,
                        0.0,
                        lang.t("Comp Thresh (dB)", "Порог компр."),
                        Some(1),
                    );
                    dsp_changed |= slider_f32_reset(
                        ui,
                        &mut dsp.comp_ratio,
                        1.0..=20.0,
                        1.0,
                        lang.t("Comp Ratio", "Степень компр."),
                        Some(1),
                    );
                },
            ) {
                let def = ClipAudioDsp::default();
                dsp.gate_threshold_db = def.gate_threshold_db;
                dsp.comp_threshold_db = def.comp_threshold_db;
                dsp.comp_ratio = def.comp_ratio;
                dsp_changed = true;
            }
            }
            }
        }
        show_caption_style_card(ui, project, lang, actions);
    });

    ui.ctx()
        .data_mut(|d| d.insert_temp(easing_id, easing_to_u8(default_easing)));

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
                audio: clip.audio,
                color_adjust: base_color,
            },
            Some(clip_id.0.as_u128() as u64),
        ))));
    }

    if audio_props_changed
        && let Some((_, a_clip)) = linked_audio_target
        && let Some(a_cid) = audio_target_clip_id
    {
        let mut base_audio = audio;
        if !reset_audio && !a_clip.keyframes.volume_db.is_empty() {
            base_audio.gain_db = a_clip.audio.gain_db;
        }
        actions.push(AppAction::ExecuteCommand(Box::new(SetClipProps::new(
            a_cid,
            ClipPropsSnapshot {
                transform: a_clip.transform,
                opacity: a_clip.opacity,
                audio: base_audio,
                color_adjust: a_clip.color_adjust(),
            },
            Some(a_cid.0.as_u128() as u64),
        ))));
    }

    if effects_changed {
        actions.push(AppAction::SetClipEffects { clip_id, effects });
    }

    if dsp_changed && let (Some(a_tid), Some(a_cid)) = (audio_target_track_id, audio_target_clip_id)
    {
        actions.push(AppAction::SetClipAudioDsp {
            track_id: a_tid,
            clip_id: a_cid,
            dsp,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_cover_scale_landscape_in_vertical_9_16() {
        let scale = compute_cover_scale(1080, 1920, 1920, 1080, 0);
        assert!(
            (scale - 3.160_493_9).abs() < 1e-3,
            "expected ~3.1605x for 16:9 clip in 9:16 sequence, got {scale}"
        );
    }

    #[test]
    fn compute_cover_scale_handles_rotation_and_matching_aspect() {
        let same = compute_cover_scale(1920, 1080, 1920, 1080, 0);
        assert!((same - 1.0).abs() < 1e-5);

        let rotated = compute_cover_scale(1080, 1920, 1920, 1080, 90);
        assert!((rotated - 1.0).abs() < 1e-5);

        let zero_guard = compute_cover_scale(0, 1920, 1920, 1080, 0);
        assert!((zero_guard - 1.0).abs() < 1e-5);

        let clamped = compute_cover_scale(100, 1000, 1000, 100, 0);
        assert!((clamped - 8.0).abs() < 1e-5);
    }
}

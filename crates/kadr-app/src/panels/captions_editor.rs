use crate::dialogs::ai::{
    AiDialogAction, AiDialogState, AiWorkbenchTab, draft_chapters_from_captions,
    format_chapter_timestamp,
};
use crate::dialogs::tinyasr_engine::TinyAsrProgress;
use crate::i18n::Language;
use crate::icons;
use crate::panels::AppAction;
use crate::theme;
use egui::{Align, Color32, CornerRadius, FontId, Layout, Rect, RichText, Stroke, Vec2};
use kadr_core::{
    AddCaption, CaptionAppearance, CaptionCue, CaptionId, CaptionStyle, ClipId, MergeCaptions,
    Project, RemoveCaption, ReplaceCaptions, SplitCaption, Time, UpdateCaption,
    format_ass_with_appearance, format_srt, format_vtt, is_webvtt_content, parse_srt, parse_vtt,
};

#[derive(Debug, Clone)]
pub struct CaptionsEditorState {
    pub follow_playhead: bool,
    pub auto_scroll_paused: bool,
    pub last_active_cue: Option<CaptionId>,
    pub search_query: String,
    pub replace_query: String,
    pub show_replace: bool,
    pub ai_expanded: bool,
    pub ai_sub_tab: AiWorkbenchTab,
    pub focus_cue: Option<CaptionId>,
    pub editing_cue: Option<(CaptionId, String)>,
    pub confirm_clear: bool,
}

impl Default for CaptionsEditorState {
    fn default() -> Self {
        Self {
            follow_playhead: true,
            auto_scroll_paused: false,
            last_active_cue: None,
            search_query: String::new(),
            replace_query: String::new(),
            show_replace: false,
            ai_expanded: true,
            ai_sub_tab: AiWorkbenchTab::TinyAsr,
            focus_cue: None,
            editing_cue: None,
            confirm_clear: false,
        }
    }
}

const ACCENT_SWATCHES: [([u8; 4], &str, &str); 5] = [
    ([0xD9, 0x9B, 0x26, 0xFF], "Amber", "Янтарь"),
    ([0xE8, 0x5D, 0x3F, 0xFF], "Vermilion", "Киноварь"),
    ([0xFA, 0xCC, 0x15, 0xFF], "Yellow", "Жёлтый"),
    ([0x94, 0x78, 0xD4, 0xFF], "Lavender", "Лаванда"),
    ([0xFF, 0xFF, 0xFF, 0xFF], "White", "Белый"),
];

#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    project: &Project,
    playhead: Time,
    primary_selected: Option<ClipId>,
    selected_caption: Option<CaptionId>,
    state: &mut CaptionsEditorState,
    ai_dialog: &mut AiDialogState,
    actions: &mut Vec<AppAction>,
    ai_actions: &mut Vec<AiDialogAction>,
    lang: Language,
) {
    let captions = &project.timeline.captions;
    let captions_locked = project.timeline.captions_locked;
    let fps = project.settings.fps;

    // 1. Collapsible TinyASR / AI Workbench at top of Subtitles tab
    show_ai_workbench_section(
        ui,
        ctx,
        project,
        primary_selected,
        state,
        ai_dialog,
        ai_actions,
        lang,
    );

    // Optional drafted YouTube chapters box
    if !ai_dialog.draft_chapters_text.is_empty() {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(lang.t("Draft Chapters", "Черновик глав"))
                    .size(11.0)
                    .strong()
                    .color(theme::TEXT_PRIMARY),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button("×").clicked() {
                    ai_dialog.draft_chapters_text.clear();
                }
                if ui.small_button(lang.t("Copy", "Копировать")).clicked() {
                    ctx.copy_text(ai_dialog.draft_chapters_text.clone());
                    actions.push(AppAction::SetStatus(
                        lang.t("Chapters copied to clipboard", "Главы скопированы в буфер")
                            .to_string(),
                    ));
                }
            });
        });
        ui.add(
            egui::TextEdit::multiline(&mut ai_dialog.draft_chapters_text)
                .desired_rows(3)
                .desired_width(f32::INFINITY)
                .font(FontId::monospace(11.0)),
        );
    }

    draw_hairline(ui);

    // 2. Subtitle List Toolbar (Search/Replace, Follow Playhead, +, •••)
    show_list_toolbar(
        ui,
        project,
        playhead,
        captions_locked,
        state,
        ai_dialog,
        actions,
        lang,
    );

    if state.show_replace {
        show_replace_bar(ui, captions, captions_locked, state, actions, lang);
    }

    if state.confirm_clear {
        ui.add_space(3.0);
        egui::Frame::new()
            .fill(theme::BG_ELEVATED)
            .stroke(Stroke::new(1.0, theme::ACCENT_VERMILION))
            .corner_radius(CornerRadius::same(3))
            .inner_margin(egui::Margin::symmetric(8, 5))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(lang.t("Clear all subtitles?", "Удалить все субтитры?"))
                            .size(11.0)
                            .color(theme::TEXT_PRIMARY),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button(lang.t("Cancel", "Отмена")).clicked() {
                            state.confirm_clear = false;
                        }
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(lang.t("Clear", "Удалить"))
                                        .size(11.0)
                                        .color(Color32::WHITE),
                                )
                                .fill(theme::ACCENT_VERMILION)
                                .stroke(Stroke::NONE),
                            )
                            .clicked()
                        {
                            state.confirm_clear = false;
                            state.editing_cue = None;
                            actions.push(AppAction::ExecuteCommand(Box::new(
                                ReplaceCaptions::new(Vec::new()),
                            )));
                            actions.push(AppAction::SelectCaption(None));
                            actions.push(AppAction::SetStatus(
                                lang.t("Subtitles cleared", "Субтитры очищены").to_string(),
                            ));
                        }
                    });
                });
            });
    }

    ui.add_space(4.0);

    // Reserve fixed height at the bottom for the pinned CaptionAppearance style strip
    let style_strip_height = 148.0;
    let list_height = (ui.available_height() - style_strip_height).max(96.0);

    // 3. Virtualized Subtitle Cue List
    let active_cue_id = project.timeline.caption_at(playhead).map(|c| c.id);

    // Track playhead transition to trigger auto-scroll only when the active cue changes
    let active_changed = active_cue_id != state.last_active_cue;
    state.last_active_cue = active_cue_id;

    let query_lower = state.search_query.trim().to_lowercase();
    let filtered_indices: Vec<usize> = captions
        .iter()
        .enumerate()
        .filter(|(_, c)| query_lower.is_empty() || c.text.to_lowercase().contains(&query_lower))
        .map(|(i, _)| i)
        .collect();

    // If focus_cue was requested (e.g. double-click CC pill or '+' button), jump directly to it
    let scroll_target_cue = state.focus_cue.or(
        if state.follow_playhead && !state.auto_scroll_paused && active_changed {
            active_cue_id
        } else {
            None
        },
    );

    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), list_height),
        Layout::top_down(Align::LEFT),
        |ui| {
            if filtered_indices.is_empty() {
                ui.add_space(16.0);
                ui.vertical_centered(|ui| {
                    let msg = if captions.is_empty() {
                        lang.t(
                            "No subtitles yet.\nRun TinyASR above, press +, or import SRT/VTT.",
                            "Субтитров пока нет.\nЗапустите TinyASR выше, нажмите + или импортируйте SRT/VTT.",
                        )
                    } else {
                        lang.t("No matching subtitles.", "Совпадений не найдено.")
                    };
                    ui.label(RichText::new(msg).size(12.0).color(theme::TEXT_MUTED));
                });
                return;
            }

            let row_height = 48.0;
            let scroll_out = egui::ScrollArea::vertical()
                .id_salt("subtitles_virtual_list")
                .auto_shrink([false, false])
                .max_height(list_height)
                .show_rows(ui, row_height, filtered_indices.len(), |ui, row_range| {
                    // If target cue is outside the rendered viewport, reserve/scroll toward it
                    if let Some(target_id) = scroll_target_cue
                        && let Some(pos) = filtered_indices
                            .iter()
                            .position(|&ci| captions[ci].id == target_id)
                        && !row_range.contains(&pos)
                    {
                        let target_y = pos as f32 * row_height;
                        let target_rect = Rect::from_min_size(
                            egui::pos2(ui.min_rect().left(), ui.min_rect().top() + target_y),
                            Vec2::new(ui.available_width(), row_height),
                        );
                        ui.scroll_to_rect(target_rect, Some(Align::Center));
                    }

                    for filtered_idx in row_range {
                        let cue_idx = filtered_indices[filtered_idx];
                        let cue = &captions[cue_idx];
                        let next_cue_id = captions.get(cue_idx + 1).map(|c| c.id);
                        let is_active = active_cue_id == Some(cue.id);
                        let is_selected = selected_caption == Some(cue.id);

                        let row_resp = show_cue_row(
                            ui,
                            cue,
                            next_cue_id,
                            playhead,
                            fps,
                            is_active,
                            is_selected,
                            captions_locked,
                            state,
                            actions,
                            lang,
                        );

                        if scroll_target_cue == Some(cue.id) {
                            row_resp.scroll_to_me(Some(Align::Center));
                        }
                    }
                });

            // Auto-pause follow_playhead if user manually scrolls the subtitle list
            let wheel_y = ui.input(|i| i.smooth_scroll_delta.y);
            if state.follow_playhead
                && wheel_y.abs() > 1.0
                && ui.rect_contains_pointer(scroll_out.inner_rect)
            {
                state.auto_scroll_paused = true;
            }
        },
    );

    draw_hairline(ui);

    // 4. Pinned Bottom CaptionAppearance Style Strip
    show_appearance_strip(ui, &project.timeline.caption_appearance, actions, lang);
}

#[allow(clippy::too_many_arguments)]
fn show_ai_workbench_section(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    project: &Project,
    primary_selected: Option<ClipId>,
    state: &mut CaptionsEditorState,
    ai_dialog: &mut AiDialogState,
    ai_actions: &mut Vec<AiDialogAction>,
    lang: Language,
) {
    let is_running = ai_dialog.is_running();
    let audio_running = ai_dialog.is_audio_running();
    let (stage, pct) = ai_dialog.tinyasr_progress.snapshot();

    ui.horizontal(|ui| {
        let header_resp = ui.add(
            egui::Button::new(
                RichText::new(format!("   {}", lang.t("AI Workbench", "AI-инструменты")))
                    .size(13.0)
                    .strong()
                    .color(theme::TEXT_PRIMARY),
            )
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::NONE),
        );
        let chev_c = egui::pos2(header_resp.rect.left() + 10.0, header_resp.rect.center().y);
        if state.ai_expanded {
            icons::draw_chevron_down(ui.painter(), chev_c, 7.5, theme::TEXT_MUTED);
        } else {
            icons::draw_chevron_right(ui.painter(), chev_c, 7.5, theme::TEXT_MUTED);
        }
        if header_resp.clicked() {
            state.ai_expanded = !state.ai_expanded;
        }

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if is_running && !state.ai_expanded {
                let badge = match stage {
                    TinyAsrProgress::STAGE_EXTRACT => lang.t("Extract", "Аудио").to_string(),
                    TinyAsrProgress::STAGE_VAD => "VAD".to_string(),
                    _ => format!("{pct}%"),
                };
                ui.label(
                    RichText::new(badge)
                        .size(11.0)
                        .strong()
                        .color(theme::ACCENT_AMBER),
                );
                ui.spinner();
            } else if audio_running && !state.ai_expanded {
                ui.spinner();
            } else if !state.ai_expanded {
                ui.label(
                    RichText::new(format!(
                        "{} {}",
                        project.timeline.captions.len(),
                        lang.t("cues", "репл.")
                    ))
                    .size(11.0)
                    .color(theme::TEXT_MUTED),
                );
            }
        });
    });

    if state.ai_expanded {
        ui.add_space(4.0);
        ai_dialog.show_docked_workbench(
            ui,
            ctx,
            project,
            primary_selected,
            &mut state.ai_sub_tab,
            lang,
            ai_actions,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn show_list_toolbar(
    ui: &mut egui::Ui,
    project: &Project,
    playhead: Time,
    captions_locked: bool,
    state: &mut CaptionsEditorState,
    ai_dialog: &mut AiDialogState,
    actions: &mut Vec<AppAction>,
    lang: Language,
) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let search_w = (ui.available_width() - 110.0).max(40.0);
        ui.add(
            egui::TextEdit::singleline(&mut state.search_query)
                .desired_width(search_w)
                .hint_text(lang.t("Search...", "Поиск...")),
        );

        // Toggle Replace row
        if icons::icon_button(
            ui,
            Vec2::new(22.0, 22.0),
            if state.show_replace {
                theme::BG_ELEVATED
            } else {
                Color32::TRANSPARENT
            },
            Stroke::new(1.0, theme::BORDER_HAIRLINE),
            CornerRadius::same(3),
            if state.show_replace {
                theme::TEXT_PRIMARY
            } else {
                theme::TEXT_MUTED
            },
            |painter, center, col| {
                icons::draw_swap_horizontal(painter, center, 11.5, col);
            },
        )
        .on_hover_text(lang.t("Find & Replace", "Найти и заменить"))
        .clicked()
        {
            state.show_replace = !state.show_replace;
        }

        // Amber Follow Playhead toggle
        let follow_active = state.follow_playhead && !state.auto_scroll_paused;
        let follow_col = if follow_active {
            theme::BG_CANVAS
        } else if state.follow_playhead {
            theme::ACCENT_AMBER
        } else {
            theme::TEXT_MUTED
        };
        if icons::icon_button(
            ui,
            Vec2::new(22.0, 22.0),
            if follow_active {
                theme::ACCENT_AMBER
            } else {
                theme::BG_ELEVATED
            },
            Stroke::new(
                1.0,
                if state.follow_playhead {
                    theme::ACCENT_AMBER
                } else {
                    theme::BORDER_HAIRLINE
                },
            ),
            CornerRadius::same(3),
            follow_col,
            |painter, center, col| {
                icons::draw_arrow_down(painter, center, 11.0, col);
            },
        )
        .on_hover_text(lang.t(
            "Follow playhead (auto-scroll active subtitle)",
            "Следовать за playhead (автоскролл активного субтитра)",
        ))
        .clicked()
        {
            if state.auto_scroll_paused && state.follow_playhead {
                state.auto_scroll_paused = false;
                state.last_active_cue = None;
            } else {
                state.follow_playhead = !state.follow_playhead;
                state.auto_scroll_paused = false;
                if state.follow_playhead {
                    state.last_active_cue = None;
                }
            }
        }

        // '+' Add subtitle cue at playhead
        if ui
            .add_enabled(
                !captions_locked,
                egui::Button::new(RichText::new("+").size(12.0).strong())
                    .min_size(Vec2::new(22.0, 22.0))
                    .fill(theme::BG_ELEVATED)
                    .stroke(Stroke::new(1.0, theme::BORDER_HAIRLINE)),
            )
            .on_hover_text(lang.t(
                "Add subtitle cue at playhead",
                "Добавить субтитр в позиции playhead",
            ))
            .clicked()
        {
            let start = playhead.max(Time::ZERO);
            let default_end = start + Time::from_secs_f64(2.5);
            let next_start = project
                .timeline
                .captions
                .iter()
                .filter(|c| c.start > start)
                .map(|c| c.start)
                .min();
            let end = match next_start {
                Some(ns) if ns > start + Time::from_millis(200) => default_end.min(ns),
                _ => default_end,
            };
            let cue = CaptionCue::new(
                start,
                end,
                lang.t("New subtitle", "Новый субтитр").to_string(),
            );
            let cue_id = cue.id;
            actions.push(AppAction::ExecuteCommand(Box::new(AddCaption::new(cue))));
            actions.push(AppAction::SelectCaption(Some(cue_id)));
            state.focus_cue = Some(cue_id);
        }

        // '•••' overflow menu (Import / Export SRT/VTT/ASS / Chapters / Clear)
        let more_btn = egui::Button::new("")
            .min_size(Vec2::new(22.0, 22.0))
            .fill(theme::BG_ELEVATED)
            .stroke(Stroke::new(1.0, theme::BORDER_HAIRLINE));
        icons::icon_menu_button(
            ui,
            more_btn,
            theme::TEXT_MUTED,
            |painter, center, col| {
                icons::draw_more_horiz(painter, center, 11.5, col);
            },
            |ui| {
                ui.set_min_width(170.0);
                if ui
                    .add_enabled(
                        !captions_locked,
                        egui::Button::new(lang.t("Import SRT / VTT...", "Импорт SRT / VTT...")),
                    )
                    .clicked()
                {
                    ui.close();
                    if let Some(path) = rfd::FileDialog::new()
                        .add_filter("Subtitles", &["srt", "vtt"])
                        .pick_file()
                    {
                        match std::fs::read_to_string(&path) {
                            Ok(content) => {
                                let is_vtt = is_webvtt_content(&content)
                                    || path
                                        .extension()
                                        .and_then(|e| e.to_str())
                                        .is_some_and(|e| e.eq_ignore_ascii_case("vtt"));
                                let cues = if is_vtt {
                                    parse_vtt(&content)
                                } else {
                                    parse_srt(&content)
                                };
                                if cues.is_empty() {
                                    actions.push(AppAction::SetStatus(
                                        lang.t(
                                            "No valid subtitle cues found in file.",
                                            "В файле не найдено корректных субтитров.",
                                        )
                                        .to_string(),
                                    ));
                                } else {
                                    let count = cues.len();
                                    actions.push(AppAction::ExecuteCommand(Box::new(
                                        ReplaceCaptions::new(cues),
                                    )));
                                    actions.push(AppAction::SetStatus(format!(
                                        "{}: {count}",
                                        lang.t("Imported subtitles", "Импортировано реплик")
                                    )));
                                }
                            }
                            Err(e) => {
                                actions.push(AppAction::SetStatus(format!(
                                    "{}: {e}",
                                    lang.t("Failed to read file", "Ошибка чтения файла")
                                )));
                            }
                        }
                    }
                }

                let has_cues = !project.timeline.captions.is_empty();
                ui.separator();

                if ui
                    .add_enabled(
                        has_cues,
                        egui::Button::new(lang.t("Export SRT...", "Экспорт SRT...")),
                    )
                    .clicked()
                {
                    ui.close();
                    if let Some(path) = rfd::FileDialog::new()
                        .add_filter("SubRip SRT", &["srt"])
                        .set_file_name("subtitles.srt")
                        .save_file()
                    {
                        let srt = format_srt(&project.timeline.captions);
                        let msg = match write_file_atomically(&path, &srt) {
                            Ok(()) => format!(
                                "{}: {}",
                                lang.t("Exported SRT", "Экспортирован SRT"),
                                path.display()
                            ),
                            Err(e) => {
                                format!("{}: {e}", lang.t("Export failed", "Ошибка экспорта"))
                            }
                        };
                        actions.push(AppAction::SetStatus(msg));
                    }
                }

                if ui
                    .add_enabled(
                        has_cues,
                        egui::Button::new(lang.t("Export VTT...", "Экспорт VTT...")),
                    )
                    .clicked()
                {
                    ui.close();
                    if let Some(path) = rfd::FileDialog::new()
                        .add_filter("WebVTT", &["vtt"])
                        .set_file_name("subtitles.vtt")
                        .save_file()
                    {
                        let vtt = format_vtt(&project.timeline.captions);
                        let msg = match write_file_atomically(&path, &vtt) {
                            Ok(()) => format!(
                                "{}: {}",
                                lang.t("Exported VTT", "Экспортирован VTT"),
                                path.display()
                            ),
                            Err(e) => {
                                format!("{}: {e}", lang.t("Export failed", "Ошибка экспорта"))
                            }
                        };
                        actions.push(AppAction::SetStatus(msg));
                    }
                }

                if ui
                    .add_enabled(
                        has_cues,
                        egui::Button::new(
                            lang.t("Export Styled ASS...", "Экспорт стилизованного ASS..."),
                        ),
                    )
                    .clicked()
                {
                    ui.close();
                    if let Some(path) = rfd::FileDialog::new()
                        .add_filter("Advanced SubStation Alpha", &["ass"])
                        .set_file_name("subtitles.ass")
                        .save_file()
                    {
                        let ass = format_ass_with_appearance(
                            &project.timeline.captions,
                            project.settings.width,
                            project.settings.height,
                            &project.timeline.caption_appearance,
                        );
                        let msg = match write_file_atomically(&path, &ass) {
                            Ok(()) => format!(
                                "{}: {}",
                                lang.t("Exported ASS", "Экспортирован ASS"),
                                path.display()
                            ),
                            Err(e) => {
                                format!("{}: {e}", lang.t("Export failed", "Ошибка экспорта"))
                            }
                        };
                        actions.push(AppAction::SetStatus(msg));
                    }
                }

                ui.separator();

                if ui
                    .add_enabled(
                        has_cues,
                        egui::Button::new(
                            lang.t("Draft YouTube Chapters", "Черновик глав YouTube"),
                        ),
                    )
                    .clicked()
                {
                    ui.close();
                    let ch = draft_chapters_from_captions(&project.timeline.captions, 2.0, 10.0);
                    ai_dialog.draft_chapters_text = ch
                        .into_iter()
                        .map(|(t, title)| format!("{} {title}", format_chapter_timestamp(t)))
                        .collect::<Vec<_>>()
                        .join("\n");
                }

                if ui
                    .add_enabled(
                        has_cues && !captions_locked,
                        egui::Button::new(
                            RichText::new(lang.t("Clear All...", "Очистить все..."))
                                .color(theme::ACCENT_VERMILION),
                        ),
                    )
                    .clicked()
                {
                    ui.close();
                    state.confirm_clear = true;
                }
            },
        );
    });

    // If auto-scroll was paused by manual interaction, display a compact "Jump to current" pill
    if state.follow_playhead && state.auto_scroll_paused {
        ui.add_space(3.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(lang.t("Auto-scroll paused", "Автоскролл на паузе"))
                    .size(11.0)
                    .color(theme::TEXT_MUTED),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(lang.t("Jump to current", "К текущему"))
                                .size(11.0)
                                .color(theme::ACCENT_AMBER),
                        )
                        .fill(theme::BG_ELEVATED)
                        .stroke(Stroke::new(1.0, theme::ACCENT_AMBER)),
                    )
                    .clicked()
                {
                    state.auto_scroll_paused = false;
                    state.last_active_cue = None;
                }
            });
        });
    }
}

fn show_replace_bar(
    ui: &mut egui::Ui,
    captions: &[CaptionCue],
    captions_locked: bool,
    state: &mut CaptionsEditorState,
    actions: &mut Vec<AppAction>,
    lang: Language,
) {
    ui.add_space(3.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let w = (ui.available_width() - 92.0).max(40.0);
        ui.add(
            egui::TextEdit::singleline(&mut state.replace_query)
                .desired_width(w)
                .hint_text(lang.t("Replace with...", "Заменить на...")),
        );
        let needle = state.search_query.trim();
        let can_replace = !captions_locked && !needle.is_empty() && !captions.is_empty();
        if ui
            .add_enabled(
                can_replace,
                egui::Button::new(RichText::new(lang.t("Replace All", "Заменить")).size(11.0)),
            )
            .clicked()
        {
            let needle_lower = needle.to_lowercase();
            let replacement = state.replace_query.as_str();
            let mut updated = captions.to_vec();
            let mut changed_count = 0usize;
            for cue in &mut updated {
                if cue.text.to_lowercase().contains(&needle_lower) {
                    let mut out = String::with_capacity(cue.text.len());
                    let chars: Vec<(usize, char)> = cue.text.char_indices().collect();
                    let needle_chars: Vec<char> = needle_lower.chars().collect();
                    let mut ci = 0usize;
                    while ci < chars.len() {
                        let matched = ci + needle_chars.len() <= chars.len()
                            && chars[ci..ci + needle_chars.len()]
                                .iter()
                                .zip(needle_chars.iter())
                                .all(|(&(_, c), &nc)| {
                                    let mut lc = c.to_lowercase();
                                    lc.next() == Some(nc) && lc.next().is_none()
                                });
                        if matched {
                            out.push_str(replacement);
                            ci += needle_chars.len();
                        } else {
                            out.push(chars[ci].1);
                            ci += 1;
                        }
                    }
                    if out != cue.text {
                        cue.text = out;
                        cue.words.clear();
                        changed_count += 1;
                    }
                }
            }
            if changed_count > 0 {
                state.editing_cue = None;
                actions.push(AppAction::ExecuteCommand(Box::new(ReplaceCaptions::new(
                    updated,
                ))));
                actions.push(AppAction::SetStatus(format!(
                    "{}: {changed_count}",
                    lang.t("Replaced in cues", "Заменено в репликах")
                )));
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn show_cue_row(
    ui: &mut egui::Ui,
    cue: &CaptionCue,
    next_cue_id: Option<CaptionId>,
    playhead: Time,
    fps: kadr_core::Rational,
    is_active: bool,
    is_selected: bool,
    captions_locked: bool,
    state: &mut CaptionsEditorState,
    actions: &mut Vec<AppAction>,
    lang: Language,
) -> egui::Response {
    let row_fill = if is_active || is_selected {
        theme::BG_ELEVATED
    } else {
        Color32::TRANSPARENT
    };

    let frame_resp = egui::Frame::new()
        .fill(row_fill)
        .inner_margin(egui::Margin {
            left: 8,
            right: 4,
            top: 3,
            bottom: 3,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Top sub-row: clickable timecode + duration on left, Split / Merge / Delete on right
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let tc = cue.start.format_timecode(fps);
                let dur = (cue.end - cue.start).as_secs_f64().max(0.0);
                if ui
                    .add(
                        egui::Button::new(RichText::new(tc).font(FontId::monospace(11.0)).color(
                            if is_active {
                                theme::ACCENT_AMBER
                            } else {
                                theme::TEXT_MUTED
                            },
                        ))
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::NONE),
                    )
                    .on_hover_text(lang.t("Jump playhead to cue start", "Перейти к началу фразы"))
                    .clicked()
                {
                    actions.push(AppAction::SeekTo(cue.start));
                    actions.push(AppAction::SelectCaption(Some(cue.id)));
                }

                ui.label(
                    RichText::new(format!("{dur:.1}s"))
                        .size(11.0)
                        .color(theme::TEXT_MUTED.gamma_multiply(0.75)),
                );

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    // Delete button
                    if ui
                        .add_enabled(
                            !captions_locked,
                            egui::Button::new(
                                RichText::new("×").size(11.0).color(theme::TEXT_MUTED),
                            )
                            .min_size(Vec2::new(18.0, 16.0))
                            .fill(Color32::TRANSPARENT)
                            .stroke(Stroke::NONE),
                        )
                        .on_hover_text(lang.t("Delete cue", "Удалить сегмент"))
                        .clicked()
                    {
                        if state
                            .editing_cue
                            .as_ref()
                            .is_some_and(|(eid, _)| *eid == cue.id)
                        {
                            state.editing_cue = None;
                        }
                        actions.push(AppAction::ExecuteCommand(Box::new(RemoveCaption::new(
                            cue.id,
                        ))));
                    }

                    // Merge with next button
                    if let Some(next_id) = next_cue_id
                        && ui
                            .add_enabled_ui(!captions_locked, |ui| {
                                icons::icon_button(
                                    ui,
                                    Vec2::new(18.0, 16.0),
                                    Color32::TRANSPARENT,
                                    Stroke::NONE,
                                    CornerRadius::same(2),
                                    theme::TEXT_MUTED,
                                    |painter, center, col| {
                                        icons::draw_merge_plus(painter, center, 10.5, col);
                                    },
                                )
                                .on_hover_text(
                                    lang.t("Merge with next subtitle", "Склеить со следующим"),
                                )
                            })
                            .inner
                            .clicked()
                    {
                        state.editing_cue = None;
                        actions.push(AppAction::ExecuteCommand(Box::new(MergeCaptions::new(
                            cue.id, next_id,
                        ))));
                    }

                    // Split at playhead (or cue midpoint if playhead is outside cue)
                    let min_split = Time::from_millis(200);
                    let can_split = !captions_locked && (cue.end - cue.start) >= min_split;
                    if ui
                        .add_enabled_ui(can_split, |ui| {
                            icons::icon_button(
                                ui,
                                Vec2::new(18.0, 16.0),
                                Color32::TRANSPARENT,
                                Stroke::NONE,
                                CornerRadius::same(2),
                                theme::TEXT_MUTED,
                                |painter, center, col| {
                                    icons::draw_scissors(painter, center, 11.0, col);
                                },
                            )
                            .on_hover_text(lang.t(
                                "Split cue at playhead (or midpoint)",
                                "Разделить по playhead (или по центру)",
                            ))
                        })
                        .inner
                        .clicked()
                    {
                        let margin = Time::from_millis(100);
                        let split_at =
                            if playhead > cue.start + margin && playhead < cue.end - margin {
                                playhead
                            } else {
                                cue.start
                                    + Time::from_secs_f64((cue.end - cue.start).as_secs_f64() * 0.5)
                            };
                        state.editing_cue = None;
                        actions.push(AppAction::ExecuteCommand(Box::new(SplitCaption::new(
                            cue.id, split_at,
                        ))));
                    }
                });
            });

            // Bottom sub-row: inline editable single-line text
            let is_editing = state
                .editing_cue
                .as_ref()
                .is_some_and(|(eid, _)| *eid == cue.id);
            let want_focus = state.focus_cue == Some(cue.id);
            if want_focus && !captions_locked {
                state.editing_cue = Some((cue.id, cue.text.replace('\n', " ")));
                state.focus_cue = None;
            }

            let edit_id = ui.make_persistent_id(("caption_inline_edit", cue.id));
            if !captions_locked && (is_editing || want_focus) {
                let mut commit = false;
                let mut cancel = false;
                if let Some((_, ref mut buf)) = state.editing_cue {
                    let resp = ui.add(
                        egui::TextEdit::singleline(buf)
                            .id(edit_id)
                            .desired_width(ui.available_width())
                            .font(FontId::proportional(12.0)),
                    );
                    if want_focus {
                        resp.request_focus();
                    }
                    if resp.has_focus() {
                        state.auto_scroll_paused = true;
                    }
                    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        cancel = true;
                    } else if (resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                        || resp.lost_focus()
                    {
                        commit = true;
                    }
                }
                if cancel {
                    state.editing_cue = None;
                } else if commit && let Some((eid, new_text)) = state.editing_cue.take() {
                    let trimmed = new_text.trim().to_string();
                    let orig_flat = cue.text.replace('\n', " ");
                    if eid == cue.id
                        && !trimmed.is_empty()
                        && trimmed != cue.text
                        && trimmed != orig_flat.trim()
                    {
                        actions.push(AppAction::ExecuteCommand(Box::new(UpdateCaption::new(
                            cue.id, cue.start, cue.end, trimmed,
                        ))));
                    }
                }
            } else {
                let display_text = cue.text.replace('\n', " ");
                let text_resp = ui.add(
                    egui::Label::new(
                        RichText::new(display_text)
                            .size(12.0)
                            .color(theme::TEXT_PRIMARY),
                    )
                    .truncate()
                    .sense(egui::Sense::click()),
                );
                if text_resp.clicked() {
                    actions.push(AppAction::SelectCaption(Some(cue.id)));
                    if !captions_locked {
                        state.editing_cue = Some((cue.id, cue.text.replace('\n', " ")));
                        state.focus_cue = Some(cue.id);
                    }
                }
            }
        });

    let rect = frame_resp.response.rect;
    // Left 3px amber bar for active cue, subtle 1px bottom hairline
    if is_active {
        let bar = Rect::from_min_max(rect.min, egui::pos2(rect.left() + 3.0, rect.bottom()));
        ui.painter()
            .rect_filled(bar, CornerRadius::ZERO, theme::ACCENT_AMBER);
    } else if is_selected {
        let bar = Rect::from_min_max(rect.min, egui::pos2(rect.left() + 2.0, rect.bottom()));
        ui.painter()
            .rect_filled(bar, CornerRadius::ZERO, theme::ACCENT_VIDEO);
    }
    ui.painter().line_segment(
        [
            egui::pos2(rect.left(), rect.bottom()),
            egui::pos2(rect.right(), rect.bottom()),
        ],
        Stroke::new(1.0, theme::BORDER_HAIRLINE.gamma_multiply(0.6)),
    );

    frame_resp.response
}

fn show_appearance_strip(
    ui: &mut egui::Ui,
    appearance: &CaptionAppearance,
    actions: &mut Vec<AppAction>,
    lang: Language,
) {
    let mut next = *appearance;
    let mut changed = false;

    ui.add_space(4.0);
    // 4-segment style preset selector
    let style_changed = theme::segmented_control(
        ui,
        &mut next.style,
        &[
            (CaptionStyle::Classic, lang.t("Classic", "Классич.")),
            (CaptionStyle::ShortsPop, lang.t("Shorts", "Шортс")),
            (CaptionStyle::KaraokeHighlight, lang.t("Karaoke", "Караоке")),
            (CaptionStyle::BoldBox, lang.t("Box", "Плашка")),
        ],
    );
    changed |= style_changed;

    ui.add_space(4.0);

    // Three tactile scrubbers: Y Position (%), Font Size (%), BG Opacity (%)
    let mut y_pct = next.y_pos_norm * 100.0;
    if theme::tactile_scrubber(
        ui,
        "caption_y_pos",
        lang.t("Y Position", "Позиция Y"),
        &mut y_pct,
        10.0..=95.0,
        85.0,
        0,
        "%",
    )
    .changed
    {
        next.y_pos_norm = (y_pct / 100.0).clamp(0.10, 0.95);
        changed = true;
    }

    let mut scale_pct = next.font_scale * 100.0;
    if theme::tactile_scrubber(
        ui,
        "caption_font_scale",
        lang.t("Font Size", "Размер"),
        &mut scale_pct,
        50.0..=200.0,
        100.0,
        0,
        "%",
    )
    .changed
    {
        next.font_scale = (scale_pct / 100.0).clamp(0.5, 2.0);
        changed = true;
    }

    let mut opacity_pct = next.bg_opacity * 100.0;
    if theme::tactile_scrubber(
        ui,
        "caption_bg_opacity",
        lang.t("BG Opacity", "Фон"),
        &mut opacity_pct,
        0.0..=100.0,
        75.0,
        0,
        "%",
    )
    .changed
    {
        next.bg_opacity = (opacity_pct / 100.0).clamp(0.0, 1.0);
        changed = true;
    }

    ui.add_space(4.0);

    // Accent color swatches + Burn-in toggle
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        for (rgba, name_en, name_ru) in ACCENT_SWATCHES {
            let selected = next.accent_color == rgba;
            let col = Color32::from_rgba_unmultiplied(rgba[0], rgba[1], rgba[2], rgba[3]);
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(15.0, 15.0), egui::Sense::click());
            ui.painter().rect(
                rect,
                CornerRadius::same(2),
                col,
                if selected {
                    Stroke::new(1.5, theme::TEXT_PRIMARY)
                } else {
                    Stroke::new(1.0, theme::BORDER_HAIRLINE)
                },
                egui::StrokeKind::Outside,
            );
            if resp.on_hover_text(lang.t(name_en, name_ru)).clicked() {
                next.accent_color = rgba;
                changed = true;
            }
        }

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let prev_burn = next.burn_in_default;
            ui.checkbox(
                &mut next.burn_in_default,
                RichText::new(lang.t("Burn-in", "Вжигать"))
                    .size(11.0)
                    .color(theme::TEXT_MUTED),
            )
            .on_hover_text(lang.t(
                "Burn subtitles into video by default on export",
                "Вжигать субтитры в видео по умолчанию при экспорте",
            ));
            if next.burn_in_default != prev_burn {
                changed = true;
            }
        });
    });

    if changed {
        actions.push(AppAction::SetCaptionAppearance(next.sanitized()));
    }
}

fn draw_hairline(ui: &mut egui::Ui) {
    ui.add_space(4.0);
    let rect = ui.available_rect_before_wrap();
    let y = rect.top();
    ui.painter().line_segment(
        [egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)],
        Stroke::new(1.0, theme::BORDER_HAIRLINE),
    );
    ui.add_space(4.0);
}

fn write_file_atomically(path: &std::path::Path, content: &str) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("subtitles");
    let tmp_path = parent.join(format!(".{filename}.part.{}", std::process::id()));
    std::fs::write(&tmp_path, content)?;
    #[cfg(unix)]
    let res = std::fs::rename(&tmp_path, path);
    #[cfg(not(unix))]
    let res = {
        let backup_path = parent.join(format!(".{filename}.bak.{}", std::process::id()));
        let had_existing = path.exists();
        if had_existing {
            let _ = std::fs::remove_file(&backup_path);
            if let Err(e) = std::fs::rename(path, &backup_path) {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(e);
            }
        }
        let r = std::fs::rename(&tmp_path, path);
        match r {
            Ok(()) => {
                if had_existing {
                    let _ = std::fs::remove_file(&backup_path);
                }
                Ok(())
            }
            Err(e) => {
                if had_existing {
                    let _ = std::fs::rename(&backup_path, path);
                }
                Err(e)
            }
        }
    };
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    res
}

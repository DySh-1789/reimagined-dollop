use crate::i18n::Language;
use kadr_core::{AspectPreset, ColorPreset, TitlePreset};

/// Parsed quick-jump navigation target from Command Palette queries.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum QuickJumpTarget {
    AbsoluteSecs(f64),
    DeltaFrames(i64),
    DeltaSecs(f64),
}

/// Parses quick-jump queries such as `:12.5` (absolute seconds),
/// `+15f` / `-5f` (frame delta), and `+2s` / `-1.5s` (seconds delta).
pub fn parse_quick_jump(query: &str) -> Option<QuickJumpTarget> {
    let q = query.trim();
    if let Some(rest) = q.strip_prefix(':') {
        let secs: f64 = rest.trim().parse().ok()?;
        if secs.is_finite() && secs >= 0.0 {
            return Some(QuickJumpTarget::AbsoluteSecs(if secs == 0.0 {
                0.0
            } else {
                secs
            }));
        }
        return None;
    }

    if q.starts_with('+') || q.starts_with('-') {
        if let Some(num) = q.strip_suffix('f').or_else(|| q.strip_suffix('F')) {
            let frames: i64 = num.trim().parse().ok()?;
            if frames != i64::MIN {
                return Some(QuickJumpTarget::DeltaFrames(frames));
            }
        }
        if let Some(num) = q.strip_suffix('s').or_else(|| q.strip_suffix('S')) {
            let secs: f64 = num.trim().parse().ok()?;
            if secs.is_finite() {
                return Some(QuickJumpTarget::DeltaSecs(if secs == 0.0 {
                    0.0
                } else {
                    secs
                }));
            }
        }
    }

    None
}

/// Actions triggerable via the Command Palette (`Ctrl+K` / `Ctrl+Shift+P`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PaletteCommand {
    NewProject,
    OpenProject,
    SaveProject,
    ImportMedia,
    ExportMp4,
    OpenAiDialog,
    AutoCutSilence,
    AddCaptionAtPlayhead,
    CycleCaptionStyle,
    ToggleCaptionsVisibility,
    ToggleFollowPlayhead,
    Undo,
    Redo,
    SplitAtPlayhead,
    InsertFreezeFrame,
    DeleteSelected,
    RippleDeleteSelected,
    RemoveAudioOnly,
    DetachAudio,
    ReplaceAudioFromFile,
    CopyClips,
    PasteClips,
    CopyAttributes,
    PasteAttributes,
    CopyYouTubeChapters,
    AddMarker,
    AddTitlePreset(TitlePreset),
    ApplyColorPreset(ColorPreset),
    ApplyAspectPreset(AspectPreset),
    AutoReframeVertical,
    AddVideoTrack,
    AddAudioTrack,
    ToggleScopes,
    ToggleSafeMargins,
    ToggleRuleOfThirds,
    ToggleEffectsBypass,
    ToggleUseProxies,
    ToggleHwDecode,
    ToggleHwProxyEncode,
    TogglePreviewGizmos,
    ResetAudioClipLed,
    ToolSelect,
    ToolRipple,
    ToolRolling,
    ToolSlip,
    ToolSlide,
    WorkspaceEdit,
    WorkspaceColor,
    WorkspaceAudio,
    WorkspaceTitlesAi,
    ToggleLanguage,
}

#[derive(Clone, Debug)]
pub struct PaletteEntry {
    pub cmd: PaletteCommand,
    pub en: String,
    pub ru: String,
    pub shortcut: &'static str,
}

fn static_entry(
    cmd: PaletteCommand,
    en: &'static str,
    ru: &'static str,
    shortcut: &'static str,
) -> PaletteEntry {
    PaletteEntry {
        cmd,
        en: en.to_string(),
        ru: ru.to_string(),
        shortcut,
    }
}

pub fn build_palette_entries() -> Vec<PaletteEntry> {
    let mut entries = vec![
        static_entry(
            PaletteCommand::SplitAtPlayhead,
            "Split Clip at Playhead",
            "Разрезать клип по курсору",
            "S",
        ),
        static_entry(
            PaletteCommand::AutoReframeVertical,
            "Auto-Reframe Selected Clip (Fill 9:16)",
            "Авто-кадрирование клипа (заполнить 9:16)",
            "",
        ),
        static_entry(
            PaletteCommand::InsertFreezeFrame,
            "Insert Freeze Frame (2s)",
            "Вставить стоп-кадр (2с)",
            "",
        ),
        static_entry(
            PaletteCommand::RemoveAudioOnly,
            "Remove Audio Only (Keep Video)",
            "Удалить только звук (оставить видео)",
            "",
        ),
        static_entry(
            PaletteCommand::DetachAudio,
            "Detach Audio from Video (Unlink)",
            "Отделить звук от видео (развязать)",
            "",
        ),
        static_entry(
            PaletteCommand::ReplaceAudioFromFile,
            "Replace Clip Audio from File...",
            "Заменить звук клипа из файла...",
            "",
        ),
        static_entry(
            PaletteCommand::AddTitlePreset(TitlePreset::LowerThird),
            "Add Title: Lower Third",
            "Добавить титр: Нижняя плашка (Lower Third)",
            "",
        ),
        static_entry(
            PaletteCommand::AddTitlePreset(TitlePreset::CenterTitle),
            "Add Title: Center Title",
            "Добавить титр: Заголовок по центру",
            "",
        ),
        static_entry(
            PaletteCommand::AddTitlePreset(TitlePreset::CornerTag),
            "Add Title: Corner Tag",
            "Добавить титр: Угловой тег (Corner Tag)",
            "",
        ),
        static_entry(
            PaletteCommand::AddTitlePreset(TitlePreset::CinematicCredits),
            "Add Title: Cinematic Credits",
            "Добавить титр: Финальные титры (Credits)",
            "",
        ),
        static_entry(
            PaletteCommand::CopyAttributes,
            "Copy Clip Attributes",
            "Копировать атрибуты клипа",
            "Ctrl+Shift+C",
        ),
        static_entry(
            PaletteCommand::PasteAttributes,
            "Paste Clip Attributes",
            "Вставить атрибуты клипа",
            "Ctrl+Shift+V",
        ),
        static_entry(
            PaletteCommand::CopyYouTubeChapters,
            "Copy YouTube Chapters to Clipboard",
            "Скопировать главы YouTube в буфер обмена",
            "",
        ),
        static_entry(
            PaletteCommand::ExportMp4,
            "Export Video / Audio...",
            "Экспорт видео / аудио...",
            "Ctrl+E",
        ),
        static_entry(
            PaletteCommand::OpenAiDialog,
            "AI Studio & Smart Audio Tools...",
            "AI-студия и умные аудиоинструменты...",
            "Ctrl+Shift+A",
        ),
        static_entry(
            PaletteCommand::AutoCutSilence,
            "Auto-Cut Silence (Smart Audio)",
            "Автоудаление тишины (Smart Audio)",
            "",
        ),
        static_entry(
            PaletteCommand::AddCaptionAtPlayhead,
            "Add Subtitle / Caption at Playhead",
            "Добавить субтитр по курсору",
            "",
        ),
        static_entry(
            PaletteCommand::CycleCaptionStyle,
            "Cycle Caption Style (Classic / Shorts Pop / Karaoke / Bold Box)",
            "Переключить стиль субтитров (Classic / Шортс Поп / Караоке / Блок)",
            "",
        ),
        static_entry(
            PaletteCommand::ToggleCaptionsVisibility,
            "Toggle Captions Visibility (Show / Hide)",
            "Показать / скрыть субтитры",
            "",
        ),
        static_entry(
            PaletteCommand::ToggleFollowPlayhead,
            "Toggle Timeline Auto-Scroll (Follow Playhead)",
            "Переключить автоскролл таймлайна за видео",
            "",
        ),
        static_entry(
            PaletteCommand::ToggleScopes,
            "Toggle Video Scopes (Parade / Waveform / Histogram)",
            "Переключить видеоскоупы (Parade / Waveform / Гистограмма)",
            "",
        ),
        static_entry(
            PaletteCommand::ToggleSafeMargins,
            "Toggle Title / Action Safe Margins (80% / 90%)",
            "Переключить безопасные поля (Safe Margins 80% / 90%)",
            "",
        ),
        static_entry(
            PaletteCommand::ToggleRuleOfThirds,
            "Toggle Rule of Thirds Grid (3x3)",
            "Переключить сетку правила третей (3x3)",
            "",
        ),
        static_entry(
            PaletteCommand::ToggleEffectsBypass,
            "Toggle Effects Bypass (Before / After)",
            "Переключить обход эффектов (До / После)",
            "",
        ),
        static_entry(PaletteCommand::Undo, "Undo", "Отменить", "Ctrl+Z"),
        static_entry(PaletteCommand::Redo, "Redo", "Повторить", "Ctrl+Shift+Z"),
        static_entry(
            PaletteCommand::ImportMedia,
            "Import Media...",
            "Импорт медиа...",
            "Ctrl+I",
        ),
        static_entry(
            PaletteCommand::NewProject,
            "New Project",
            "Новый проект",
            "",
        ),
        static_entry(
            PaletteCommand::OpenProject,
            "Open Project...",
            "Открыть проект...",
            "Ctrl+O",
        ),
        static_entry(
            PaletteCommand::SaveProject,
            "Save Project",
            "Сохранить проект",
            "Ctrl+S",
        ),
        static_entry(
            PaletteCommand::DeleteSelected,
            "Delete Selected Clips / Title",
            "Удалить выбранные клипы / титр",
            "Del",
        ),
        static_entry(
            PaletteCommand::RippleDeleteSelected,
            "Ripple Delete Selected",
            "Удалить со сдвигом (Ripple Delete)",
            "Shift+Del",
        ),
        static_entry(
            PaletteCommand::CopyClips,
            "Copy Selected Clips",
            "Копировать выбранные клипы",
            "Ctrl+C",
        ),
        static_entry(
            PaletteCommand::PasteClips,
            "Paste Clips at Playhead",
            "Вставить клипы на курсор",
            "Ctrl+V",
        ),
        static_entry(
            PaletteCommand::AddMarker,
            "Add Marker at Playhead",
            "Добавить маркер на курсор",
            "M",
        ),
        static_entry(
            PaletteCommand::AddVideoTrack,
            "Add Video Track",
            "Добавить видеодорожку",
            "",
        ),
        static_entry(
            PaletteCommand::AddAudioTrack,
            "Add Audio Track",
            "Добавить аудиодорожку",
            "",
        ),
        static_entry(
            PaletteCommand::ToolSelect,
            "Edit Mode: Select / Move",
            "Режим: Выделение / Перемещение",
            "V",
        ),
        static_entry(
            PaletteCommand::ToolRipple,
            "Edit Mode: Ripple Trim",
            "Режим: Обрезка со сдвигом (Ripple)",
            "B",
        ),
        static_entry(
            PaletteCommand::ToolRolling,
            "Edit Mode: Rolling Edit",
            "Режим: Сдвиг стыка (Rolling)",
            "N",
        ),
        static_entry(
            PaletteCommand::ToolSlip,
            "Edit Mode: Slip Clip",
            "Режим: Прокрутка контента (Slip)",
            "Y",
        ),
        static_entry(
            PaletteCommand::ToolSlide,
            "Edit Mode: Slide Clip",
            "Режим: Скольжение клипа (Slide)",
            "U",
        ),
        static_entry(
            PaletteCommand::ToggleUseProxies,
            "Toggle Proxy Playback (Use Proxies)",
            "Переключить прокси (Use Proxies)",
            "",
        ),
        static_entry(
            PaletteCommand::ToggleHwDecode,
            "Toggle Hardware Video Decoding",
            "Переключить аппаратное декодирование",
            "",
        ),
        static_entry(
            PaletteCommand::ToggleHwProxyEncode,
            "Toggle Hardware Proxy Encoding",
            "Переключить аппаратное кодирование прокси",
            "",
        ),
        static_entry(
            PaletteCommand::TogglePreviewGizmos,
            "Toggle On-Screen Transform Gizmos",
            "Переключить гизмо трансформации",
            "",
        ),
        static_entry(
            PaletteCommand::ResetAudioClipLed,
            "Reset Audio Meter Clip / Peak Hold",
            "Сбросить пики / клиппинг VU-метра",
            "",
        ),
        static_entry(
            PaletteCommand::WorkspaceEdit,
            "Workspace: Edit",
            "Раскладка: Монтаж",
            "",
        ),
        static_entry(
            PaletteCommand::WorkspaceColor,
            "Workspace: Color",
            "Раскладка: Цвет",
            "",
        ),
        static_entry(
            PaletteCommand::WorkspaceAudio,
            "Workspace: Audio",
            "Раскладка: Аудио",
            "",
        ),
        static_entry(
            PaletteCommand::WorkspaceTitlesAi,
            "Workspace: Titles & AI",
            "Раскладка: Титры и AI",
            "",
        ),
        static_entry(
            PaletteCommand::ToggleLanguage,
            "Switch Language (EN / RU)",
            "Сменить язык интерфейса (EN / RU)",
            "",
        ),
    ];

    for preset in ColorPreset::ALL {
        let name = preset.name();
        entries.push(PaletteEntry {
            cmd: PaletteCommand::ApplyColorPreset(preset),
            en: format!("Color Preset: {name}"),
            ru: format!("Цветовой пресет: {name}"),
            shortcut: "",
        });
    }

    for preset in AspectPreset::ALL {
        let name = preset.name();
        let (w, h) = preset.dimensions();
        entries.push(PaletteEntry {
            cmd: PaletteCommand::ApplyAspectPreset(preset),
            en: format!("Aspect Ratio: {name} ({w}x{h})"),
            ru: format!("Соотношение сторон: {name} ({w}x{h})"),
            shortcut: "",
        });
    }

    entries
}

pub struct CommandPaletteState {
    pub open: bool,
    pub query: String,
    pub selected_idx: usize,
    pub focus_input: bool,
    pub pending_quick_jump: Option<QuickJumpTarget>,
    entries: Vec<PaletteEntry>,
}

impl Default for CommandPaletteState {
    fn default() -> Self {
        Self {
            open: false,
            query: String::new(),
            selected_idx: 0,
            focus_input: false,
            pending_quick_jump: None,
            entries: build_palette_entries(),
        }
    }
}

impl CommandPaletteState {
    pub fn toggle(&mut self) {
        self.open = !self.open;
        if self.open {
            self.query.clear();
            self.selected_idx = 0;
            self.focus_input = true;
        }
    }

    pub fn open_fresh(&mut self) {
        self.open = true;
        self.query.clear();
        self.selected_idx = 0;
        self.focus_input = true;
    }

    pub fn filtered_entries(&self) -> Vec<&PaletteEntry> {
        let q = self.query.trim().to_lowercase();
        if q.is_empty() {
            return self.entries.iter().collect();
        }
        self.entries
            .iter()
            .filter(|e| {
                e.en.to_lowercase().contains(&q)
                    || e.ru.to_lowercase().contains(&q)
                    || e.shortcut.to_lowercase().contains(&q)
            })
            .collect()
    }

    /// Renders the modal Command Palette (`Ctrl+K`) and returns a chosen command if executed.
    pub fn show(&mut self, ctx: &egui::Context, lang: Language) -> Option<PaletteCommand> {
        if !self.open {
            return None;
        }
        let mut chosen: Option<PaletteCommand> = None;
        let mut close = false;

        let filtered_cmds: Vec<(PaletteCommand, String, &'static str)> = self
            .filtered_entries()
            .into_iter()
            .map(|e| (e.cmd, lang.t_str(&e.en, &e.ru).to_string(), e.shortcut))
            .collect();

        if filtered_cmds.is_empty() {
            self.selected_idx = 0;
        } else if self.selected_idx >= filtered_cmds.len() {
            self.selected_idx = filtered_cmds.len() - 1;
        }

        let quick_jump = parse_quick_jump(&self.query);
        let mut nav_changed = false;
        // Consume navigation keys before drawing TextEdit so focus/cursor never conflicts
        ctx.input_mut(|i| {
            if i.consume_key(egui::Modifiers::NONE, egui::Key::Escape) {
                close = true;
            } else if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown)
                && !filtered_cmds.is_empty()
            {
                self.selected_idx = (self.selected_idx + 1) % filtered_cmds.len();
                nav_changed = true;
            } else if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp)
                && !filtered_cmds.is_empty()
            {
                self.selected_idx = if self.selected_idx == 0 {
                    filtered_cmds.len() - 1
                } else {
                    self.selected_idx - 1
                };
                nav_changed = true;
            } else if i.consume_key(egui::Modifiers::NONE, egui::Key::Enter) {
                if let Some(target) = quick_jump {
                    self.pending_quick_jump = Some(target);
                    close = true;
                } else if let Some((cmd, _, _)) = filtered_cmds.get(self.selected_idx) {
                    chosen = Some(*cmd);
                    close = true;
                }
            }
        });

        egui::Window::new(lang.t("Command Palette", "Палитра команд"))
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .anchor(egui::Align2::CENTER_TOP, [0.0, 56.0])
            .show(ctx, |ui| {
                ui.set_width(480.0);
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.query)
                        .desired_width(f32::INFINITY)
                        .hint_text(lang.t(
                            "Type a command... (Enter to run, Esc to close)",
                            "Введите команду... (Enter — запуск, Esc — закрыть)",
                        )),
                );
                if self.focus_input {
                    resp.request_focus();
                    self.focus_input = false;
                }
                if resp.changed() {
                    self.selected_idx = 0;
                }
                ui.separator();
                egui::ScrollArea::vertical()
                    .max_height(340.0)
                    .show(ui, |ui| {
                        if let Some(target) = quick_jump {
                            let label = match target {
                                QuickJumpTarget::AbsoluteSecs(s) => {
                                    format!("{} {s:.2}s", lang.t("Jump to", "Перейти к"))
                                }
                                QuickJumpTarget::DeltaFrames(f) => {
                                    format!("{} {f:+}f", lang.t("Jump", "Сдвиг"))
                                }
                                QuickJumpTarget::DeltaSecs(s) => {
                                    format!("{} {s:+.2}s", lang.t("Jump", "Сдвиг"))
                                }
                            };
                            if ui.selectable_label(true, label).clicked() {
                                self.pending_quick_jump = Some(target);
                                close = true;
                            }
                            ui.separator();
                        }
                        if filtered_cmds.is_empty() && quick_jump.is_none() {
                            ui.weak(lang.t("No matching commands", "Команды не найдены"));
                        } else {
                            for (idx, (cmd, label, shortcut)) in filtered_cmds.iter().enumerate() {
                                let selected = idx == self.selected_idx;
                                let row = ui.horizontal(|ui| {
                                    let btn = ui.selectable_label(selected, label);
                                    if !shortcut.is_empty() {
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.weak(*shortcut);
                                            },
                                        );
                                    }
                                    btn
                                });
                                if selected && nav_changed {
                                    row.inner.scroll_to_me(Some(egui::Align::Center));
                                }
                                if row.inner.clicked() {
                                    chosen = Some(*cmd);
                                    close = true;
                                }
                            }
                        }
                    });
            });

        if close {
            self.open = false;
        }
        chosen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_palette_has_at_least_25_actions_and_filters() {
        let mut pal = CommandPaletteState::default();
        assert!(pal.filtered_entries().len() >= 25);

        pal.query = "freeze".into();
        assert!(
            pal.filtered_entries()
                .iter()
                .any(|e| e.cmd == PaletteCommand::InsertFreezeFrame)
        );

        pal.query = "титр".into();
        assert!(
            pal.filtered_entries()
                .iter()
                .any(|e| e.cmd == PaletteCommand::AddTitlePreset(TitlePreset::LowerThird))
        );

        pal.query = "vertical".into();
        assert!(
            pal.filtered_entries()
                .iter()
                .any(|e| e.cmd == PaletteCommand::ApplyAspectPreset(AspectPreset::VerticalShorts))
        );

        pal.query = "reframe".into();
        assert!(
            pal.filtered_entries()
                .iter()
                .any(|e| e.cmd == PaletteCommand::AutoReframeVertical)
        );
    }

    #[test]
    fn parses_quick_jump_targets() {
        assert_eq!(
            parse_quick_jump(":12.5"),
            Some(QuickJumpTarget::AbsoluteSecs(12.5))
        );
        assert_eq!(
            parse_quick_jump(" : 0 "),
            Some(QuickJumpTarget::AbsoluteSecs(0.0))
        );
        assert_eq!(parse_quick_jump(":-1"), None);
        assert_eq!(parse_quick_jump(":NaN"), None);

        assert_eq!(
            parse_quick_jump("+15f"),
            Some(QuickJumpTarget::DeltaFrames(15))
        );
        assert_eq!(
            parse_quick_jump("-5f"),
            Some(QuickJumpTarget::DeltaFrames(-5))
        );
        assert_eq!(
            parse_quick_jump("+15F"),
            Some(QuickJumpTarget::DeltaFrames(15))
        );
        assert_eq!(parse_quick_jump("15f"), None);

        assert_eq!(
            parse_quick_jump("+2s"),
            Some(QuickJumpTarget::DeltaSecs(2.0))
        );
        assert_eq!(
            parse_quick_jump("-1.5s"),
            Some(QuickJumpTarget::DeltaSecs(-1.5))
        );
        assert_eq!(parse_quick_jump("+infs"), None);
        assert_eq!(parse_quick_jump("2s"), None);
        assert_eq!(parse_quick_jump("split"), None);
    }
}

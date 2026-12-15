use crate::i18n::Language;

/// High-level workspace layout presets (`Edit`, `Color`, `Audio`, `Export`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum WorkspacePreset {
    #[default]
    Edit,
    Color,
    Audio,
    Export,
}

impl WorkspacePreset {
    pub const ALL: [Self; 4] = [Self::Edit, Self::Color, Self::Audio, Self::Export];

    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Edit => "edit",
            Self::Color => "color",
            Self::Audio => "audio",
            Self::Export => "export",
        }
    }

    pub fn from_key(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "edit" => Some(Self::Edit),
            "color" => Some(Self::Color),
            "audio" => Some(Self::Audio),
            "export" => Some(Self::Export),
            _ => None,
        }
    }

    pub const fn label(self, lang: Language) -> &'static str {
        match self {
            Self::Edit => lang.t("Edit", "Монтаж"),
            Self::Color => lang.t("Color", "Цвет"),
            Self::Audio => lang.t("Audio", "Аудио"),
            Self::Export => lang.t("Export", "Экспорт"),
        }
    }

    pub const fn show_media_pool(self) -> bool {
        matches!(self, Self::Edit | Self::Export)
    }

    pub const fn show_inspector(self) -> bool {
        matches!(self, Self::Edit | Self::Color | Self::Audio)
    }

    pub const fn show_vu_meter(self) -> bool {
        matches!(self, Self::Edit | Self::Audio)
    }

    pub const fn wide_vu_meter(self) -> bool {
        matches!(self, Self::Audio)
    }
}

/// Actions triggerable via the Command Palette (`Ctrl+Shift+P`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PaletteCommand {
    NewProject,
    OpenProject,
    SaveProject,
    ImportMedia,
    ExportMp4,
    OpenAiDialog,
    Undo,
    Redo,
    SplitAtPlayhead,
    DeleteSelected,
    RippleDeleteSelected,
    CopyClips,
    PasteClips,
    AddMarker,
    AddVideoTrack,
    AddAudioTrack,
    ToggleUseProxies,
    ToggleHwDecode,
    ToggleHwProxyEncode,
    ToggleSafeMargins,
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
    WorkspaceExport,
    ToggleLanguage,
}

#[derive(Copy, Clone, Debug)]
pub struct PaletteEntry {
    pub cmd: PaletteCommand,
    pub en: &'static str,
    pub ru: &'static str,
    pub shortcut: &'static str,
}

pub const PALETTE_ENTRIES: &[PaletteEntry] = &[
    PaletteEntry {
        cmd: PaletteCommand::ImportMedia,
        en: "Import Media...",
        ru: "Импорт медиа...",
        shortcut: "Ctrl+I",
    },
    PaletteEntry {
        cmd: PaletteCommand::ExportMp4,
        en: "Export Video (MP4)...",
        ru: "Экспорт видео (MP4)...",
        shortcut: "Ctrl+E",
    },
    PaletteEntry {
        cmd: PaletteCommand::OpenAiDialog,
        en: "AI Studio & Captions...",
        ru: "AI-модели и субтитры...",
        shortcut: "",
    },
    PaletteEntry {
        cmd: PaletteCommand::NewProject,
        en: "New Project",
        ru: "Новый проект",
        shortcut: "",
    },
    PaletteEntry {
        cmd: PaletteCommand::OpenProject,
        en: "Open Project...",
        ru: "Открыть проект...",
        shortcut: "Ctrl+O",
    },
    PaletteEntry {
        cmd: PaletteCommand::SaveProject,
        en: "Save Project",
        ru: "Сохранить проект",
        shortcut: "Ctrl+S",
    },
    PaletteEntry {
        cmd: PaletteCommand::Undo,
        en: "Undo",
        ru: "Отменить",
        shortcut: "Ctrl+Z",
    },
    PaletteEntry {
        cmd: PaletteCommand::Redo,
        en: "Redo",
        ru: "Повторить",
        shortcut: "Ctrl+Shift+Z",
    },
    PaletteEntry {
        cmd: PaletteCommand::SplitAtPlayhead,
        en: "Split Clip at Playhead",
        ru: "Разрезать клип по курсору",
        shortcut: "S / Ctrl+K",
    },
    PaletteEntry {
        cmd: PaletteCommand::DeleteSelected,
        en: "Delete Selected Clips",
        ru: "Удалить выбранные клипы",
        shortcut: "Del",
    },
    PaletteEntry {
        cmd: PaletteCommand::RippleDeleteSelected,
        en: "Ripple Delete Selected",
        ru: "Удалить со сдвигом (Ripple Delete)",
        shortcut: "Shift+Del",
    },
    PaletteEntry {
        cmd: PaletteCommand::CopyClips,
        en: "Copy Selected Clips",
        ru: "Копировать выбранные клипы",
        shortcut: "Ctrl+C",
    },
    PaletteEntry {
        cmd: PaletteCommand::PasteClips,
        en: "Paste Clips at Playhead",
        ru: "Вставить клипы на курсор",
        shortcut: "Ctrl+V",
    },
    PaletteEntry {
        cmd: PaletteCommand::AddMarker,
        en: "Add Marker at Playhead",
        ru: "Добавить маркер на курсор",
        shortcut: "M",
    },
    PaletteEntry {
        cmd: PaletteCommand::AddVideoTrack,
        en: "Add Video Track",
        ru: "Добавить видеодорожку",
        shortcut: "",
    },
    PaletteEntry {
        cmd: PaletteCommand::AddAudioTrack,
        en: "Add Audio Track",
        ru: "Добавить аудиодорожку",
        shortcut: "",
    },
    PaletteEntry {
        cmd: PaletteCommand::ToolSelect,
        en: "Edit Mode: Select / Move",
        ru: "Режим: Выделение / Перемещение",
        shortcut: "V",
    },
    PaletteEntry {
        cmd: PaletteCommand::ToolRipple,
        en: "Edit Mode: Ripple Trim",
        ru: "Режим: Обрезка со сдвигом (Ripple)",
        shortcut: "B",
    },
    PaletteEntry {
        cmd: PaletteCommand::ToolRolling,
        en: "Edit Mode: Rolling Edit",
        ru: "Режим: Сдвиг стыка (Rolling)",
        shortcut: "N",
    },
    PaletteEntry {
        cmd: PaletteCommand::ToolSlip,
        en: "Edit Mode: Slip Clip",
        ru: "Режим: Прокрутка контента (Slip)",
        shortcut: "Y",
    },
    PaletteEntry {
        cmd: PaletteCommand::ToolSlide,
        en: "Edit Mode: Slide Clip",
        ru: "Режим: Скольжение клипа (Slide)",
        shortcut: "U",
    },
    PaletteEntry {
        cmd: PaletteCommand::ToggleUseProxies,
        en: "Toggle Proxy Playback (Use Proxies)",
        ru: "Переключить прокси (Use Proxies)",
        shortcut: "",
    },
    PaletteEntry {
        cmd: PaletteCommand::ToggleHwDecode,
        en: "Toggle Hardware Video Decoding",
        ru: "Переключить аппаратное декодирование",
        shortcut: "",
    },
    PaletteEntry {
        cmd: PaletteCommand::ToggleHwProxyEncode,
        en: "Toggle Hardware Proxy Encoding",
        ru: "Переключить аппаратное кодирование прокси",
        shortcut: "",
    },
    PaletteEntry {
        cmd: PaletteCommand::ToggleSafeMargins,
        en: "Toggle Title / Action Safe Margins",
        ru: "Переключить безопасные поля (Safe Margins)",
        shortcut: "",
    },
    PaletteEntry {
        cmd: PaletteCommand::TogglePreviewGizmos,
        en: "Toggle On-Screen Transform Gizmos",
        ru: "Переключить гизмо трансформации",
        shortcut: "",
    },
    PaletteEntry {
        cmd: PaletteCommand::ResetAudioClipLed,
        en: "Reset Audio Meter Clip / Peak Hold",
        ru: "Сбросить пики / клиппинг VU-метра",
        shortcut: "",
    },
    PaletteEntry {
        cmd: PaletteCommand::WorkspaceEdit,
        en: "Workspace: Edit",
        ru: "Раскладка: Монтаж",
        shortcut: "",
    },
    PaletteEntry {
        cmd: PaletteCommand::WorkspaceColor,
        en: "Workspace: Color",
        ru: "Раскладка: Цвет",
        shortcut: "",
    },
    PaletteEntry {
        cmd: PaletteCommand::WorkspaceAudio,
        en: "Workspace: Audio",
        ru: "Раскладка: Аудио",
        shortcut: "",
    },
    PaletteEntry {
        cmd: PaletteCommand::WorkspaceExport,
        en: "Workspace: Export",
        ru: "Раскладка: Экспорт",
        shortcut: "",
    },
    PaletteEntry {
        cmd: PaletteCommand::ToggleLanguage,
        en: "Switch Language (EN / RU)",
        ru: "Сменить язык интерфейса (EN / RU)",
        shortcut: "",
    },
];

#[derive(Default)]
pub struct CommandPaletteState {
    pub open: bool,
    pub query: String,
    pub selected_idx: usize,
    pub focus_input: bool,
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

    pub fn filtered_entries(&self) -> Vec<&'static PaletteEntry> {
        let q = self.query.trim().to_lowercase();
        if q.is_empty() {
            return PALETTE_ENTRIES.iter().collect();
        }
        PALETTE_ENTRIES
            .iter()
            .filter(|e| {
                e.en.to_lowercase().contains(&q)
                    || e.ru.to_lowercase().contains(&q)
                    || e.shortcut.to_lowercase().contains(&q)
            })
            .collect()
    }

    /// Renders the modal Command Palette (`Ctrl+Shift+P`) and returns a chosen command if executed.
    pub fn show(&mut self, ctx: &egui::Context, lang: Language) -> Option<PaletteCommand> {
        if !self.open {
            return None;
        }
        let mut chosen: Option<PaletteCommand> = None;
        let mut close = false;

        let filtered = self.filtered_entries();
        if !filtered.is_empty() && self.selected_idx >= filtered.len() {
            self.selected_idx = filtered.len() - 1;
        }

        // Keyboard navigation before drawing the text edit
        ctx.input(|i| {
            if i.key_pressed(egui::Key::Escape) {
                close = true;
            } else if i.key_pressed(egui::Key::ArrowDown) && !filtered.is_empty() {
                self.selected_idx = (self.selected_idx + 1) % filtered.len();
            } else if i.key_pressed(egui::Key::ArrowUp) && !filtered.is_empty() {
                self.selected_idx = if self.selected_idx == 0 {
                    filtered.len() - 1
                } else {
                    self.selected_idx - 1
                };
            } else if i.key_pressed(egui::Key::Enter)
                && let Some(entry) = filtered.get(self.selected_idx)
            {
                chosen = Some(entry.cmd);
                close = true;
            }
        });

        egui::Window::new(lang.t("Command Palette", "Палитра команд"))
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .anchor(egui::Align2::CENTER_TOP, [0.0, 56.0])
            .show(ctx, |ui| {
                ui.set_width(460.0);
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.query)
                        .desired_width(f32::INFINITY)
                        .hint_text(lang.t(
                            "Type a command... (Esc to close)",
                            "Введите команду... (Esc — закрыть)",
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
                    .max_height(320.0)
                    .show(ui, |ui| {
                        if filtered.is_empty() {
                            ui.weak(lang.t("No matching commands", "Команды не найдены"));
                        } else {
                            for (idx, entry) in filtered.iter().enumerate() {
                                let label = lang.t(entry.en, entry.ru);
                                let selected = idx == self.selected_idx;
                                let row = ui.horizontal(|ui| {
                                    let btn = ui.selectable_label(selected, label);
                                    if !entry.shortcut.is_empty() {
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.weak(entry.shortcut);
                                            },
                                        );
                                    }
                                    btn
                                });
                                if row.inner.clicked() {
                                    chosen = Some(entry.cmd);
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
    fn workspace_preset_roundtrip_and_visibility() {
        for p in WorkspacePreset::ALL {
            assert_eq!(WorkspacePreset::from_key(p.as_key()), Some(p));
        }
        assert!(WorkspacePreset::Edit.show_media_pool());
        assert!(!WorkspacePreset::Color.show_media_pool());
        assert!(WorkspacePreset::Audio.wide_vu_meter());
    }

    #[test]
    fn command_palette_filters_en_and_ru() {
        let mut pal = CommandPaletteState {
            query: "ripple".into(),
            ..Default::default()
        };
        let res = pal.filtered_entries();
        assert!(
            res.iter()
                .any(|e| e.cmd == PaletteCommand::RippleDeleteSelected)
        );

        pal.query = "маркер".into();
        let res_ru = pal.filtered_entries();
        assert!(res_ru.iter().any(|e| e.cmd == PaletteCommand::AddMarker));
    }
}

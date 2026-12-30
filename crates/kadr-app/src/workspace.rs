use crate::i18n::Language;

/// High-level workspace layout presets (`Edit`, `Color`, `Audio`, `Titles & AI`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum WorkspacePreset {
    #[default]
    Edit,
    Color,
    Audio,
    TitlesAi,
}

impl WorkspacePreset {
    pub const ALL: [Self; 4] = [Self::Edit, Self::Color, Self::Audio, Self::TitlesAi];

    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Edit => "edit",
            Self::Color => "color",
            Self::Audio => "audio",
            Self::TitlesAi => "titles_ai",
        }
    }

    pub fn from_key(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "edit" => Some(Self::Edit),
            "color" => Some(Self::Color),
            "audio" => Some(Self::Audio),
            "titles_ai" | "titles" | "ai" => Some(Self::TitlesAi),
            "export" => Some(Self::Edit),
            _ => None,
        }
    }

    pub const fn label(self, lang: Language) -> &'static str {
        match self {
            Self::Edit => lang.t("Cut", "Монтаж"),
            Self::Color => lang.t("Color", "Цвет"),
            Self::Audio => lang.t("Audio", "Звук"),
            Self::TitlesAi => lang.t("Subtitles & AI", "Субтитры и AI"),
        }
    }

    pub const fn rail_label(self, lang: Language) -> &'static str {
        match self {
            Self::Edit => lang.t("Cut", "Монтаж"),
            Self::Color => lang.t("Color", "Цвет"),
            Self::Audio => lang.t("Audio", "Звук"),
            Self::TitlesAi => lang.t("CC / AI", "CC / AI"),
        }
    }

    pub const fn show_media_pool(self) -> bool {
        matches!(self, Self::Edit)
    }

    pub const fn show_inspector(self) -> bool {
        matches!(
            self,
            Self::Edit | Self::Color | Self::Audio | Self::TitlesAi
        )
    }

    pub const fn show_vu_meter(self) -> bool {
        matches!(self, Self::Audio)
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
        assert!(!WorkspacePreset::TitlesAi.show_media_pool());
        assert!(WorkspacePreset::Audio.show_vu_meter());
        assert!(!WorkspacePreset::Edit.show_vu_meter());
        assert!(WorkspacePreset::TitlesAi.show_inspector());
    }
}

use egui::{Key, Modifiers};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ShortcutAction {
    TogglePlay,
    ShuttleBack,
    ShuttlePause,
    ShuttleForward,
    StepPrevFrame,
    StepNextFrame,
    SplitAtPlayhead,
    DeleteSelected,
    RippleDeleteSelected,
    Copy,
    Paste,
    CopyAttributes,
    PasteAttributes,
    AddMarker,
    CommandPalette,
    ToolSelect,
    ToolRipple,
    ToolRolling,
    ToolSlip,
    ToolSlide,
    Undo,
    Redo,
    Save,
    Open,
    Export,
    Import,
}

pub fn poll_shortcuts(ctx: &egui::Context) -> Option<ShortcutAction> {
    // Allow Ctrl+K and Ctrl+Shift+P even when another widget has focus
    let palette_pressed = ctx.input(|i| {
        (i.modifiers.command && !i.modifiers.shift && !i.modifiers.alt && i.key_pressed(Key::K))
            || (i.modifiers.command
                && i.modifiers.shift
                && !i.modifiers.alt
                && i.key_pressed(Key::P))
    });
    if palette_pressed {
        return Some(ShortcutAction::CommandPalette);
    }
    if ctx.egui_wants_keyboard_input() {
        return None;
    }
    ctx.input(|i| {
        let m: Modifiers = i.modifiers;
        let cmd = m.command;
        if cmd && m.shift && !m.alt {
            if i.key_pressed(Key::Z) {
                return Some(ShortcutAction::Redo);
            }
            if i.key_pressed(Key::C) {
                return Some(ShortcutAction::CopyAttributes);
            }
            if i.key_pressed(Key::V) {
                return Some(ShortcutAction::PasteAttributes);
            }
        }
        if cmd && !m.shift && !m.alt {
            if i.key_pressed(Key::Z) {
                return Some(ShortcutAction::Undo);
            }
            if i.key_pressed(Key::Y) {
                return Some(ShortcutAction::Redo);
            }
            if i.key_pressed(Key::S) {
                return Some(ShortcutAction::Save);
            }
            if i.key_pressed(Key::O) {
                return Some(ShortcutAction::Open);
            }
            if i.key_pressed(Key::E) {
                return Some(ShortcutAction::Export);
            }
            if i.key_pressed(Key::I) {
                return Some(ShortcutAction::Import);
            }
            if i.key_pressed(Key::C) {
                return Some(ShortcutAction::Copy);
            }
            if i.key_pressed(Key::V) {
                return Some(ShortcutAction::Paste);
            }
        }
        if !cmd
            && !m.ctrl
            && !m.alt
            && m.shift
            && (i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace))
        {
            return Some(ShortcutAction::RippleDeleteSelected);
        }
        if !cmd && !m.ctrl && !m.alt && !m.shift {
            if i.key_pressed(Key::Space) {
                return Some(ShortcutAction::TogglePlay);
            }
            if i.key_pressed(Key::J) {
                return Some(ShortcutAction::ShuttleBack);
            }
            if i.key_pressed(Key::K) {
                return Some(ShortcutAction::ShuttlePause);
            }
            if i.key_pressed(Key::L) {
                return Some(ShortcutAction::ShuttleForward);
            }
            if i.key_pressed(Key::ArrowLeft) {
                return Some(ShortcutAction::StepPrevFrame);
            }
            if i.key_pressed(Key::ArrowRight) {
                return Some(ShortcutAction::StepNextFrame);
            }
            if i.key_pressed(Key::S) {
                return Some(ShortcutAction::SplitAtPlayhead);
            }
            if i.key_pressed(Key::M) {
                return Some(ShortcutAction::AddMarker);
            }
            if i.key_pressed(Key::V) {
                return Some(ShortcutAction::ToolSelect);
            }
            if i.key_pressed(Key::B) {
                return Some(ShortcutAction::ToolRipple);
            }
            if i.key_pressed(Key::N) {
                return Some(ShortcutAction::ToolRolling);
            }
            if i.key_pressed(Key::Y) {
                return Some(ShortcutAction::ToolSlip);
            }
            if i.key_pressed(Key::U) {
                return Some(ShortcutAction::ToolSlide);
            }
            if i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace) {
                return Some(ShortcutAction::DeleteSelected);
            }
        }
        None
    })
}

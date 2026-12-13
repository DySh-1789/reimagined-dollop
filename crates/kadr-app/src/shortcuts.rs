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
    Undo,
    Redo,
    Save,
    Open,
    Export,
    Import,
}

pub fn poll_shortcuts(ctx: &egui::Context) -> Option<ShortcutAction> {
    if ctx.egui_wants_keyboard_input() {
        return None;
    }
    ctx.input(|i| {
        let m: Modifiers = i.modifiers;
        let cmd = m.command;
        if cmd && m.shift && i.key_pressed(Key::Z) {
            return Some(ShortcutAction::Redo);
        }
        if cmd && i.key_pressed(Key::Z) {
            return Some(ShortcutAction::Undo);
        }
        if cmd && i.key_pressed(Key::Y) {
            return Some(ShortcutAction::Redo);
        }
        if cmd && i.key_pressed(Key::S) {
            return Some(ShortcutAction::Save);
        }
        if cmd && i.key_pressed(Key::O) {
            return Some(ShortcutAction::Open);
        }
        if cmd && i.key_pressed(Key::E) {
            return Some(ShortcutAction::Export);
        }
        if cmd && i.key_pressed(Key::I) {
            return Some(ShortcutAction::Import);
        }
        if cmd && i.key_pressed(Key::K) {
            return Some(ShortcutAction::SplitAtPlayhead);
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
            if i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace) {
                return Some(ShortcutAction::DeleteSelected);
            }
        }
        None
    })
}

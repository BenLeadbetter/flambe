//! Keys to actions. The whole of the TUI's input handling, and a pure function.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use flambe_app::Action;

/// The action a keypress means, if any.
///
/// Only presses count. With the kitty keyboard protocol a terminal also
/// reports releases, and a release of `space` must not freeze what its press
/// started.
pub fn action_for(key: KeyEvent) -> Option<Action> {
    if key.kind != KeyEventKind::Press {
        return None;
    }
    match key.code {
        KeyCode::Char(' ') => Some(Action::ToggleRecording),
        KeyCode::Char('q') => Some(Action::Quit),
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => Some(Action::Quit),
        _ => None,
    }
}

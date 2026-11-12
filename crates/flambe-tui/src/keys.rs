//! Keys to intents. The whole of the TUI's input handling, and a pure function.
//!
//! A key produces an [`Intent`], never an arbitrary `Action`, so a keypress can
//! do nothing a remote client cannot. A new binding is a new intent.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use flambe_app::Intent;

/// The intent a keypress means, if any.
///
/// `columns` is how wide the thread lanes were last drawn. A cursor key moves
/// by one of those columns, and the reducer needs the width to know how much
/// time that is.
///
/// Only presses count. With the kitty keyboard protocol a terminal also
/// reports releases, and a release of `space` must not freeze what its press
/// started. Repeats do count, so holding an arrow key keeps moving.
pub fn action_for(key: KeyEvent, columns: u16) -> Option<Intent> {
    if key.kind == KeyEventKind::Release {
        return None;
    }
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let cursor = |by, extend| {
        Some(Intent::MoveCursor {
            by,
            columns,
            extend,
        })
    };
    match key.code {
        KeyCode::Char(' ') if key.kind == KeyEventKind::Press => Some(Intent::ToggleRecording),
        KeyCode::Char('q') => Some(Intent::Quit),
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => Some(Intent::Quit),
        KeyCode::Left => cursor(-1, shift),
        KeyCode::Right => cursor(1, shift),
        // NOTE: not every terminal reports shift on an arrow key, so the
        // vi keys are there too, with capitals for extending.
        KeyCode::Char('h') => cursor(-1, false),
        KeyCode::Char('l') => cursor(1, false),
        KeyCode::Char('H') => cursor(-1, true),
        KeyCode::Char('L') => cursor(1, true),
        KeyCode::Esc => Some(Intent::ClearSelection),
        _ => None,
    }
}

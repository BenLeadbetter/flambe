//! The key bar, and the global commands it lists: record or freeze, and quit.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use flambe_app::{Intent, Model};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use crate::component::Component;

pub struct KeyBar;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Props {
    pub recording: bool,
    /// A frozen capture is on screen and nothing is recording, so the lanes'
    /// cursor keys do something.
    pub frozen: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyBarAction {
    ToggleRecording,
    Quit,
}

impl From<KeyBarAction> for Intent {
    fn from(action: KeyBarAction) -> Intent {
        match action {
            KeyBarAction::ToggleRecording => Intent::ToggleRecording,
            KeyBarAction::Quit => Intent::Quit,
        }
    }
}

impl Component for KeyBar {
    type Props = Props;
    type Action = KeyBarAction;
    type View = ();

    fn props(model: &Model) -> Props {
        let recording = model.phase.is_recording();
        Props {
            recording,
            frozen: !recording && model.capture.as_ref().is_some_and(|c| c.is_frozen()),
        }
    }

    /// Only a press of `space` counts. With the kitty keyboard protocol a
    /// terminal also reports releases and repeats, and neither may freeze what
    /// the press started.
    fn on_key(_: &Props, _: &(), key: KeyEvent) -> Option<KeyBarAction> {
        match key.code {
            KeyCode::Char(' ') if key.kind == KeyEventKind::Press => {
                Some(KeyBarAction::ToggleRecording)
            }
            KeyCode::Char('q') => Some(KeyBarAction::Quit),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                Some(KeyBarAction::Quit)
            }
            _ => None,
        }
    }

    fn render(props: &Props, _: &mut (), frame: &mut Frame, area: Rect) {
        frame.render_widget(Paragraph::new(line(props)).dim(), area);
    }
}

pub fn line(props: &Props) -> Line<'static> {
    let space = if props.recording {
        "[space] freeze"
    } else {
        "[space] record"
    };
    if props.frozen {
        Line::from(format!(
            "{space}  [←→] move  [shift ←→] select  [esc] whole capture  [q] quit"
        ))
    } else {
        Line::from(format!("{space}  [q] quit"))
    }
}

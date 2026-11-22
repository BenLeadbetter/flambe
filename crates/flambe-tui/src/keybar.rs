//! The key bar, and the global commands it lists: record or freeze, move the
//! focus between the panes (`T`, `B` and `C`), and quit. It lists the keys of the pane with the
//! focus.

use crossterm::event::KeyCode;
use flambe_app::Pane;

use crate::component::Component;

pub struct KeyBar;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Props {
    pub attached: bool,
    /// Keys are going into the symbol browser's filter.
    pub editing: bool,
    pub recording: bool,
    /// A frozen capture with calls is on screen and nothing is recording, so
    /// the timeline's keys select calls.
    pub frozen: bool,
    pub focus: Pane,
    /// A call is selected, so the call-stack tab has frames to move between.
    pub selected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyBarAction {
    ToggleRecording,
    Focus(Pane),
    Quit,
}

impl From<KeyBarAction> for flambe_app::Intent {
    fn from(action: KeyBarAction) -> flambe_app::Intent {
        match action {
            KeyBarAction::ToggleRecording => flambe_app::Intent::ToggleRecording,
            KeyBarAction::Focus(pane) => flambe_app::Intent::Focus { pane },
            KeyBarAction::Quit => flambe_app::Intent::Quit,
        }
    }
}

impl Component for KeyBar {
    type Props = Props;
    type Action = KeyBarAction;
    type View = ();
    type Key = ();

    fn props(model: &flambe_app::Model) -> Props {
        let recording = model.phase.is_recording();
        Props {
            attached: model.target.is_some(),
            editing: model.browser.editing,
            recording,
            frozen: !recording
                && model
                    .capture
                    .as_ref()
                    .is_some_and(|c| c.is_frozen() && !c.calls().is_empty()),
            focus: model.focus,
            selected: model.call_stack.is_some(),
        }
    }

    /// Only a press of `space` counts. With the kitty keyboard protocol a
    /// terminal also reports releases and repeats, and neither may freeze what
    /// the press started.
    fn key(_: &Self::Props) {}

    fn on_key(_: &Props, _: &(), key: crossterm::event::KeyEvent) -> Option<KeyBarAction> {
        match key.code {
            KeyCode::Char(' ') if key.kind == crossterm::event::KeyEventKind::Press => {
                Some(KeyBarAction::ToggleRecording)
            }
            // TODO: make the key bindings configurable (issue #23).
            KeyCode::Char('T') => Some(KeyBarAction::Focus(Pane::Timeline)),
            KeyCode::Char('B') => Some(KeyBarAction::Focus(Pane::Browser)),
            KeyCode::Char('C') => Some(KeyBarAction::Focus(Pane::CallStack)),
            KeyCode::Char('q') => Some(KeyBarAction::Quit),
            KeyCode::Char('c')
                if key
                    .modifiers
                    .contains(crossterm::event::KeyModifiers::CONTROL) =>
            {
                Some(KeyBarAction::Quit)
            }
            _ => None,
        }
    }

    fn render(props: &Props, _: &mut (), frame: &mut ratatui::Frame, area: ratatui::layout::Rect) {
        use ratatui::style::Stylize;

        frame.render_widget(ratatui::widgets::Paragraph::new(line(props)).dim(), area);
    }
}

pub fn line(props: &Props) -> ratatui::text::Line<'static> {
    if props.editing {
        return ratatui::text::Line::from(
            "typing a filter  [enter] done  [↑↓] select  [ctrl-c] quit",
        );
    }
    let mut keys = vec![if props.recording {
        "[space] freeze"
    } else {
        "[space] record"
    }];
    match props.focus {
        Pane::Browser => {
            if props.attached {
                keys.extend([
                    "[/] filter",
                    "[I] instrumented",
                    "[jk] function",
                    "[JK] range",
                    "[i] instrument",
                ]);
            }
            keys.extend(["[T] timeline", "[C] call stack"]);
        }
        Pane::CallStack => {
            if props.selected {
                keys.extend([
                    "[jk] frame",
                    "[JK] range",
                    "[{}] stack",
                    "[i] instrument",
                    "[I] whole stack",
                ]);
            }
            keys.extend(["[T] timeline", "[B] symbols"]);
        }
        Pane::Timeline => {
            if props.frozen {
                keys.extend([
                    "[hjkl] call",
                    "[+-] zoom",
                    "[z] fit",
                    "[0] all",
                    "[HL] scroll",
                    "[esc] none",
                ]);
            } else if props.recording {
                keys.extend(["[+-] zoom", "[HL] scroll", "[G] follow"]);
            }
            keys.extend(["[B] symbols", "[C] call stack"]);
        }
    }
    keys.push("[q] quit");
    ratatui::text::Line::from(keys.join("  "))
}

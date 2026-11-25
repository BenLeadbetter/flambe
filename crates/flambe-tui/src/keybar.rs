//! The key bar, and the global commands it lists: record or freeze, move the
//! focus between the panes (`T`, `B`, `C` and `P`), launch (`R`) and kill
//! (`X`) a program, and quit. It lists the keys of the pane with the focus.

use crossterm::event::KeyCode;

use flambe_app as app;

use app::Pane;

use crate::component::Component;

pub struct KeyBar;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Props {
    pub attached: bool,
    /// The symbol browser lists functions: a target's, or a program's to
    /// launch.
    pub listed: bool,
    /// Keys are going into the symbol browser's filter.
    pub editing: bool,
    /// Keys are going into a field of the launch panel.
    pub editing_launch: bool,
    /// A program is set and nothing is attached, so `R` runs it.
    pub can_launch: bool,
    /// The program Flambé launched has exited, so `R` runs it again.
    pub exited: bool,
    /// A program Flambé launched is running, so `X` kills it.
    pub can_kill: bool,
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
    Launch,
    Kill,
    Quit,
}

impl From<KeyBarAction> for app::Intent {
    fn from(action: KeyBarAction) -> app::Intent {
        match action {
            KeyBarAction::ToggleRecording => app::Intent::ToggleRecording,
            KeyBarAction::Focus(pane) => app::Intent::Focus { pane },
            KeyBarAction::Launch => app::Intent::Launch,
            KeyBarAction::Kill => app::Intent::Kill,
            KeyBarAction::Quit => app::Intent::Quit,
        }
    }
}

impl Component for KeyBar {
    type Props = Props;
    type Action = KeyBarAction;
    type View = ();
    type Key = ();

    fn props(model: &app::Model) -> Props {
        let recording = model.phase.is_recording();
        Props {
            attached: model.target.is_some(),
            listed: model.functions.loaded().is_some(),
            editing: model.browser.editing,
            editing_launch: model.launch_panel.draft.is_some(),
            can_launch: model.phase.is_unattached() && !model.launch.program.is_empty(),
            exited: matches!(model.phase, app::Phase::Exited { .. }),
            can_kill: model.launched(),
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
            KeyCode::Char('P') => Some(KeyBarAction::Focus(Pane::Launch)),
            KeyCode::Char('R') => Some(KeyBarAction::Launch),
            KeyCode::Char('X') => Some(KeyBarAction::Kill),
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
    if props.editing_launch {
        return ratatui::text::Line::from("typing  [enter] done  [esc] cancel  [ctrl-c] quit");
    }
    let mut keys = vec![if props.recording {
        "[space] freeze"
    } else {
        "[space] record"
    }];
    if props.exited {
        keys = vec!["[R] run again"];
    } else if props.can_launch {
        keys = vec!["[R] run"];
    }
    if props.can_kill {
        keys.push("[X] kill");
    }
    match props.focus {
        Pane::Browser => {
            if props.attached || props.listed {
                keys.extend([
                    "[/] filter",
                    "[I] instrumented",
                    "[jk] function",
                    "[JK] range",
                    "[i] instrument",
                    "[y] copy",
                ]);
            }
            keys.extend(["[T] timeline", "[C] call stack", "[P] launch"]);
        }
        Pane::Launch => {
            keys.extend([
                "[jk] field",
                "[enter] edit",
                "[y] copy",
                "[T] timeline",
                "[B] symbols",
            ]);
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

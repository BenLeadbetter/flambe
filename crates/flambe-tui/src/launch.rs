//! The launch panel: the program Flambé runs, with its arguments, working
//! directory and extra environment (launch mode, issue #15).
//!
//! It shares the side column's tab area with the symbol browser and the
//! call-stack tab. Its fields are the application's launch config; what is
//! being typed into one is the TUI's own state, held in the store too, so
//! remote control sees it and can type.

use std::sync::Arc;

use crossterm::event::{KeyCode, KeyModifiers};
use ratatui::text::{Line, Span};

use flambe_core as core;

use core::launch::{LaunchField, field_text};

use crate::{
    Intent, Request,
    component::{Component, one_line},
    timeline::FOCUS,
};

pub struct LaunchPanel;

/// Where the program the panel describes is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Run {
    /// No program is set.
    #[default]
    NoProgram,
    /// It is set, and can be launched.
    Ready,
    /// It is starting.
    Launching,
    /// It is running, launched by Flambé.
    Running,
    /// It ran, and has exited.
    Exited,
    /// A process Flambé attached to is in the way.
    Attached,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Props {
    pub launch: core::LaunchSpec,
    pub field: LaunchField,
    /// The selected field's text while it is being typed into.
    pub draft: Option<Arc<str>>,
    /// The keys come here.
    pub focused: bool,
    pub run: Run,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchAction {
    Select(LaunchField),
    Edit(LaunchField),
    Draft(Arc<str>),
    Finish { keep: bool },
    Copy(Arc<str>),
}

impl From<LaunchAction> for Request {
    fn from(action: LaunchAction) -> Request {
        match action {
            LaunchAction::Select(field) => Request::Tui(Intent::SelectLaunchField { field }),
            LaunchAction::Edit(field) => Request::Tui(Intent::EditLaunch { field }),
            LaunchAction::Draft(text) => Request::Tui(Intent::SetLaunchDraft {
                text: text.to_string(),
            }),
            LaunchAction::Finish { keep } => Request::Tui(Intent::FinishLaunchEdit { keep }),
            LaunchAction::Copy(text) => Request::App(core::Intent::Copy {
                text: text.to_string(),
            }),
        }
    }
}

impl Component for LaunchPanel {
    type Props = Props;
    type Action = LaunchAction;
    type View = ();
    type Key = ();

    fn key(_: &Self::Props) {}

    /// While a field is being typed into, every plain key is text. Otherwise
    /// `jk` (or the arrows) select a field, `enter` (or `e`) edits it and `y`
    /// copies it. Not editing while a process is attached: what to launch
    /// cannot change under it, and the hint says so.
    fn on_key(props: &Props, _: &(), key: crossterm::event::KeyEvent) -> Option<LaunchAction> {
        if let Some(draft) = &props.draft {
            return edit(draft, key);
        }
        if !props.focused {
            return None;
        }
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => Some(LaunchAction::Select(next(props.field, 1))),
            KeyCode::Char('k') | KeyCode::Up => Some(LaunchAction::Select(next(props.field, -1))),
            KeyCode::Enter | KeyCode::Char('e') if editable(props.run) => {
                Some(LaunchAction::Edit(props.field))
            }
            KeyCode::Char('y') => {
                let text = field_text(&props.launch, props.field);
                (!text.is_empty()).then(|| LaunchAction::Copy(text.into()))
            }
            _ => None,
        }
    }

    /// Text pasted while a field is being typed into goes on its end, as one
    /// line.
    fn on_paste(props: &Props, _: &(), text: &str) -> Option<LaunchAction> {
        let draft = props.draft.as_ref()?;
        let pasted = one_line(text);
        (!pasted.is_empty()).then(|| LaunchAction::Draft(format!("{draft}{pasted}").into()))
    }

    fn render(props: &Props, _: &mut (), frame: &mut ratatui::Frame, area: ratatui::layout::Rect) {
        let mut block = ratatui::widgets::Block::default()
            .borders(ratatui::widgets::Borders::ALL)
            .title(" Launch ");
        if props.focused {
            block = block.border_style(ratatui::style::Style::default().fg(FOCUS));
        }
        // NOTE: two borders, the label, and a cell for the cursor.
        let room = usize::from(area.width).saturating_sub(2 + LABEL + 1);
        let mut lines: Vec<Line<'static>> = LaunchField::ALL
            .iter()
            .map(|&field| field_line(props, field, room))
            .collect();
        lines.push(Line::default());
        lines.push(hint(props.run));
        let text = ratatui::widgets::Paragraph::new(lines)
            .block(block)
            .wrap(ratatui::widgets::Wrap { trim: false });
        frame.render_widget(text, area);
    }
}

/// Where the launch config's program is: from the phase, whether a program
/// is set, and whether the target is one Flambé launched.
pub fn run(phase: core::Phase, program: bool, launched: bool) -> Run {
    match phase {
        core::Phase::Launching => Run::Launching,
        core::Phase::Exited { .. } => Run::Exited,
        core::Phase::Detached if !program => Run::NoProgram,
        core::Phase::Detached => Run::Ready,
        _ if launched => Run::Running,
        _ => Run::Attached,
    }
}

/// Whether the fields can be edited: only with no process attached, launched
/// or not.
pub fn editable(run: Run) -> bool {
    matches!(run, Run::NoProgram | Run::Ready | Run::Exited)
}

/// The field `step` places from `field`, going round.
fn next(field: LaunchField, step: isize) -> LaunchField {
    let all = LaunchField::ALL;
    let at = all.iter().position(|&f| f == field).unwrap_or(0) as isize;
    all[(at + step).rem_euclid(all.len() as isize) as usize]
}

/// A key typed into `draft`.
fn edit(draft: &str, key: crossterm::event::KeyEvent) -> Option<LaunchAction> {
    let plain = !key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
    match key.code {
        KeyCode::Char(c) if plain => {
            let mut text = draft.to_string();
            text.push(c);
            Some(LaunchAction::Draft(text.into()))
        }
        KeyCode::Backspace => {
            let mut text = draft.to_string();
            text.pop()?;
            Some(LaunchAction::Draft(text.into()))
        }
        KeyCode::Enter => Some(LaunchAction::Finish { keep: true }),
        KeyCode::Esc => Some(LaunchAction::Finish { keep: false }),
        _ => None,
    }
}

/// How wide a field's label is, with its margin.
const LABEL: usize = 9;

/// A field's name and text, its text cut to its last `room` characters: the
/// selected one reversed while the panel has the keys, and the one being
/// typed into with its draft and a cursor.
fn field_line(props: &Props, field: LaunchField, room: usize) -> Line<'static> {
    use ratatui::style::Stylize;

    let name = Span::raw(format!(" {:<8}", label(field))).dim();
    let selected = field == props.field;
    if let (true, Some(draft)) = (selected, &props.draft) {
        return Line::from(vec![
            name,
            Span::raw(tail(draft, room)),
            Span::raw(" ").reversed(),
        ]);
    }
    let text = match field_text(&props.launch, field) {
        text if text.is_empty() && field == LaunchField::Cwd => Span::raw("Flambé's own").dim(),
        text => Span::raw(tail(&text, room)),
    };
    let line = Line::from(vec![name, text]);
    if selected && props.focused {
        line.reversed()
    } else {
        line
    }
}

/// `text`, or if it is longer than `room` characters, its end after an
/// ellipsis: the end of a path is the part that tells one from another, and
/// where the cursor is.
fn tail(text: &str, room: usize) -> String {
    let length = text.chars().count();
    if length <= room {
        return text.to_string();
    }
    let kept: String = text.chars().skip(length - room.saturating_sub(1)).collect();
    format!("…{kept}")
}

fn label(field: LaunchField) -> &'static str {
    match field {
        LaunchField::Program => "program",
        LaunchField::Args => "args",
        LaunchField::Cwd => "cwd",
        LaunchField::Env => "env",
    }
}

/// What can be done from here.
fn hint(run: Run) -> Line<'static> {
    use ratatui::style::Stylize;

    let text = match run {
        Run::NoProgram => " Choose a program: enter on program, type its path.",
        Run::Ready => " Space runs it, tracing the functions marked x.",
        Run::Launching => " Launching…",
        Run::Running => " Running, fields locked. X kills it; space freezes the capture.",
        Run::Exited => " It exited. Space runs it again, with the same functions.",
        Run::Attached => " Attached to a process: detach to edit or launch.",
    };
    Line::from(text).dim()
}

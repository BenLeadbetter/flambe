//! The thread lanes: each thread's polled run state across the capture, and
//! the time selection made over them.
//!
//! The lanes are built from the props at draw time
//! ([`Lanes::build`](flambe_aquisition::Lanes::build)), always over the whole
//! capture: this is the overview the selection is made *in*, so it must not
//! zoom into the selection itself.

use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use flambe_app::{Intent, Model, Phase};
use flambe_aquisition::{Bucket, Capture, Lanes, Nanos, RunState, ThreadId, TimeScale, Window};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::component::Component;

/// Thread labels are cut to this, so a long name cannot squeeze out the lanes.
const MAX_LABEL: usize = 16;

pub struct ThreadLanes;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Props {
    pub phase: Phase,
    pub capture: Option<Arc<Capture>>,
    pub window: Window,
    pub cursor: Option<Nanos>,
}

/// Layout from the last draw.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct View {
    /// How many columns of time the lanes were laid across: what a cursor key
    /// moves by. `0` when nothing was drawn.
    pub columns: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LanesAction {
    /// Move the cursor `by` columns of a lane `columns` wide, extending the
    /// selection if `extend`.
    Move {
        by: i32,
        columns: u16,
        extend: bool,
    },
    ClearSelection,
}

impl From<LanesAction> for Intent {
    fn from(action: LanesAction) -> Intent {
        match action {
            LanesAction::Move {
                by,
                columns,
                extend,
            } => Intent::MoveCursor {
                by,
                columns,
                extend,
            },
            LanesAction::ClearSelection => Intent::ClearSelection,
        }
    }
}

impl Component for ThreadLanes {
    type Props = Props;
    type Action = LanesAction;
    type View = View;

    fn props(model: &Model) -> Props {
        Props {
            phase: model.phase,
            capture: model.capture.clone(),
            window: model.window.clone(),
            cursor: model.cursor,
        }
    }

    /// Arrows move the cursor, with shift to select, and `esc` clears the
    /// selection. Repeats count, so holding an arrow keeps moving.
    fn on_key(_: &Props, view: &View, key: KeyEvent) -> Option<LanesAction> {
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let step = |by, extend| {
            Some(LanesAction::Move {
                by,
                columns: view.columns,
                extend,
            })
        };
        match key.code {
            KeyCode::Left => step(-1, shift),
            KeyCode::Right => step(1, shift),
            // NOTE: not every terminal reports shift on an arrow key, so the
            // vi keys are there too, with capitals for extending.
            KeyCode::Char('h') => step(-1, false),
            KeyCode::Char('l') => step(1, false),
            KeyCode::Char('H') => step(-1, true),
            KeyCode::Char('L') => step(1, true),
            KeyCode::Esc => Some(LanesAction::ClearSelection),
            _ => None,
        }
    }

    fn render(props: &Props, view: &mut View, frame: &mut Frame, area: Rect) {
        view.columns = 0;
        let text = match (&props.capture, props.phase) {
            (_, Phase::Detached) => "Not attached.".to_string(),
            (Some(c), _) if !c.is_empty() => {
                view.columns = draw(frame, area, props, c);
                return;
            }
            (None, Phase::Idle) => "Press space to record.".to_string(),
            (Some(c), Phase::Recording { .. }) => format!("Recording capture {}…", c.id()),
            (Some(c), _) => format!(
                "Capture {} is empty. Press space to record another.",
                c.id()
            ),
            (None, _) => String::new(),
        };
        frame.render_widget(Paragraph::new(text), area);
    }
}

/// Draw the lanes for `capture` into `area`. Returns how many columns of time
/// they were laid across; `0` when there was no room or nothing to draw.
fn draw(frame: &mut Frame, area: Rect, props: &Props, capture: &Capture) -> u16 {
    let title = match props.phase {
        Phase::Recording { .. } => format!(" Threads · recording capture {} ", capture.id()),
        _ => format!(" Threads · capture {}, frozen ", capture.id()),
    };
    let block = Block::default().borders(Borders::TOP).title(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let label_width = Window::all()
        .threads(capture)
        .map(|id| label(capture, id).chars().count())
        .max()
        .unwrap_or(0) as u16
        + 1;
    let columns = inner.width.saturating_sub(label_width);
    let Some(lanes) = Lanes::build(capture, &Window::all(), columns) else {
        return 0;
    };

    let [rows, ruler, info] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);

    let scale = lanes.scale();
    let selected = props
        .window
        .range()
        .map(|(from, to)| (scale.column_of(from), scale.column_of(to)));
    let cursor = props.cursor.map(|at| scale.column_of(at));

    // NOTE: one row is kept back to say how many threads did not fit, rather
    // than letting them vanish off the bottom.
    let fits = usize::from(rows.height);
    let shown = if lanes.len() > fits {
        fits.saturating_sub(1)
    } else {
        lanes.len()
    };
    let buffer = frame.buffer_mut();
    for (row, lane) in lanes.lanes().take(shown).enumerate() {
        let y = rows.y + row as u16;
        buffer.set_string(rows.x, y, label(capture, lane.thread), Style::default());
        for (column, bucket) in lane.buckets.iter().enumerate() {
            let column = column as u16;
            let mut style = bucket_style(bucket);
            if selected.is_some_and(|(from, to)| (from..=to).contains(&column)) {
                style = style.bg(Color::DarkGray);
            }
            if cursor == Some(column) {
                style = style.add_modifier(Modifier::REVERSED);
            }
            let x = rows.x + label_width + column;
            buffer[(x, y)].set_symbol(glyph(bucket)).set_style(style);
        }
    }
    if shown < lanes.len() {
        let y = rows.y + shown as u16;
        buffer.set_string(
            rows.x,
            y,
            format!("+{} more threads", lanes.len() - shown),
            Style::default().dim(),
        );
    }

    draw_ruler(
        buffer,
        Rect {
            x: ruler.x + label_width,
            width: columns,
            ..ruler
        },
        selected,
        cursor,
    );
    frame.render_widget(Paragraph::new(info_line(props, capture, scale)), info);
    columns
}

/// The thread's name if the capture has one, otherwise its id.
fn label(capture: &Capture, id: ThreadId) -> String {
    let name = capture
        .thread(id)
        .and_then(|t| t.name)
        .and_then(|sym| capture.string(sym))
        .map_or_else(|| format!("tid {id}"), str::to_string);
    name.chars().take(MAX_LABEL).collect()
}

/// How much of a column was on a core, as a glyph: solid for all of it, light
/// shade for none of it, blank for no evidence at all.
pub fn glyph(bucket: &Bucket) -> &'static str {
    match bucket.on_cpu() {
        None => " ",
        Some(f) if f >= 1.0 => "█",
        Some(f) if f >= 0.5 => "▓",
        Some(f) if f > 0.0 => "▒",
        Some(_) => "░",
    }
}

/// What a column was mostly doing, as a colour.
pub fn state_color(state: RunState) -> Color {
    match state {
        RunState::Running => Color::Green,
        RunState::Waiting => Color::Blue,
        RunState::Uninterruptible => Color::Red,
        RunState::Halted => Color::Magenta,
        RunState::Unknown => Color::DarkGray,
    }
}

fn bucket_style(bucket: &Bucket) -> Style {
    bucket
        .dominant()
        .map_or_else(Style::default, |s| Style::default().fg(state_color(s)))
}

/// `<---->` under the selected columns, or `^` under the cursor when nothing
/// is selected.
fn draw_ruler(buffer: &mut Buffer, area: Rect, selected: Option<(u16, u16)>, cursor: Option<u16>) {
    let mut put = |column: u16, symbol: &str| {
        if column < area.width {
            buffer[(area.x + column, area.y)].set_symbol(symbol);
        }
    };
    match (selected, cursor) {
        (Some((from, to)), _) if from == to => put(from, "|"),
        (Some((from, to)), _) => {
            (from + 1..to).for_each(|c| put(c, "-"));
            put(from, "<");
            put(to, ">");
        }
        (None, Some(column)) => put(column, "^"),
        (None, None) => {}
    }
}

/// What is selected, in seconds from the start of the capture, then the legend.
pub fn info_line(props: &Props, capture: &Capture, scale: TimeScale) -> Line<'static> {
    let origin = capture.span().map_or(0, |(from, _)| from);
    let at = |t: Nanos| seconds(t.saturating_sub(origin));
    let place = match (props.window.range(), props.cursor) {
        (Some((from, to)), _) => format!(
            "selected {} – {} ({})",
            at(from),
            at(to),
            seconds(to - from + 1)
        ),
        (None, Some(cursor)) => format!(
            "cursor at {}   one column is {}",
            at(cursor),
            seconds(scale.end_of(0) - scale.start_of(0) + 1)
        ),
        (None, None) if props.phase.is_recording() => String::new(),
        (None, None) => "whole capture".to_string(),
    };
    let mut spans = vec![Span::raw(format!("{place:<44}"))];
    for (glyph, state, name) in [
        ("█", RunState::Running, "running "),
        ("░", RunState::Waiting, "waiting "),
        ("░", RunState::Uninterruptible, "blocked "),
        ("▓", RunState::Running, "mixed"),
    ] {
        spans.push(Span::styled(glyph, Style::default().fg(state_color(state))));
        spans.push(Span::raw(format!(" {name} ")).dim());
    }
    Line::from(spans)
}

fn seconds(nanos: u64) -> String {
    format!("{:.3}s", nanos as f64 / 1e9)
}

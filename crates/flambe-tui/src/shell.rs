//! The application shell: the header, the views, a notice line and the key bar.

use std::cell::Cell;

use flambe_app::{Action, Model, Phase, Severity};
use ratatui::backend::TestBackend;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::{Frame, Terminal};
use uniflow::{Context, Deps, Read, Reader};

use crate::keys::action_for;
use crate::lanes;

/// The status header, the body, a notice line and the key bar.
///
/// Its whole contract is a reader of the model and a context to dispatch into.
pub struct Shell<D: Deps = ()> {
    model: Reader<Model>,
    context: Context<Action, D>,
    /// How many columns the thread lanes were last drawn across.
    ///
    /// NOTE: layout, not model state. It is what turns "one column right" into
    /// a span of time, and only the last draw knows it.
    lane_columns: Cell<u16>,
}

impl<D: Deps> Shell<D> {
    pub fn new(model: Reader<Model>, context: Context<Action, D>) -> Self {
        Shell {
            model,
            context,
            lane_columns: Cell::new(0),
        }
    }

    /// Dispatch whatever this key means. Returns whether it meant anything.
    pub fn handle_key(&self, key: crossterm::event::KeyEvent) -> bool {
        match action_for(key, self.lane_columns.get()) {
            Some(intent) => {
                self.context.dispatch(intent.into());
                true
            }
            None => false,
        }
    }

    pub fn draw(&self, frame: &mut Frame) {
        self.lane_columns.set(draw(frame, &self.model.get()));
    }
}

/// Draw a model. Separate from [`Shell`] so a test can draw one directly.
///
/// Returns how many columns the thread lanes were drawn across (`0` without
/// lanes), for [`action_for`].
pub fn draw(frame: &mut Frame, model: &Model) -> u16 {
    let [header, body, notice, keys] = Layout::vertical([
        // Two lines inside the border: the status, then the dropped-events warning.
        Constraint::Length(4),
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    frame.render_widget(
        Paragraph::new(header_lines(model)).block(Block::default().borders(Borders::ALL)),
        header,
    );
    let columns = draw_body(frame, body, model);
    if let Some(n) = &model.notice {
        let style = match n.severity {
            Severity::Warning => Style::default().fg(Color::Yellow),
            Severity::Error => Style::default().fg(Color::Red),
        };
        frame.render_widget(
            Paragraph::new(Span::styled(n.message.to_string(), style)),
            notice,
        );
    }
    frame.render_widget(Paragraph::new(key_bar(model)).dim(), keys);
    columns
}

/// Draw a model off-screen at a size, as text: what a user at a terminal that
/// size would see. Remote control's `screen` request.
///
/// Returns the screen, one line per row, and the thread lanes' width as
/// [`draw`] does.
pub fn screen_text(model: &Model, width: u16, height: u16) -> (String, u16) {
    let mut columns = 0;
    // NOTE: a `TestBackend` cannot fail to draw; the error type is `Infallible`.
    let mut terminal = match Terminal::new(TestBackend::new(width, height)) {
        Ok(terminal) => terminal,
        Err(never) => match never {},
    };
    if let Err(never) = terminal.draw(|f| columns = draw(f, model)) {
        match never {}
    }
    let buffer = terminal.backend().buffer();
    let text = (0..buffer.area.height)
        .map(|y| {
            let row: String = (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect();
            row.trim_end().to_string()
        })
        .collect::<Vec<_>>()
        .join("\n");
    (text, columns)
}

/// The header, in PLAN.md §5's shape.
pub fn header_lines(model: &Model) -> Vec<Line<'static>> {
    let process = match (&model.target, model.phase) {
        (Some(t), _) => format!("Process: {} ({})", t.pid, t.backend.name),
        (None, Phase::Attaching { pid }) => format!("Process: attaching to {pid}…"),
        (None, _) => "Process: none".to_string(),
    };
    let recording = match model.phase {
        Phase::Recording { .. } => Span::styled(
            "Recording: ON",
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        ),
        Phase::Starting => Span::raw("Recording: starting…"),
        Phase::Freezing => Span::raw("Recording: freezing…"),
        Phase::Detaching => Span::raw("Detaching…"),
        _ => Span::raw("Recording: OFF"),
    };

    let mut first = vec![Span::raw(process), Span::raw("   "), recording];
    let mut second = Vec::new();
    if let Some(capture) = &model.capture {
        let threads = capture.threads().filter(|t| !t.is_agent).count();
        // NOTE: samples and calls rather than `capture.len()`. Every sample also
        // records a `ThreadSwitch` carrying its run state, so the raw event count
        // is about double what the user would expect.
        let counts = capture.counts();
        first.push(Span::raw(format!(
            "   {} capture   {} threads   {} samples   {} calls",
            seconds(capture.duration()),
            threads,
            counts.samples,
            counts.function_enters,
        )));
        if capture.dropped() > 0 {
            second.push(Span::styled(
                format!(
                    "{} events dropped: the target outran the drain, so this capture is incomplete",
                    capture.dropped()
                ),
                Style::default().fg(Color::Yellow),
            ));
        }
    }
    vec![Line::from(first), Line::from(second)]
}

fn draw_body(frame: &mut Frame, area: Rect, model: &Model) -> u16 {
    let text = match (&model.capture, model.phase) {
        (_, Phase::Detached) => "Not attached.".to_string(),
        (Some(c), _) if !c.is_empty() => return lanes::draw(frame, area, model, c),
        (None, Phase::Idle) => "Press space to record.".to_string(),
        (Some(c), Phase::Recording { .. }) => format!("Recording capture {}…", c.id()),
        (Some(c), _) => format!(
            "Capture {} is empty. Press space to record another.",
            c.id()
        ),
        (None, _) => String::new(),
    };
    frame.render_widget(Paragraph::new(text), area);
    0
}

fn key_bar(model: &Model) -> Line<'static> {
    let space = if model.phase.is_recording() {
        "[space] freeze"
    } else {
        "[space] record"
    };
    let frozen = model.capture.as_ref().is_some_and(|c| c.is_frozen());
    if frozen && !model.phase.is_recording() {
        Line::from(format!(
            "{space}  [←→] move  [shift ←→] select  [esc] whole capture  [q] quit"
        ))
    } else {
        Line::from(format!("{space}  [q] quit"))
    }
}

fn seconds(nanos: u64) -> String {
    format!("{:.2}s", nanos as f64 / 1e9)
}

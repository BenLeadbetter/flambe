//! The timeline: the thread lanes over the flame graph over the time axis,
//! one component on one time scale.
//!
//! The three parts are frameless modules ([`lanes`], [`flame`], [`axis`])
//! that draw what they show and nothing else. The component works out the
//! geometry once and hands each the same track, then paints the cursor and
//! the selection over all of them in one pass ([`paint`]). So the cursor is
//! one vertical line through the lanes and the flame graph, and no part can
//! disagree about which column an instant is in.
//!
//! It draws in two layers. The lanes and the flame chart are the costly
//! part, and read only the capture and what is instrumented ([`ChartKey`]),
//! so they are [cached](Component::CACHED). The paint and the axis read the
//! cursor and the selection, cost little, and are the overlay. So a cursor
//! move, or a change elsewhere on screen, rebuilds nothing.
//!
//! Every row keeps a fixed [`GUTTER`] of labels on the left and lays time
//! across the rest, the [track](split). The gutter is a fixed width, not the
//! width of the longest label, so a thread with a long name appearing
//! mid-recording cannot move the time axis.

pub mod axis;
pub mod flame;
pub mod lanes;

use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use flambe_app::{Intent, Model, Phase, Probe};
use flambe_aquisition::{Capture, Nanos, ThreadId, TimeScale, Window};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::component::Component;

/// Labels are cut to this many characters.
pub const MAX_LABEL: u16 = 16;

/// Columns of label to the left of the track: a label and a space.
pub const GUTTER: u16 = MAX_LABEL + 1;

pub struct Timeline;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Props {
    pub phase: Phase,
    pub capture: Option<Arc<Capture>>,
    pub window: Window,
    pub cursor: Option<Nanos>,
    /// Functions on the live target.
    pub instrumented: usize,
    /// Functions on their way in or out.
    pub pending: usize,
}

impl Props {
    pub fn attached(&self) -> bool {
        !matches!(self.phase, Phase::Detached | Phase::Attaching { .. })
    }

    /// The capture's first and last instants; `None` without a capture or
    /// with an empty one.
    pub fn span(&self) -> Option<(Nanos, Nanos)> {
        self.capture.as_ref().and_then(|c| c.span())
    }
}

/// What the cached layer draws from: the props less the cursor and the
/// selection.
#[derive(Debug, Clone, PartialEq)]
pub struct ChartKey {
    pub phase: Phase,
    pub capture: Option<Arc<Capture>>,
    pub instrumented: usize,
    pub pending: usize,
}

/// Layout from the last draw.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct View {
    /// How many columns of time the track was laid across: what a cursor key
    /// moves by. `0` when no lanes were drawn.
    pub columns: u16,
    /// The scale the axis is drawn on.
    pub scale: Option<TimeScale>,
    /// The track from the first lane down to the axis, which the cursor and
    /// the selection are painted over. `None` when no lanes were drawn.
    pub marked: Option<Rect>,
    pub track: Rect,
    pub axis: Rect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineAction {
    /// Move the cursor `by` columns of a track `columns` wide, extending the
    /// selection if `extend`.
    Move {
        by: i32,
        columns: u16,
        extend: bool,
    },
    ClearSelection,
}

impl From<TimelineAction> for Intent {
    fn from(action: TimelineAction) -> Intent {
        match action {
            TimelineAction::Move {
                by,
                columns,
                extend,
            } => Intent::MoveCursor {
                by,
                columns,
                extend,
            },
            TimelineAction::ClearSelection => Intent::ClearSelection,
        }
    }
}

/// A select, cheap on every model change: the flame chart draws from the
/// capture's call index, which the recorder keeps as events arrive.
fn select(model: &Model) -> Props {
    let instrumented = model
        .instrumented
        .values()
        .filter(|p| matches!(p, Probe::On(_)))
        .count();
    Props {
        phase: model.phase,
        capture: model.capture.clone(),
        window: model.window.clone(),
        cursor: model.cursor,
        instrumented,
        pending: model.instrumented.size() - instrumented,
    }
}

impl Component for Timeline {
    type Props = Props;
    type Action = TimelineAction;
    type View = View;
    type Key = ChartKey;
    const CACHED: bool = true;

    fn props(model: &Model) -> Props {
        select(model)
    }

    fn key(props: &Props) -> ChartKey {
        ChartKey {
            phase: props.phase,
            capture: props.capture.clone(),
            instrumented: props.instrumented,
            pending: props.pending,
        }
    }

    /// Arrows move the cursor, with shift to select, and `esc` clears the
    /// selection. Repeats count, so holding an arrow keeps moving.
    fn on_key(_: &Props, view: &View, key: KeyEvent) -> Option<TimelineAction> {
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let step = |by, extend| {
            Some(TimelineAction::Move {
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
            KeyCode::Esc => Some(TimelineAction::ClearSelection),
            _ => None,
        }
    }

    /// The lanes and the flame chart, leaving the axis's rows blank.
    ///
    /// NOTE: reads nothing but the [key](Timeline::key) and the area: it is
    /// cached on them.
    fn render(props: &Props, view: &mut View, frame: &mut Frame, area: Rect) {
        // NOTE: computed rather than a `Percentage` beside a `Fill`, which the
        // layout solver does not hold to exactly.
        let lanes_height = area.height.saturating_sub(axis::HEIGHT) * 45 / 100;
        let [lanes_area, flame_area, axis_area] = Layout::vertical([
            Constraint::Length(lanes_height),
            Constraint::Fill(1),
            Constraint::Length(axis::HEIGHT),
        ])
        .areas(area);
        let (_, track) = split(area);
        // NOTE: the scale the lanes are built on (`Lanes::build` over
        // `Window::all()` resolves to the capture's span), so the flame chart
        // and the lanes agree column for column.
        let scale = props
            .span()
            .filter(|_| props.phase != Phase::Detached)
            .and_then(|span| TimeScale::new(span, track.width));

        let drawn = match &props.capture {
            Some(capture) if !capture.is_empty() && props.phase != Phase::Detached => {
                let block = Block::default()
                    .borders(Borders::TOP)
                    .title(title(props.phase, capture));
                let rows = block.inner(lanes_area);
                frame.render_widget(block, lanes_area);
                lanes::draw(frame.buffer_mut(), rows, track, capture).then_some(rows)
            }
            _ => {
                frame.render_widget(Paragraph::new(empty_lanes(props)), lanes_area);
                None
            }
        };
        flame::draw(frame, flame_area, props, scale);

        let scale = drawn.and(scale);
        *view = View {
            columns: if scale.is_some() { track.width } else { 0 },
            scale,
            // NOTE: from the first lane down to the axis, so the cursor runs
            // through the lanes and the flame graph as one line.
            marked: drawn.filter(|_| scale.is_some()).map(|rows| Rect {
                y: rows.y,
                height: flame_area.bottom() - rows.y,
                ..track
            }),
            track,
            axis: axis_area,
        };
    }

    /// The cursor and the selection over the lanes and the flame chart, and
    /// the axis under them.
    fn overlay(props: &Props, view: &View, frame: &mut Frame, _: Rect) {
        if let (Some(marked), Some(scale)) = (view.marked, view.scale) {
            paint(
                frame.buffer_mut(),
                marked,
                scale,
                &props.window,
                props.cursor,
            );
        }
        axis::draw(frame, view.axis, view.track, props, view.scale);
    }
}

fn title(phase: Phase, capture: &Capture) -> String {
    match phase {
        Phase::Recording { .. } => format!(" Threads · recording capture {} ", capture.id()),
        _ => format!(" Threads · capture {}, frozen ", capture.id()),
    }
}

/// What the lanes say when there are none to draw.
fn empty_lanes(props: &Props) -> String {
    match (&props.capture, props.phase) {
        (_, Phase::Detached) => "Not attached.".to_string(),
        (None, Phase::Idle) => "Press space to record.".to_string(),
        (Some(c), Phase::Recording { .. }) => format!("Recording capture {}…", c.id()),
        (Some(c), _) => format!(
            "Capture {} is empty. Press space to record another.",
            c.id()
        ),
        (None, _) => String::new(),
    }
}

/// A thread's label in the gutter: its name if the capture has one, otherwise
/// its id, cut to [`MAX_LABEL`].
pub fn label(capture: &Capture, id: ThreadId) -> String {
    let name = capture
        .thread(id)
        .and_then(|t| t.name)
        .and_then(|sym| capture.string(sym))
        .map_or_else(|| format!("tid {id}"), str::to_string);
    name.chars().take(usize::from(MAX_LABEL)).collect()
}

/// Split an area into its gutter and its track.
///
/// The track is empty when the area is no wider than the gutter.
pub fn split(area: Rect) -> (Rect, Rect) {
    let gutter = GUTTER.min(area.width);
    (
        Rect {
            width: gutter,
            ..area
        },
        Rect {
            x: area.x + gutter,
            width: area.width - gutter,
            ..area
        },
    )
}

/// Paint the selection and the cursor over every row of `track`, on top of
/// whatever is drawn there: the selected columns shaded, the cursor's
/// reversed. Only the style changes, never the symbol, so what is under the
/// cursor still shows through.
pub fn paint(
    buffer: &mut Buffer,
    track: Rect,
    scale: TimeScale,
    window: &Window,
    cursor: Option<Nanos>,
) {
    let selected = window
        .range()
        .map(|(from, to)| (scale.column_of(from), scale.column_of(to)));
    let cursor = cursor.map(|at| scale.column_of(at));
    for y in track.top()..track.bottom() {
        for column in 0..track.width.min(scale.columns()) {
            let cell = &mut buffer[(track.x + column, y)];
            if selected.is_some_and(|(from, to)| (from..=to).contains(&column)) {
                cell.set_bg(Color::DarkGray);
            }
            if cursor == Some(column) {
                cell.modifier.insert(Modifier::REVERSED);
            }
        }
    }
}

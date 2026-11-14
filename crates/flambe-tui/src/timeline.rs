//! The timeline: the thread lanes over the flame graph over the time axis,
//! one component on one time scale.
//!
//! The three parts are frameless modules ([`lanes`], [`flame`], [`axis`])
//! that draw what they show and nothing else. The component works out the
//! geometry once and hands each the same track, then paints the selected
//! call over all of them in one pass ([`paint`]): reversed in the flame
//! chart, its span of time shaded in the lanes above it and marked on the
//! axis below. No part can disagree about which column an instant is in.
//!
//! A selection is one call, never a range of time. With the keys, `h`/`l`
//! move along a row, `k` to the caller and `j` to the first callee, crossing
//! into the next band at the top or bottom of one (see
//! [`CallIndex::step`](flambe_aquisition::CallIndex::step)). It is what the
//! Call stack tab will show the callers of.
//!
//! It draws in two layers. The lanes and the flame chart are the costly
//! part, and read only the capture and what is instrumented ([`ChartKey`]),
//! so they are [cached](Component::CACHED). The paint, the focus accent and
//! the axis read the selection and the focus, cost little, and are the
//! overlay. So selecting a call, or a change elsewhere on screen, rebuilds
//! nothing.
//!
//! Every row keeps a fixed [`GUTTER`] of labels on the left and lays time
//! across the rest, the [track](split). The gutter is a fixed width, not the
//! width of the longest label, so a thread with a long name appearing
//! mid-recording cannot move the time axis.

pub mod axis;
pub mod flame;
pub mod lanes;

use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent};
use flambe_app::{Intent, Model, Pane, Phase, Probe};
use flambe_aquisition::{CallRef, Capture, Nanos, Slot, Step, ThreadId, TimeScale, Window};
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
    /// The selected call.
    pub selected: Option<CallRef>,
    /// The keys come here.
    pub focused: bool,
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

    /// The selected call, with the capture it is in.
    pub fn selected_call(&self) -> Option<(&Capture, Slot)> {
        let capture = self.capture.as_deref()?;
        Some((capture, *capture.calls().call(self.selected?)?))
    }
}

/// The threads with calls, in the order the flame chart draws their bands.
pub fn bands(capture: &Capture) -> Vec<ThreadId> {
    let calls = capture.calls();
    Window::all()
        .threads(capture)
        .filter(|&t| calls.thread(t).is_some_and(|c| c.depth() > 0))
        .collect()
}

/// What the cached layer draws from: the props less the selection and the
/// focus.
#[derive(Debug, Clone, PartialEq)]
pub struct ChartKey {
    pub phase: Phase,
    pub capture: Option<Arc<Capture>>,
    pub instrumented: usize,
    pub pending: usize,
}

/// Where a band of the flame chart was drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placed {
    pub thread: ThreadId,
    /// The row of its outermost depth.
    pub y: u16,
    /// How many of its depths fit.
    pub shown: u16,
}

/// Layout from the last draw.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct View {
    /// The scale the lanes and the chart were drawn on.
    pub scale: Option<TimeScale>,
    /// The lanes' rows over the track, which a selected call's span of time
    /// is shaded across. `None` when no lanes were drawn.
    pub lanes: Option<Rect>,
    /// The flame chart's bands, top to bottom.
    pub bands: Vec<Placed>,
    pub track: Rect,
    pub axis: Rect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineAction {
    Select(CallRef),
    ClearSelection,
}

impl From<TimelineAction> for Intent {
    fn from(action: TimelineAction) -> Intent {
        match action {
            TimelineAction::Select(call) => Intent::SelectCall {
                thread: call.thread.0,
                depth: call.depth,
                index: call.index,
            },
            TimelineAction::ClearSelection => Intent::ClearCall,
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
        selected: model.selected,
        focused: model.focus == Pane::Timeline,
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

    /// With the focus, over a frozen capture: `h`/`l` (or the arrows) select
    /// the call before or after on its row, `k` its caller and `j` its first
    /// callee. The first press selects the first call. `esc` selects none.
    fn on_key(props: &Props, _: &View, key: KeyEvent) -> Option<TimelineAction> {
        if !props.focused {
            return None;
        }
        let step = match key.code {
            KeyCode::Left | KeyCode::Char('h') => Step::Left,
            KeyCode::Right | KeyCode::Char('l') => Step::Right,
            KeyCode::Up | KeyCode::Char('k') => Step::Up,
            KeyCode::Down | KeyCode::Char('j') => Step::Down,
            KeyCode::Esc => return props.selected.map(|_| TimelineAction::ClearSelection),
            _ => return None,
        };
        // NOTE: resolved here, against the props, so the action names the
        // call it selects and replays exactly.
        let capture = props.capture.as_ref().filter(|c| c.is_frozen())?;
        capture
            .calls()
            .step(&bands(capture), props.selected, step)
            .map(TimelineAction::Select)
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

        // NOTE: the top border is drawn with or without lanes, so the focus
        // always has a frame to show on.
        let block = Block::default().borders(Borders::TOP).title(title(props));
        let rows = block.inner(lanes_area);
        frame.render_widget(block, lanes_area);
        let drawn = match &props.capture {
            Some(capture) if !capture.is_empty() && props.phase != Phase::Detached => {
                lanes::draw(frame.buffer_mut(), rows, track, capture).then_some(rows)
            }
            _ => {
                frame.render_widget(Paragraph::new(empty_lanes(props)), rows);
                None
            }
        };
        let bands = flame::draw(frame, flame_area, props, scale);

        let scale = drawn.and(scale);
        *view = View {
            scale,
            lanes: drawn.filter(|_| scale.is_some()).map(|rows| Rect {
                y: rows.y,
                height: rows.height,
                ..track
            }),
            bands,
            track,
            axis: axis_area,
        };
    }

    /// The selected call over the lanes and the flame chart, the axis under
    /// them, and the frame in the accent colour with the focus.
    fn overlay(props: &Props, view: &View, frame: &mut Frame, area: Rect) {
        if let (Some(scale), Some(call), Some((_, slot))) =
            (view.scale, props.selected, props.selected_call())
        {
            paint(frame.buffer_mut(), view, scale, call, slot);
        }
        axis::draw(frame, view.axis, view.track, props, view.scale);
        if props.focused {
            accent(frame.buffer_mut(), area);
        }
    }
}

/// The colour of the frame round the pane that has the focus.
pub const FOCUS: Color = Color::Cyan;

/// Draw the top and bottom rows of the frame, its title included, in
/// [`FOCUS`].
fn accent(buffer: &mut Buffer, area: Rect) {
    if area.height == 0 {
        return;
    }
    for y in [area.top(), area.bottom() - 1] {
        for x in area.left()..area.right() {
            buffer[(x, y)].set_fg(FOCUS);
        }
    }
}

fn title(props: &Props) -> String {
    match (&props.capture, props.phase) {
        (_, Phase::Detached) => " Threads ".to_string(),
        (Some(c), Phase::Recording { .. }) => format!(" Threads · recording capture {} ", c.id()),
        (Some(c), _) => format!(" Threads · capture {}, frozen ", c.id()),
        (None, _) => " Threads ".to_string(),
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

/// The columns of `scale` that `slot` covers, clamped to it, or `None` if it
/// ran outside it.
pub fn columns_of(scale: TimeScale, slot: Slot) -> Option<(u16, u16)> {
    let (lo, hi) = scale.range();
    (slot.end >= lo && slot.start <= hi).then(|| {
        (
            scale.column_of(slot.start.max(lo)),
            scale.column_of(slot.end.min(hi)),
        )
    })
}

/// Paint the selected call over what is drawn: its columns shaded in every
/// lane, and reversed on its own row of the flame chart if that row was
/// drawn. Only the style changes, never the symbol, so what is under it still
/// shows through.
pub fn paint(buffer: &mut Buffer, view: &View, scale: TimeScale, call: CallRef, slot: Slot) {
    let Some((from, to)) = columns_of(scale, slot) else {
        return;
    };
    let track = view.track;
    let columns = || {
        (from..=to)
            .filter(|&c| c < track.width)
            .map(|c| track.x + c)
    };
    if let Some(lanes) = view.lanes {
        for y in lanes.top()..lanes.bottom() {
            for x in columns() {
                buffer[(x, y)].set_bg(Color::DarkGray);
            }
        }
    }
    let row = view
        .bands
        .iter()
        .find(|b| b.thread == call.thread)
        .filter(|b| (call.depth as u64) < u64::from(b.shown))
        .map(|b| b.y + call.depth as u16);
    if let Some(y) = row {
        for x in columns() {
            buffer[(x, y)].modifier.insert(Modifier::REVERSED);
        }
    }
}

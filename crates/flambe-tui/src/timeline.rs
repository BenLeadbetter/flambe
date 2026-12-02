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
//! Until a capture has something in it, the lanes and the flame chart give
//! way to Flambé's logo and a line saying what to do next ([`empty`]).
//!
//! A selection is one call, never a range of time. With the keys, `h`/`l`
//! move along a row a column at a time, `k` to the caller and `j` to the
//! first callee, crossing into the next band at the top or bottom of one (see
//! [`CallIndex::step`](flambe_acquisition::CallIndex::step)). It is what the
//! Call stack tab will show the callers of.
//!
//! The view and the selection work together: zoom and scroll get to a place
//! in time, and the keys pick a call there. With no call selected, or the
//! selected one out of view, the first key selects a call in the middle of
//! the view (see [`CallIndex::near`](flambe_acquisition::CallIndex::near)). A
//! step along a row passes over the calls that start in the same column, so
//! crossing the view is at most a press a column; the calls it passes over
//! are reached by zooming in, until each has a column of its own.
//!
//! The time shown is the model's [`Viewport`], resolved against the track's
//! width when drawn (see [`flambe_app::viewport`]). A zoom or scroll key works
//! out the new place from that last draw and asks for it explicitly, so the
//! model never needs to know how wide the terminal is. The bottom border is a
//! scrollbar over the whole capture, and the title gives the range shown.
//!
//! It draws in two layers. The lanes and the flame chart are the costly
//! part, and read only the capture, the viewport and what is instrumented
//! ([`ChartKey`]), so they are [cached](Component::CACHED). The paint, the
//! focus accent, the axis and the scrollbar read the selection and the focus,
//! cost little, and are the overlay. So selecting a call, or a change
//! elsewhere on screen, rebuilds nothing.
//!
//! Every row keeps a gutter of labels on the left and lays time across the
//! rest, the [track](split). At the start of the capture the gutter is
//! [`GUTTER_MAX`] wide, room for a thread's id and most of its name. As the
//! view scrolls along it gives way, a column for each column scrolled, down to
//! [`GUTTER_MIN`] after [`RAMP`] columns, and widens again on the way back (see
//! [`flambe_app::viewport`]). So each scroll step moves everything one column
//! left, whether it narrows the gutter or moves time, and the track's right
//! edge never moves. The gutter's width depends on where the view is and
//! nothing else, never on the labels, so a thread with a long name appearing
//! mid-recording cannot move the time axis.

pub mod axis;
pub mod empty;
pub mod flame;
pub mod lanes;

use std::sync::Arc;
use std::time::Duration;

use crossterm::event::KeyCode;
use ratatui::layout::Rect;

use flambe_acquisition as acquisition;
use flambe_app as app;

use app::Phase;
use app::viewport::{Resolved, Viewport};

use crate::component::Component;

/// The gutter at its widest, at the start of the capture: a label of a
/// thread's id and up to about twenty characters of its name, and a space.
// TODO: a setting, once Flambé has a configuration (issue #23).
pub const GUTTER_MAX: u16 = 29;

/// The gutter at its narrowest, scrolled along: the id and the first few
/// characters of the name, and a space.
// TODO: a setting, as `GUTTER_MAX`.
pub const GUTTER_MIN: u16 = 11;

/// How many columns of scrolling take the gutter from its widest to its
/// narrowest: one for each column it gives up.
pub const RAMP: u16 = GUTTER_MAX - GUTTER_MIN;

pub struct Timeline;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Props {
    pub phase: Phase,
    pub capture: Option<Arc<acquisition::Capture>>,
    /// The selected call.
    pub selected: Option<acquisition::CallRef>,
    /// The keys come here.
    pub focused: bool,
    /// What part of the capture to show.
    pub viewport: Viewport,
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
    pub fn span(&self) -> Option<(acquisition::Nanos, acquisition::Nanos)> {
        self.capture.as_ref().and_then(|c| c.span())
    }

    /// How long the capture ran, first instant to last.
    pub fn length(&self) -> Option<Duration> {
        self.span().map(|(a, b)| Duration::from_nanos(b - a))
    }

    /// When `slot` ran, from the start of the capture. A half-seen call's open
    /// end is the capture's edge, as far as it was seen.
    pub fn offsets(&self, slot: acquisition::Slot) -> Option<(Duration, Duration)> {
        let (first, last) = self.span()?;
        let at = |t: acquisition::Nanos| Duration::from_nanos(t.clamp(first, last) - first);
        Some((at(slot.start), at(slot.end)))
    }

    /// The selected call, with the capture it is in.
    pub fn selected_call(&self) -> Option<(&acquisition::Capture, acquisition::Slot)> {
        let capture = self.capture.as_deref()?;
        Some((capture, *capture.calls().call(self.selected?)?))
    }

    /// Whether the view follows the newest time.
    pub fn following(&self) -> bool {
        self.phase.is_recording() && matches!(self.viewport, Viewport::Follow { .. })
    }
}

/// The threads with calls, in the order the flame chart draws their bands.
pub fn bands(capture: &acquisition::Capture) -> Vec<acquisition::ThreadId> {
    let calls = capture.calls();
    acquisition::Window::all()
        .threads(capture)
        .filter(|&t| calls.thread(t).is_some_and(|c| c.depth() > 0))
        .collect()
}

/// What the cached layer draws from: the props less the selection and the
/// focus.
#[derive(Debug, Clone, PartialEq)]
pub struct ChartKey {
    pub phase: Phase,
    pub capture: Option<Arc<acquisition::Capture>>,
    pub viewport: Viewport,
    pub instrumented: usize,
    pub pending: usize,
}

/// Where a band of the flame chart was drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placed {
    pub thread: acquisition::ThreadId,
    /// The row of its outermost depth.
    pub y: u16,
    /// How many of its depths fit.
    pub shown: u16,
}

/// Layout from the last draw.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct View {
    /// The viewport as it was drawn: what a zoom or a scroll moves from.
    pub resolved: Option<Resolved>,
    /// The scale the lanes and the chart were drawn on.
    pub scale: Option<acquisition::TimeScale>,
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
    /// Select a call, and move the view to show it if it is off-screen.
    Select {
        call: acquisition::CallRef,
        viewport: Option<Viewport>,
    },
    ClearSelection,
    Show(Viewport),
}

impl From<TimelineAction> for app::Intent {
    fn from(action: TimelineAction) -> app::Intent {
        match action {
            TimelineAction::Select { call, viewport } => app::Intent::SelectCall {
                thread: call.thread.0,
                depth: call.depth,
                index: call.index,
                viewport,
            },
            TimelineAction::ClearSelection => app::Intent::ClearCall,
            TimelineAction::Show(viewport) => app::Intent::SetViewport { viewport },
        }
    }
}

/// How many of the instrumented set are on the target (or waiting for their
/// module), and how many are on their way in or out.
pub fn counts(set: &rpds::HashTrieMapSync<app::Function, app::Probe>) -> (usize, usize) {
    let instrumented = set
        .values()
        .filter(|p| matches!(p, app::Probe::On(_) | app::Probe::Waiting(_)))
        .count();
    (instrumented, set.size() - instrumented)
}

impl Component for Timeline {
    type Props = Props;
    type Action = TimelineAction;
    type View = View;
    type Key = ChartKey;
    const CACHED: bool = true;

    fn key(props: &Props) -> ChartKey {
        ChartKey {
            phase: props.phase,
            capture: props.capture.clone(),
            viewport: props.viewport,
            instrumented: props.instrumented,
            pending: props.pending,
        }
    }

    /// With the focus. Over a frozen capture, `h`/`l` (or the arrows) select
    /// the first call of the column before or after on its row, `k` its
    /// caller and `j` its first callee, scrolling to it if it is off-screen.
    /// With no call selected, or the selected one out of view, any of them
    /// selects the call in the middle of the view instead. `esc` selects none.
    ///
    /// Over any capture, `+` (or `=`) and `-` zoom about the selected call (or
    /// the middle of the capture on screen), `z` fits the view to the selected call, `0`
    /// shows the whole capture, `H` and `L` scroll half a view, and `G` (or
    /// `end`) follows the newest time while recording. Each works out where
    /// the view goes from the last draw, and asks for that place.
    fn on_key(
        props: &Props,
        view: &View,
        key: crossterm::event::KeyEvent,
    ) -> Option<TimelineAction> {
        if !props.focused {
            return None;
        }
        let show = |viewport: Viewport| Some(TimelineAction::Show(viewport));
        let step = match key.code {
            KeyCode::Left | KeyCode::Char('h') => acquisition::Step::Left,
            KeyCode::Right | KeyCode::Char('l') => acquisition::Step::Right,
            KeyCode::Up | KeyCode::Char('k') => acquisition::Step::Up,
            KeyCode::Down | KeyCode::Char('j') => acquisition::Step::Down,
            KeyCode::Esc => return props.selected.map(|_| TimelineAction::ClearSelection),
            KeyCode::Char('0') => {
                return (props.viewport != Viewport::Fit)
                    .then_some(Viewport::Fit)
                    .and_then(show);
            }
            KeyCode::Char('G') | KeyCode::End if props.phase.is_recording() => {
                let per_column = view.resolved?.per_column;
                return (!props.following())
                    .then_some(Viewport::Follow { per_column })
                    .and_then(show);
            }
            code => return move_view(props, view.resolved?, code).and_then(show),
        };
        // Resolved here, against the props, so the action names the
        // call it selects and replays exactly.
        let call = stepped_call(props, view, step)?;
        let viewport = revealing(props, view, call);
        Some(TimelineAction::Select { call, viewport })
    }

    /// The lanes and the flame chart, leaving the axis's rows blank.
    ///
    /// NOTE: reads nothing but the [key](Timeline::key) and the area: it is
    /// cached on them.
    fn render(props: &Props, view: &mut View, frame: &mut ratatui::Frame, area: Rect) {
        // NOTE: computed rather than a `Percentage` beside a `Fill`, which the
        // layout solver does not hold to exactly.
        let lanes_height = area.height.saturating_sub(axis::HEIGHT) * 45 / 100;
        let [lanes_area, flame_area, axis_area] = ratatui::layout::Layout::vertical([
            ratatui::layout::Constraint::Length(lanes_height),
            ratatui::layout::Constraint::Fill(1),
            ratatui::layout::Constraint::Length(axis::HEIGHT),
        ])
        .areas(area);
        // One scale for the lanes and the flame chart, so they agree
        // column for column. It is placed on the track as it is with the
        // gutter at its widest; the lead is what the gutter has given way.
        let resolved = resolve(props, area);
        let (_, track) = split(area, gutter(resolved));
        let scale = resolved
            .zip(props.span())
            .and_then(|(resolved, (origin, _))| resolved.scale(origin));

        let (drawn, bands) = if shows_data(props, scale) {
            (
                draw_lanes(frame, props, lanes_area, track, resolved, scale),
                flame::draw(frame, flame_area, track, props, scale),
            )
        } else {
            let inner = lanes_frame(frame, props, lanes_area, resolved);
            let body = Rect {
                height: flame_area.bottom().saturating_sub(inner.y),
                ..inner
            };
            empty::draw(frame, body, props);
            (None, Vec::new())
        };

        let scale = drawn.and(scale);
        *view = View {
            resolved: scale.and(resolved),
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
    fn overlay(props: &Props, view: &View, frame: &mut ratatui::Frame, area: Rect) {
        if let (Some(scale), Some(call), Some((_, slot))) =
            (view.scale, props.selected, props.selected_call())
        {
            paint(frame.buffer_mut(), view, scale, call, slot);
        }
        axis::draw(
            frame,
            view.axis,
            view.track,
            props,
            view.scale,
            view.resolved,
        );
        if let (Some(resolved), Some(length)) = (view.resolved, props.length()) {
            scrollbar(frame.buffer_mut(), area, view.track, resolved, length);
        }
        if props.focused {
            accent(frame.buffer_mut(), area);
        }
    }
}

/// The colour of the frame round the pane that has the focus.
pub const FOCUS: ratatui::style::Color = ratatui::style::Color::Cyan;

/// Draw the top and bottom rows of the frame, its title included, in
/// [`FOCUS`].
fn accent(buffer: &mut ratatui::buffer::Buffer, area: Rect) {
    if area.height == 0 {
        return;
    }
    for y in [area.top(), area.bottom() - 1] {
        for x in area.left()..area.right() {
            buffer[(x, y)].set_fg(FOCUS);
        }
    }
}

/// Where the view goes for a zoom or a scroll key, from where it was drawn.
fn move_view(props: &Props, resolved: Resolved, code: KeyCode) -> Option<Viewport> {
    let half = i32::from((resolved.columns / 2).max(1));
    match code {
        KeyCode::Char('+') | KeyCode::Char('=') | KeyCode::Char('-') => {
            let zoom = if code == KeyCode::Char('-') {
                app::viewport::Zoom::Out
            } else {
                app::viewport::Zoom::In
            };
            // About the selected call's start; `zoom` falls back to the
            // middle of the capture on screen when that is off-screen.
            let about = props
                .selected_call()
                .and_then(|(_, slot)| props.offsets(slot))
                .map_or(resolved.end(), |(start, _)| start);
            Some(resolved.zoom(about, zoom, props.length()?))
        }
        KeyCode::Char('z') => {
            let (_, slot) = props.selected_call()?;
            Some(resolved.fit(props.offsets(slot)?))
        }
        KeyCode::Char('H') => Some(resolved.scroll(-half, props.length()?)),
        KeyCode::Char('L') => Some(resolved.scroll(half, props.length()?)),
        _ => None,
    }
    .filter(|&viewport| viewport != props.viewport)
}

/// The call a step from the selection lands on, in a frozen capture.
///
/// A selection on screen steps from itself; one scrolled out of sight steps to
/// the call nearest what is on screen instead. Before a draw there is no
/// screen, so it steps exactly.
fn stepped_call(
    props: &Props,
    view: &View,
    step: acquisition::Step,
) -> Option<acquisition::CallRef> {
    let capture = props.capture.as_ref().filter(|c| c.is_frozen())?;
    let calls = capture.calls();
    let bands = bands(capture);
    let (Some(resolved), Some((origin, _))) = (view.resolved, props.span()) else {
        return calls.step(&bands, props.selected, step, acquisition::Grid::EXACT);
    };
    let nanos = |d: Duration| origin + d.as_nanos() as acquisition::Nanos;
    let shown = (
        nanos(resolved.first()),
        nanos(resolved.end()).saturating_sub(1),
    );
    let in_view = props
        .selected_call()
        .is_some_and(|(_, slot)| slot.start <= shown.1 && slot.end >= shown.0);
    if in_view {
        let grid = acquisition::Grid {
            origin,
            width: resolved.per_column.as_nanos() as acquisition::Nanos,
        };
        calls.step(&bands, props.selected, step, grid)
    } else {
        // Start from what is on screen, not from the start of the capture or a
        // call scrolled out of sight.
        calls.near(&bands, props.selected, shown)
    }
}

/// Where to scroll to show `call`, if it is not already shown.
fn revealing(props: &Props, view: &View, call: acquisition::CallRef) -> Option<Viewport> {
    let resolved = view.resolved?;
    let slot = *props.capture.as_ref()?.calls().call(call)?;
    props.offsets(slot).and_then(|span| resolved.reveal(span))
}

/// The view resolved onto the track of an `area` with the gutter at its
/// widest, if there is a capture to show and room to show it.
fn resolve(props: &Props, area: Rect) -> Option<Resolved> {
    let columns = area.width.saturating_sub(GUTTER_MAX);
    props
        .length()
        .filter(|_| props.phase != Phase::Detached && columns > 0)
        .map(|length| props.viewport.resolve(length, columns).led(RAMP))
}

/// Whether there is anything to draw in the lanes and the flame chart: a
/// capture with something in it, and room on the track to draw it.
fn shows_data(props: &Props, scale: Option<acquisition::TimeScale>) -> bool {
    let filled = props.capture.as_ref().is_some_and(|c| !c.is_empty());
    filled && scale.is_some() && props.phase != Phase::Detached
}

/// The lanes' frame and title. Returns the area inside it.
///
/// NOTE: the top border is drawn with or without lanes, so the focus always
/// has a frame to show on.
fn lanes_frame(
    frame: &mut ratatui::Frame,
    props: &Props,
    area: Rect,
    resolved: Option<Resolved>,
) -> Rect {
    let block = ratatui::widgets::Block::default()
        .borders(ratatui::widgets::Borders::TOP)
        .title(title(props, resolved));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    inner
}

/// The lanes' frame and title, and the lanes inside it on `scale` over a
/// footer with their legend. Returns the rows the lanes took.
fn draw_lanes(
    frame: &mut ratatui::Frame,
    props: &Props,
    area: Rect,
    track: Rect,
    resolved: Option<Resolved>,
    scale: Option<acquisition::TimeScale>,
) -> Option<Rect> {
    let inner = lanes_frame(frame, props, area, resolved);
    // NOTE: the footer is the last row, and only when a lane is left above it.
    let footer = (inner.height >= 2).then(|| Rect {
        y: inner.bottom() - 1,
        height: 1,
        ..inner
    });
    let rows = Rect {
        height: inner.height - footer.map_or(0, |f| f.height),
        ..inner
    };
    let (capture, scale) = props.capture.as_ref().zip(scale)?;
    let drawn = lanes::draw(frame.buffer_mut(), rows, track, capture, scale);
    if let Some(footer) = footer.filter(|_| drawn) {
        frame.render_widget(lanes::legend(), footer);
    }
    drawn.then_some(rows)
}

/// The bottom border as a scrollbar: the whole capture across the track, and
/// the part in view drawn heavier.
fn scrollbar(
    buffer: &mut ratatui::buffer::Buffer,
    area: Rect,
    track: Rect,
    resolved: Resolved,
    length: Duration,
) {
    if area.height == 0 || track.width == 0 {
        return;
    }
    let length = length.as_nanos() as u64;
    let Some(whole) = acquisition::TimeScale::new((0, length), track.width) else {
        return;
    };
    let (start, end) = (
        resolved.first().as_nanos() as u64,
        resolved.end().as_nanos() as u64,
    );
    if start > length {
        return;
    }
    let (from, to) = (
        whole.column_of(start),
        whole.column_of(end.saturating_sub(1)),
    );
    let y = area.bottom() - 1;
    for column in from..=to {
        buffer[(track.x + column, y)].set_symbol("━");
    }
}

fn title(props: &Props, resolved: Option<Resolved>) -> String {
    // As many decimals as tell one column from the next.
    let decimals = match resolved.map(|r| r.per_column) {
        Some(w) if w < Duration::from_micros(1) => 9,
        Some(w) if w < Duration::from_millis(1) => 6,
        Some(w) if w < Duration::from_millis(10) => 3,
        _ => 2,
    };
    let at = |d: Duration| format!("{:.decimals$}s", d.as_secs_f64());
    let place = match (resolved, props.length()) {
        (Some(r), Some(length)) => {
            format!(
                " · {}–{} of {}",
                at(r.first()),
                at(r.end().min(length)),
                at(length)
            )
        }
        _ => String::new(),
    };
    match (&props.capture, props.phase) {
        (_, Phase::Detached) => " Threads ".to_string(),
        (Some(c), Phase::Recording { .. }) => {
            format!(" Threads · recording capture {}{place} ", c.id())
        }
        (Some(c), _) => format!(" Threads · capture {}, frozen{place} ", c.id()),
        (None, _) => " Threads ".to_string(),
    }
}

/// A thread's label in the gutter, in at most `room` characters: its id and
/// its name if the capture has one, otherwise `tid` and its id. A label too
/// long for the room loses characters from its end, and ends in `…`.
///
/// ```
/// use flambe_acquisition::{CaptureMeta, ProbeCost, Recorder, ThreadId};
/// use flambe_tui::timeline::label;
///
/// # let mut recorder = Recorder::new(CaptureMeta {
/// #     pid: 1, backend: std::sync::Arc::from("test"), started_at: 0, frozen_at: None,
/// #     wall_clock_unix_nanos: None, probe_cost: ProbeCost::UNKNOWN,
/// #     instrumented: rpds::VectorSync::new_sync(),
/// # });
/// recorder.see_thread(ThreadId(5379), 0, Some("tokio-runtime-worker"), false);
/// recorder.see_thread(ThreadId(7171), 0, None, false);
/// let capture = recorder.snapshot();
///
/// assert_eq!(label(&capture, ThreadId(5379), 28), "5379 tokio-runtime-worker");
/// assert_eq!(label(&capture, ThreadId(5379), 10), "5379 toki…");
/// assert_eq!(label(&capture, ThreadId(7171), 10), "tid 7171");
/// ```
pub fn label(capture: &acquisition::Capture, id: acquisition::ThreadId, room: u16) -> String {
    let text = capture
        .thread(id)
        .and_then(|t| t.name)
        .and_then(|sym| capture.string(sym))
        .map_or_else(|| format!("tid {id}"), |name| format!("{id} {name}"));
    let room = usize::from(room);
    if text.chars().count() <= room {
        return text;
    }
    let mut cut: String = text.chars().take(room.saturating_sub(1)).collect();
    if room > 0 {
        cut.push('…');
    }
    cut
}

/// The gutter's width for a view: [`GUTTER_MAX`], less what it has given way.
pub fn gutter(resolved: Option<Resolved>) -> u16 {
    GUTTER_MAX - resolved.map_or(0, |r| r.lead.min(RAMP))
}

/// Split an area into a gutter `gutter` wide and the track.
///
/// The track is empty when the area is no wider than the gutter.
pub fn split(area: Rect, gutter: u16) -> (Rect, Rect) {
    let gutter = gutter.min(area.width);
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
pub fn columns_of(scale: acquisition::TimeScale, slot: acquisition::Slot) -> Option<(u16, u16)> {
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
pub fn paint(
    buffer: &mut ratatui::buffer::Buffer,
    view: &View,
    scale: acquisition::TimeScale,
    call: acquisition::CallRef,
    slot: acquisition::Slot,
) {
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
                buffer[(x, y)].set_bg(ratatui::style::Color::DarkGray);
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
            buffer[(x, y)]
                .modifier
                .insert(ratatui::style::Modifier::REVERSED);
        }
    }
}

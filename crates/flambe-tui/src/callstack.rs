//! The call-stack tab, beside the symbol browser: the distinct stacks that
//! reached the selected call's function, most common first, each with how
//! many of its calls came that way, and an `X` beside the callers in the
//! instrumented set.
//!
//! The second of the two ways to choose what to instrument (docs/design.md
//! §5): "this call is slow, how did we get here?" Callers nobody instrumented
//! are listed, since they are what there is to choose from. `i` instruments
//! the selected frame, or every frame of a range picked with `J` and `K` as in
//! the browser, and `I` the whole of the selected frame's stack.

use crossterm::event::KeyCode;
use ratatui::text::Line;

use flambe_app as app;

use app::{CallStack, FrameRef, Intent};

use crate::{
    browser::{Batch, Mark, toggle_batch},
    component::Component,
    timeline::FOCUS,
};

pub struct CallStackTab;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Props {
    /// How the selected call was reached, or `None` with no call selected.
    pub stack: Option<CallStack>,
    pub instrumented: rpds::HashTrieMapSync<app::Function, app::Probe>,
    /// The keys come here.
    pub focused: bool,
}

impl Props {
    /// The selected frame's place in the instrumented set, with its address,
    /// or `None` if it cannot be instrumented.
    fn selected_mark(&self) -> Option<(u64, Mark)> {
        self.mark(self.stack.as_ref()?.selected_frame()?)
    }

    /// A frame's place in the instrumented set, with its address, or `None` if
    /// it cannot be instrumented.
    fn mark(&self, frame: &app::callstack::Frame) -> Option<(u64, Mark)> {
        let function = frame.function.as_ref()?;
        Some((frame.address?, Mark::of(&self.instrumented, function)))
    }
}

/// Layout from the last draw.
#[derive(Debug, Default)]
pub struct View {
    /// The first row shown. Moves only as far as keeps the selection in view.
    pub top: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallStackAction {
    /// A frame, or none, dropping any range.
    Select(Option<FrameRef>),
    /// A frame, with the range from its anchor to here.
    Extend(FrameRef),
    Instrument(u64),
    Uninstrument(u64),
    InstrumentAll(Vec<u64>),
    UninstrumentAll(Vec<u64>),
}

impl From<CallStackAction> for Intent {
    fn from(action: CallStackAction) -> Intent {
        match action {
            CallStackAction::Select(Some(FrameRef { stack, frame })) => Intent::SelectFrame {
                stack,
                frame,
                extend: false,
            },
            CallStackAction::Extend(FrameRef { stack, frame }) => Intent::SelectFrame {
                stack,
                frame,
                extend: true,
            },
            CallStackAction::Select(None) => Intent::ClearFrame,
            CallStackAction::Instrument(address) => Intent::Instrument { address },
            CallStackAction::Uninstrument(address) => Intent::Uninstrument { address },
            CallStackAction::InstrumentAll(addresses) => Intent::InstrumentAll { addresses },
            CallStackAction::UninstrumentAll(addresses) => Intent::UninstrumentAll { addresses },
        }
    }
}

impl Component for CallStackTab {
    type Props = Props;
    type Action = CallStackAction;
    type View = View;
    type Key = ();

    /// Cheap: the stack was built when the call was selected, and is shared.
    fn props(model: &app::Model) -> Props {
        Props {
            stack: model.call_stack.clone(),
            instrumented: model.instrumented.clone(),
            focused: model.focus == app::Pane::CallStack,
        }
    }

    fn key(_: &Props) {}

    /// Only with the focus.
    fn on_key(props: &Props, _: &View, key: crossterm::event::KeyEvent) -> Option<CallStackAction> {
        if !props.focused {
            return None;
        }
        let stack = props.stack.as_ref()?;
        // NOTE: as in the browser, only a one-frame move extends a range, so
        // a batch is always picked a frame at a time.
        let shift = key
            .modifiers
            .contains(crossterm::event::KeyModifiers::SHIFT);
        let select = |step: Step| moved(stack, step).map(|at| CallStackAction::Select(Some(at)));
        let extend = |step: Step| moved(stack, step).map(CallStackAction::Extend);
        match key.code {
            KeyCode::Down if shift => extend(Step::Next),
            KeyCode::Up if shift => extend(Step::Previous),
            KeyCode::Char('j') | KeyCode::Down => select(Step::Next),
            KeyCode::Char('k') | KeyCode::Up => select(Step::Previous),
            KeyCode::Char('J') => extend(Step::Next),
            KeyCode::Char('K') => extend(Step::Previous),
            KeyCode::Char('}') => select(Step::NextStack),
            KeyCode::Char('{') => select(Step::PreviousStack),
            KeyCode::Home => select(Step::First),
            KeyCode::End => select(Step::Last),
            KeyCode::Esc => stack.selected.map(|_| CallStackAction::Select(None)),
            KeyCode::Char('i') => toggle(props),
            KeyCode::Char('I') => toggle_stack(props),
            _ => None,
        }
    }

    fn render(
        props: &Props,
        view: &mut View,
        frame: &mut ratatui::Frame,
        area: ratatui::layout::Rect,
    ) {
        use ratatui::style::Stylize;

        let title = match &props.stack {
            Some(stack) => format!(" Call stack · {} ", stack.function),
            None => " Call stack ".to_string(),
        };
        let mut block = ratatui::widgets::Block::default()
            .borders(ratatui::widgets::Borders::ALL)
            .title(title);
        if props.focused {
            block = block.border_style(ratatui::style::Style::default().fg(FOCUS));
        }
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let Some(stack) = &props.stack else {
            let message = "Select a call in the flame chart to see how it was reached.";
            frame.render_widget(ratatui::widgets::Paragraph::new(message).dim(), inner);
            return;
        };
        let [summary, list] = ratatui::layout::Layout::vertical([
            ratatui::layout::Constraint::Length(1),
            ratatui::layout::Constraint::Min(0),
        ])
        .areas(inner);
        frame.render_widget(
            ratatui::widgets::Paragraph::new(summary_line(stack)).dim(),
            summary,
        );
        draw_rows(props, stack, view, frame, list);
    }
}

/// A move of the frame selection.
#[derive(Debug, Clone, Copy)]
enum Step {
    Next,
    Previous,
    /// The first frame of the next stack that has any.
    NextStack,
    /// The first frame of the stack before, or of this one when the
    /// selection is further down it.
    PreviousStack,
    First,
    Last,
}

/// The frame a move ends on, or `None` if it goes nowhere. With nothing
/// selected, moving down selects the first frame and up the last.
fn moved(stack: &CallStack, step: Step) -> Option<FrameRef> {
    // A walk over one function's stacks, built when its call was
    // selected; it does not grow with the capture.
    let frames: Vec<FrameRef> = stack.frames().map(|(at, _)| at).collect();
    let here = stack
        .selected
        .and_then(|at| frames.iter().position(|&f| f == at));
    let next = match (step, here) {
        (Step::First, _) | (Step::Next | Step::NextStack, None) => frames.first(),
        (Step::Last, _) | (Step::Previous, None) => frames.last(),
        (Step::PreviousStack, None) => frames.iter().rfind(|f| f.frame == 0),
        (Step::Next, Some(here)) => frames.get(here + 1),
        (Step::Previous, Some(here)) => here.checked_sub(1).and_then(|i| frames.get(i)),
        // A stack begins at its frame 0. So the nearest one before
        // here is this stack's start, or with the selection on it, the start
        // of the stack before.
        (Step::NextStack, Some(here)) => frames[here + 1..].iter().find(|f| f.frame == 0),
        (Step::PreviousStack, Some(here)) => frames[..here].iter().rfind(|f| f.frame == 0),
    }?;
    (Some(*next) != stack.selected).then_some(*next)
}

/// `i`: instrument the selected frame's function, or uninstrument it. Nothing
/// for a frame whose function's start is not known, or while a change to it is
/// already on its way. With a range, the same for all of it, as one batch.
fn toggle(props: &Props) -> Option<CallStackAction> {
    let stack = props.stack.as_ref()?;
    if let Some(range) = stack.range() {
        let len = range.end() - range.start() + 1;
        let frames = stack.frames().skip(*range.start()).take(len);
        return toggle_frames(props, frames.map(|(_, f)| f));
    }
    match props.selected_mark()? {
        (address, Mark::Off) => Some(CallStackAction::Instrument(address)),
        (address, Mark::On | Mark::Waiting | Mark::Chosen) => {
            Some(CallStackAction::Uninstrument(address))
        }
        (_, Mark::Adding | Mark::Removing) => None,
    }
}

/// `I`: the same for every frame of the selected frame's stack, as one batch.
fn toggle_stack(props: &Props) -> Option<CallStackAction> {
    let stack = props.stack.as_ref()?;
    let way = stack.ways.get(stack.selected?.stack)?;
    toggle_frames(props, way.frames.iter().flat_map(|f| f.iter()))
}

/// Toggle these frames' functions as one batch: see [`toggle_batch`]. Frames
/// that cannot be instrumented are left out, and a function listed twice, such
/// as by recursion or by two stacks, is counted once.
fn toggle_frames<'a>(
    props: &Props,
    frames: impl Iterator<Item = &'a app::callstack::Frame>,
) -> Option<CallStackAction> {
    let mut functions: Vec<(u64, Mark)> = Vec::new();
    for (address, mark) in frames.filter_map(|f| props.mark(f)) {
        if functions.iter().all(|&(a, _)| a != address) {
            functions.push((address, mark));
        }
    }
    Some(match toggle_batch(&functions)? {
        Batch::Instrument(addresses) => CallStackAction::InstrumentAll(addresses),
        Batch::Uninstrument(addresses) => CallStackAction::UninstrumentAll(addresses),
    })
}

/// How many ways, how many calls in all, and how many frames a range holds.
fn summary_line(stack: &CallStack) -> Line<'static> {
    let calls: u64 = stack.ways.iter().map(|w| w.calls).sum();
    let ways = match stack.ways.len() {
        1 => "1 way".to_string(),
        n => format!("{n} ways"),
    };
    let mut line = format!("reached {ways} · {calls} calls");
    if let Some(range) = stack.range() {
        line.push_str(&format!(" · {} selected", range.count()));
    }
    Line::from(line)
}

/// One line of the list.
enum Row<'a> {
    /// A stack's header.
    Way(&'a app::callstack::Way),
    Frame(FrameRef),
}

/// Each stack's header, then its frames, scrolled so the selection is in
/// view.
fn draw_rows(
    props: &Props,
    stack: &CallStack,
    view: &mut View,
    frame: &mut ratatui::Frame,
    area: ratatui::layout::Rect,
) {
    let rows = rows(stack);
    let height = usize::from(area.height);
    scroll_to_selection(view, stack, &rows, height);
    let total: u64 = stack.ways.iter().map(|w| w.calls).sum();
    let ranged = ranged(stack);
    let lines: Vec<Line> = rows
        .iter()
        .skip(view.top)
        .take(height)
        .map(|row| match row {
            Row::Way(way) => way_line(way, total),
            Row::Frame(at) => shaded_frame_line(props, stack, *at, &ranged),
        })
        .collect();
    frame.render_widget(ratatui::widgets::Paragraph::new(lines), area);
}

/// Every line of the list: each stack's header, then its frames.
fn rows(stack: &CallStack) -> Vec<Row<'_>> {
    stack
        .ways
        .iter()
        .enumerate()
        .flat_map(|(index, way)| {
            let frames = way.frames.as_ref().map_or(0, |f| f.len());
            std::iter::once(Row::Way(way)).chain((0..frames).map(move |frame| {
                Row::Frame(FrameRef {
                    stack: index,
                    frame,
                })
            }))
        })
        .collect()
}

/// Scroll `view` the least that brings the selected frame, and the rows that
/// come with it, into the `height` rows on screen.
fn scroll_to_selection(view: &mut View, stack: &CallStack, rows: &[Row], height: usize) {
    let selected = stack.selected.and_then(|at| {
        rows.iter()
            .position(|row| matches!(row, Row::Frame(f) if *f == at))
    });
    if let Some(selected) = selected {
        // A stack's first frame brings its header into view with it.
        let first = if stack.selected.is_some_and(|at| at.frame == 0) {
            selected - 1
        } else {
            selected
        };
        // And the last frame brings the rows after it, which are the
        // headers of stacks with no frames to select.
        let last = if stack.frames().last().map(|(at, _)| at) == stack.selected {
            rows.len() - 1
        } else {
            selected
        };
        if first < view.top {
            view.top = first;
        } else if last >= view.top + height {
            view.top = last + 1 - height;
        }
    }
    view.top = view.top.min(rows.len().saturating_sub(height));
}

/// The frames in the selected range, if there is one.
fn ranged(stack: &CallStack) -> Vec<FrameRef> {
    let Some(range) = stack.range() else {
        return Vec::new();
    };
    let len = range.end() - range.start() + 1;
    stack
        .frames()
        .skip(*range.start())
        .take(len)
        .map(|(at, _)| at)
        .collect()
}

/// A frame's line, reversed if it is selected and shaded if it is in the
/// range.
fn shaded_frame_line(
    props: &Props,
    stack: &CallStack,
    at: FrameRef,
    ranged: &[FrameRef],
) -> Line<'static> {
    let line = frame_line(props, stack, at);
    if Some(at) == stack.selected {
        line.style(
            ratatui::style::Style::default().add_modifier(ratatui::style::Modifier::REVERSED),
        )
    } else if ranged.contains(&at) {
        // Shaded as the browser shades its range.
        line.style(ratatui::style::Style::default().bg(ratatui::style::Color::DarkGray))
    } else {
        line
    }
}

/// A stack's header: its calls, their share of all of them, and whether the
/// selected call is one.
fn way_line(way: &app::callstack::Way, total: u64) -> Line<'static> {
    use ratatui::style::Stylize;

    let share = match way.calls * 100 / total.max(1) {
        0 if way.calls > 0 => "<1%".to_string(),
        percent => format!("{percent}%"),
    };
    let mut spans =
        vec![ratatui::text::Span::raw(format!("─ {} calls · {share}", way.calls)).bold()];
    if way.frames.is_none() {
        spans.push(ratatui::text::Span::raw(" · stack not captured").dim());
    }
    if way.this_call {
        spans.push(ratatui::text::Span::raw(" · this call").fg(FOCUS));
    }
    Line::from(spans)
}

/// A caller: its mark and its name, dim if it cannot be instrumented.
fn frame_line(props: &Props, stack: &CallStack, at: FrameRef) -> Line<'static> {
    use ratatui::style::Stylize;

    let Some(f) = stack.frame(at) else {
        return Line::default();
    };
    match props.mark(f) {
        Some((_, mark)) => Line::from(format!(" {}  {}", mark.symbol(), f.name)),
        None => Line::from(format!("    {}", f.name)).dim(),
    }
}

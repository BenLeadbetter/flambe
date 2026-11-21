//! The call-stack tab, beside the symbol browser: the distinct stacks that
//! reached the selected call's function, most common first, each with how
//! many of its calls came that way, and an `X` beside the callers in the
//! instrumented set.
//!
//! The second of the two ways to choose what to instrument (docs/design.md
//! §5): "this call is slow, how did we get here?" Callers nobody instrumented
//! are listed, since they are what there is to choose from. `i` instruments
//! the selected frame, and `I` the whole of its stack.

use crossterm::event::{KeyCode, KeyEvent};
use flambe_app::callstack::Way;
use flambe_app::{CallStack, FrameRef, Intent, Model, Pane, Probe};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use rpds::HashTrieMapSync;

use crate::browser::{Batch, Mark, toggle_batch};
use crate::component::Component;
use crate::timeline::FOCUS;

pub struct CallStackTab;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Props {
    /// How the selected call was reached, or `None` with no call selected.
    pub stack: Option<CallStack>,
    pub instrumented: HashTrieMapSync<u64, Probe>,
    /// The keys come here.
    pub focused: bool,
}

impl Props {
    /// The selected frame's place in the instrumented set, with its address,
    /// or `None` if it cannot be instrumented.
    fn selected_mark(&self) -> Option<(u64, Mark)> {
        let address = self.stack.as_ref()?.selected_frame()?.address?;
        Some((address, Mark::of(&self.instrumented, address)))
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
    Select(Option<FrameRef>),
    Instrument(u64),
    Uninstrument(u64),
    InstrumentAll(Vec<u64>),
    UninstrumentAll(Vec<u64>),
}

impl From<CallStackAction> for Intent {
    fn from(action: CallStackAction) -> Intent {
        match action {
            CallStackAction::Select(Some(FrameRef { stack, frame })) => {
                Intent::SelectFrame { stack, frame }
            }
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
    fn props(model: &Model) -> Props {
        Props {
            stack: model.call_stack.clone(),
            instrumented: model.instrumented.clone(),
            focused: model.focus == Pane::CallStack,
        }
    }

    fn key(_: &Props) {}

    /// Only with the focus.
    fn on_key(props: &Props, _: &View, key: KeyEvent) -> Option<CallStackAction> {
        if !props.focused {
            return None;
        }
        let stack = props.stack.as_ref()?;
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => step(stack, Step::Next),
            KeyCode::Char('k') | KeyCode::Up => step(stack, Step::Previous),
            KeyCode::Char('J') => step(stack, Step::NextStack),
            KeyCode::Char('K') => step(stack, Step::PreviousStack),
            KeyCode::Home => step(stack, Step::First),
            KeyCode::End => step(stack, Step::Last),
            KeyCode::Esc => stack.selected.map(|_| CallStackAction::Select(None)),
            KeyCode::Char('i') => toggle(props),
            KeyCode::Char('I') => toggle_stack(props),
            _ => None,
        }
    }

    fn render(props: &Props, view: &mut View, frame: &mut Frame, area: Rect) {
        let title = match &props.stack {
            Some(stack) => format!(" Call stack · {} ", stack.function),
            None => " Call stack ".to_string(),
        };
        let mut block = Block::default().borders(Borders::ALL).title(title);
        if props.focused {
            block = block.border_style(Style::default().fg(FOCUS));
        }
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let Some(stack) = &props.stack else {
            let message = "Select a call in the flame chart to see how it was reached.";
            frame.render_widget(Paragraph::new(message).dim(), inner);
            return;
        };
        let [summary, list] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(inner);
        frame.render_widget(Paragraph::new(summary_line(stack)).dim(), summary);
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

/// The selection a move ends on, or `None` if it goes nowhere. With nothing
/// selected, moving down selects the first frame and up the last.
fn step(stack: &CallStack, step: Step) -> Option<CallStackAction> {
    // NOTE: a walk over one function's stacks, built when its call was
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
        // NOTE: a stack begins at its frame 0. So the nearest one before
        // here is this stack's start, or with the selection on it, the start
        // of the stack before.
        (Step::NextStack, Some(here)) => frames[here + 1..].iter().find(|f| f.frame == 0),
        (Step::PreviousStack, Some(here)) => frames[..here].iter().rfind(|f| f.frame == 0),
    }?;
    (Some(*next) != stack.selected).then_some(CallStackAction::Select(Some(*next)))
}

/// `i`: instrument the selected frame's function, or uninstrument it. Nothing
/// for a frame whose function's start is not known, or while a change to it is
/// already on its way.
fn toggle(props: &Props) -> Option<CallStackAction> {
    match props.selected_mark()? {
        (address, Mark::Off) => Some(CallStackAction::Instrument(address)),
        (address, Mark::On) => Some(CallStackAction::Uninstrument(address)),
        (_, Mark::Adding | Mark::Removing) => None,
    }
}

/// `I`: the same for every frame of the selected frame's stack, as one batch.
/// See [`toggle_batch`]. Frames that cannot be instrumented are left out, and
/// a function the stack lists twice, such as by recursion, is counted once.
fn toggle_stack(props: &Props) -> Option<CallStackAction> {
    let stack = props.stack.as_ref()?;
    let way = stack.ways.get(stack.selected?.stack)?;
    let mut functions: Vec<(u64, Mark)> = Vec::new();
    for address in way
        .frames
        .iter()
        .flat_map(|f| f.iter())
        .filter_map(|f| f.address)
    {
        if functions.iter().all(|&(a, _)| a != address) {
            functions.push((address, Mark::of(&props.instrumented, address)));
        }
    }
    Some(match toggle_batch(&functions)? {
        Batch::Instrument(addresses) => CallStackAction::InstrumentAll(addresses),
        Batch::Uninstrument(addresses) => CallStackAction::UninstrumentAll(addresses),
    })
}

/// How many ways, and how many calls in all.
fn summary_line(stack: &CallStack) -> Line<'static> {
    let calls: u64 = stack.ways.iter().map(|w| w.calls).sum();
    let ways = match stack.ways.len() {
        1 => "1 way".to_string(),
        n => format!("{n} ways"),
    };
    Line::from(format!("reached {ways} · {calls} calls"))
}

/// One line of the list.
enum Row<'a> {
    /// A stack's header.
    Way(&'a Way),
    Frame(FrameRef),
}

/// Each stack's header, then its frames, scrolled so the selection is in
/// view.
fn draw_rows(props: &Props, stack: &CallStack, view: &mut View, frame: &mut Frame, area: Rect) {
    let total: u64 = stack.ways.iter().map(|w| w.calls).sum();
    let rows: Vec<Row> = stack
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
        .collect();

    let height = usize::from(area.height);
    let selected = stack.selected.and_then(|at| {
        rows.iter()
            .position(|row| matches!(row, Row::Frame(f) if *f == at))
    });
    if let Some(selected) = selected {
        // NOTE: a stack's first frame brings its header into view with it.
        let first = if stack.selected.is_some_and(|at| at.frame == 0) {
            selected - 1
        } else {
            selected
        };
        // NOTE: and the last frame brings the rows after it, which are the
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

    let lines: Vec<Line> = rows
        .iter()
        .skip(view.top)
        .take(height)
        .map(|row| match row {
            Row::Way(way) => way_line(way, total),
            Row::Frame(at) => {
                let line = frame_line(props, stack, *at);
                if Some(*at) == stack.selected {
                    line.style(Style::default().add_modifier(Modifier::REVERSED))
                } else {
                    line
                }
            }
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), area);
}

/// A stack's header: its calls, their share of all of them, and whether the
/// selected call is one.
fn way_line(way: &Way, total: u64) -> Line<'static> {
    let share = match way.calls * 100 / total.max(1) {
        0 if way.calls > 0 => "<1%".to_string(),
        percent => format!("{percent}%"),
    };
    let mut spans = vec![Span::raw(format!("─ {} calls · {share}", way.calls)).bold()];
    if way.frames.is_none() {
        spans.push(Span::raw(" · stack not captured").dim());
    }
    if way.this_call {
        spans.push(Span::raw(" · this call").fg(FOCUS));
    }
    Line::from(spans)
}

/// A caller: its mark and its name, dim if it cannot be instrumented.
fn frame_line(props: &Props, stack: &CallStack, at: FrameRef) -> Line<'static> {
    let Some(f) = stack.frame(at) else {
        return Line::default();
    };
    match f.address {
        Some(address) => {
            let mark = Mark::of(&props.instrumented, address);
            Line::from(format!(" {}  {}", mark.symbol(), f.name))
        }
        None => Line::from(format!("    {}", f.name)).dim(),
    }
}

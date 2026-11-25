//! The symbol browser: every function in the target's executable, filtered as
//! you type, with an `X` beside the ones in the instrumented set. `I` lists
//! only those.
//!
//! The first of the two ways to choose what to instrument (docs/design.md §5).
//!
//! A target can have hundreds of thousands of functions, so the props never
//! hold a row each. They hold [`Rows`], an index into the function list, and
//! a draw builds only the rows that fit on screen.

use std::ops::RangeInclusive;
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyModifiers};
use ratatui::layout::Constraint;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use flambe_acquisition as acquisition;
use flambe_app as app;

use app::Intent;

use crate::{
    component::{Component, one_line},
    timeline::FOCUS,
};

pub struct SymbolBrowser;

/// Where the list stands.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Status {
    #[default]
    NotAttached,
    Loading,
    Failed(Arc<str>),
    Loaded,
}

/// One function's place in the instrumented set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Off,
    /// Asked for, not yet on the target.
    Adding,
    On,
    /// Waiting for its module to load: instrumented, as far as a toggle goes.
    Waiting,
    /// Chosen with no process: it goes on as the next launch starts.
    Chosen,
    /// Asked to come off, not yet off.
    Removing,
}

impl Mark {
    /// `function`'s place in the instrumented set.
    pub fn of(
        instrumented: &rpds::HashTrieMapSync<app::Function, app::Probe>,
        function: &app::Function,
    ) -> Mark {
        match instrumented.get(function) {
            None => Mark::Off,
            Some(app::Probe::Chosen) => Mark::Chosen,
            Some(app::Probe::Adding) => Mark::Adding,
            Some(app::Probe::On(_)) => Mark::On,
            Some(app::Probe::Waiting(_)) => Mark::Waiting,
            Some(app::Probe::Removing(_)) => Mark::Removing,
        }
    }

    /// Whether it is in the set and staying: `i` takes it out.
    pub fn is_on(self) -> bool {
        matches!(self, Mark::On | Mark::Waiting | Mark::Chosen)
    }

    /// The column that shows it: `X` for on, `x` chosen to go on at the next
    /// launch, `~` waiting for its module, `+` and `-` on the way in and out.
    pub fn symbol(self) -> &'static str {
        match self {
            Mark::Off => " ",
            Mark::Adding => "+",
            Mark::On => "X",
            Mark::Waiting => "~",
            Mark::Chosen => "x",
            Mark::Removing => "-",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub name: Arc<str>,
    pub address: u64,
    pub mark: Mark,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Props {
    pub status: Status,
    /// The executable the functions are from.
    pub module: Option<Arc<str>>,
    pub filter: Arc<str>,
    /// Only the instrumented set is listed.
    pub only_instrumented: bool,
    pub editing: bool,
    /// The keys come here.
    pub focused: bool,
    /// The functions listed, in list order.
    pub rows: Rows,
    /// A scan for the filter is still running: the rows are what the last
    /// filter showed, or the first of what this one does.
    pub pending: bool,
    pub selected: Option<u64>,
    /// Where a range of selected functions began.
    pub anchor: Option<u64>,
    /// How many functions there are before filtering.
    pub total: usize,
}

impl Props {
    /// The selected row's index in [`Props::rows`].
    pub fn selected_index(&self) -> Option<usize> {
        self.rows.position(self.selected?)
    }

    /// The rows from the anchor to the selected one, in order: the functions
    /// `i` acts on together. `None` with no range, or with an end not listed.
    pub fn range(&self) -> Option<RangeInclusive<usize>> {
        let anchor = self.rows.position(self.anchor?)?;
        let selected = self.selected_index()?;
        Some(anchor.min(selected)..=anchor.max(selected))
    }
}

/// The browser's rows, as an index rather than a row each: the function list,
/// which of it is listed, and the instrumented set to mark it with.
///
/// Three shared values, so it is cheap to build, clone and compare whatever
/// the size of the target. A [`Row`] is built when it is asked for, which a
/// draw does only for the rows on screen.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Rows {
    functions: Option<acquisition::FunctionList>,
    shown: app::browser::Shown,
    instrumented: rpds::HashTrieMapSync<app::Function, app::Probe>,
}

impl Rows {
    pub fn new(
        functions: acquisition::FunctionList,
        shown: app::browser::Shown,
        instrumented: rpds::HashTrieMapSync<app::Function, app::Probe>,
    ) -> Rows {
        Rows {
            functions: Some(functions),
            shown,
            instrumented,
        }
    }

    pub fn len(&self) -> usize {
        self.functions
            .as_ref()
            .map_or(0, |functions| self.shown.len(functions.len()))
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The row at `index`.
    pub fn get(&self, index: usize) -> Option<Row> {
        let functions = self.functions.as_ref()?;
        let entry = &functions.entries()[self.shown.entry(index, functions.len())?];
        Some(Row {
            name: Arc::clone(&entry.name),
            address: entry.address,
            mark: Mark::of(
                &self.instrumented,
                &app::Function::listed(functions, entry.address),
            ),
        })
    }

    /// The index of the row for the function at `address`, by binary search.
    pub fn position(&self, address: u64) -> Option<usize> {
        self.shown.row(self.functions.as_ref()?.position(address)?)
    }

    /// Up to `count` rows from `top` down: what a draw shows.
    pub fn window(&self, top: usize, count: usize) -> impl Iterator<Item = Row> + '_ {
        (top..top.saturating_add(count)).map_while(|index| self.get(index))
    }
}

/// Layout from the last draw.
#[derive(Debug, Default)]
pub struct View {
    /// How many rows of the list fit: what a page key moves by.
    pub height: u16,
    /// The first row shown. Moves only as far as keeps the selection in view.
    pub top: usize,
    pub spinner: throbber_widgets_tui::ThrobberState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserAction {
    /// With `extend`, from the range's anchor to here.
    Select {
        address: u64,
        extend: bool,
    },
    Instrument(u64),
    Uninstrument(u64),
    InstrumentAll(Vec<u64>),
    UninstrumentAll(Vec<u64>),
    SetFilter(Arc<str>),
    FilterInstrumented(bool),
    EditFilter(bool),
    Copy(Arc<str>),
}

impl From<BrowserAction> for Intent {
    fn from(action: BrowserAction) -> Intent {
        match action {
            BrowserAction::Select { address, extend } => Intent::SelectFunction { address, extend },
            BrowserAction::Instrument(address) => Intent::Instrument { address },
            BrowserAction::Uninstrument(address) => Intent::Uninstrument { address },
            BrowserAction::InstrumentAll(addresses) => Intent::InstrumentAll { addresses },
            BrowserAction::UninstrumentAll(addresses) => Intent::UninstrumentAll { addresses },
            BrowserAction::SetFilter(text) => Intent::SetFilter {
                text: text.to_string(),
            },
            BrowserAction::FilterInstrumented(on) => Intent::FilterInstrumented { on },
            BrowserAction::EditFilter(on) => Intent::EditFilter { on },
            BrowserAction::Copy(text) => Intent::Copy {
                text: text.to_string(),
            },
        }
    }
}

impl Component for SymbolBrowser {
    type Props = Props;
    type Action = BrowserAction;
    type View = View;
    type Key = ();

    /// Cheap whatever the size of the target: the rows are an index, built
    /// from three shared values. So a recording's ~30 Hz polls, which rerun
    /// this, cost nothing to speak of.
    fn props(model: &app::Model) -> Props {
        let browser = &model.browser;
        let base = Props {
            filter: Arc::clone(&browser.filter),
            only_instrumented: browser.only_instrumented,
            editing: browser.editing,
            focused: model.focus == app::Pane::Browser,
            selected: browser.selected,
            anchor: browser.anchor,
            ..Props::default()
        };
        match &model.functions {
            app::Functions::NotLoaded => base,
            app::Functions::Loading => Props {
                status: Status::Loading,
                ..base
            },
            app::Functions::Failed(message) => Props {
                status: Status::Failed(Arc::clone(message)),
                ..base
            },
            app::Functions::Loaded(list) => Props {
                status: Status::Loaded,
                module: Some(Arc::clone(list.module())),
                rows: Rows::new(
                    list.clone(),
                    browser.shown.clone(),
                    model.instrumented.clone(),
                ),
                pending: browser.pending(),
                total: list.len(),
                ..base
            },
        }
    }

    fn key(_: &Self::Props) {}

    /// Only with the focus, or while the filter is being typed into.
    fn on_key(
        props: &Props,
        view: &View,
        key: crossterm::event::KeyEvent,
    ) -> Option<BrowserAction> {
        if !props.focused && !props.editing {
            return None;
        }
        if props.editing {
            if let Some(action) = edit(props, key) {
                return Some(action);
            }
        } else {
            match key.code {
                KeyCode::Char('/') => return Some(BrowserAction::EditFilter(true)),
                KeyCode::Char('I') => {
                    return Some(BrowserAction::FilterInstrumented(!props.only_instrumented));
                }
                KeyCode::Char('i') => return toggle(props),
                KeyCode::Char('y') => {
                    let row = props.rows.get(props.selected_index()?)?;
                    return Some(BrowserAction::Copy(row.name));
                }
                KeyCode::Char('j') => return step(props).down().exec(),
                KeyCode::Char('k') => return step(props).up().exec(),
                KeyCode::Char('J') => return step(props).down().extend().exec(),
                KeyCode::Char('K') => return step(props).up().extend().exec(),
                _ => {}
            }
        }
        // NOTE: only a one-row move extends a range, so a batch is always
        // picked a row at a time: no key takes a page or the whole list.
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let page = i64::from(view.height.max(1));
        match key.code {
            KeyCode::Down if shift => step(props).down().extend().exec(),
            KeyCode::Up if shift => step(props).up().extend().exec(),
            KeyCode::Down => step(props).down().exec(),
            KeyCode::Up => step(props).up().exec(),
            KeyCode::PageDown => step(props).down_by(page).exec(),
            KeyCode::PageUp => step(props).up_by(page).exec(),
            KeyCode::Home => step(props).top().exec(),
            KeyCode::End => step(props).bottom().exec(),
            _ => None,
        }
    }

    /// Text pasted while the filter is being typed into goes on its end, as
    /// one line.
    fn on_paste(props: &Props, _: &View, text: &str) -> Option<BrowserAction> {
        if !props.editing {
            return None;
        }
        let pasted = one_line(text);
        (!pasted.is_empty())
            .then(|| BrowserAction::SetFilter(format!("{}{pasted}", props.filter).into()))
    }

    fn render(
        props: &Props,
        view: &mut View,
        frame: &mut ratatui::Frame,
        area: ratatui::layout::Rect,
    ) {
        use ratatui::style::Stylize;

        let title = match &props.module {
            Some(module) => format!(" Symbols · {module} "),
            None => " Symbols ".to_string(),
        };
        let mut block = ratatui::widgets::Block::default()
            .borders(ratatui::widgets::Borders::ALL)
            .title(title);
        if props.focused {
            block = block.border_style(ratatui::style::Style::default().fg(FOCUS));
        }
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let [filter, list] =
            ratatui::layout::Layout::vertical([Constraint::Length(1), Constraint::Min(0)])
                .areas(inner);
        frame.render_widget(Paragraph::new(filter_line(props)), filter);

        view.height = list.height.saturating_sub(1);
        let message = match &props.status {
            Status::NotAttached => {
                Some("No program: choose one in the launch panel (P), or attach.".to_string())
            }
            Status::Failed(why) => Some(format!("Could not read the symbols: {why}")),
            Status::Loaded if props.total == 0 => {
                Some("No function symbols. Is the binary stripped?".to_string())
            }
            Status::Loaded if props.rows.is_empty() && props.pending => {
                Some("searching…".to_string())
            }
            Status::Loaded if props.rows.is_empty() && props.only_instrumented => {
                Some(if props.filter.is_empty() {
                    "Nothing is instrumented.".to_string()
                } else {
                    format!("No instrumented function matches \"{}\".", props.filter)
                })
            }
            Status::Loaded if props.rows.is_empty() => {
                Some(format!("No function matches \"{}\".", props.filter))
            }
            Status::Loaded => None,
            Status::Loading => {
                view.spinner.calc_next();
                let throbber = throbber_widgets_tui::Throbber::default()
                    .label("reading the executable's symbols…");
                frame.render_widget(Paragraph::new(throbber.to_line(&view.spinner)), list);
                return;
            }
        };
        if let Some(message) = message {
            frame.render_widget(Paragraph::new(message).dim(), list);
            return;
        }
        draw_rows(props, view, frame, list);
    }
}

/// A key while the filter is being edited. `None` lets the list keys through.
fn edit(props: &Props, key: crossterm::event::KeyEvent) -> Option<BrowserAction> {
    let plain = !key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
    match key.code {
        KeyCode::Char(c) if plain => {
            let mut text = props.filter.to_string();
            text.push(c);
            Some(BrowserAction::SetFilter(text.into()))
        }
        KeyCode::Backspace => {
            let mut text = props.filter.to_string();
            text.pop()?;
            Some(BrowserAction::SetFilter(text.into()))
        }
        KeyCode::Enter | KeyCode::Esc => Some(BrowserAction::EditFilter(false)),
        _ => None,
    }
}

/// A move of the selection, built from [`Stepper`]'s methods and taken with
/// [`Stepper::exec`].
fn step(props: &Props) -> Stepper<'_> {
    Stepper {
        props,
        by: 0,
        extend: false,
    }
}

/// A move of the selection by some rows, stopping at the ends. With nothing
/// selected, moving down selects the first row and up the last.
#[must_use]
struct Stepper<'a> {
    props: &'a Props,
    by: i64,
    extend: bool,
}

impl Stepper<'_> {
    fn down(self) -> Self {
        self.down_by(1)
    }

    fn up(self) -> Self {
        self.up_by(1)
    }

    fn down_by(self, rows: i64) -> Self {
        Self { by: rows, ..self }
    }

    fn up_by(self, rows: i64) -> Self {
        Self { by: -rows, ..self }
    }

    fn top(self) -> Self {
        Self {
            by: i64::MIN,
            ..self
        }
    }

    fn bottom(self) -> Self {
        Self {
            by: i64::MAX,
            ..self
        }
    }

    /// Grow or shrink the range to the row moved to. Without this, the move
    /// drops the range.
    fn extend(self) -> Self {
        Self {
            extend: true,
            ..self
        }
    }

    /// The selection of the row moved to, or `None` if the move goes nowhere.
    fn exec(self) -> Option<BrowserAction> {
        let Self { props, by, extend } = self;
        let last = props.rows.len().checked_sub(1)?;
        let next = match props.selected_index() {
            Some(here) => (here as i64).saturating_add(by).clamp(0, last as i64) as usize,
            None if by < 0 => last,
            None => 0,
        };
        if Some(next) == props.selected_index() {
            return None;
        }
        props.rows.get(next).map(|row| BrowserAction::Select {
            address: row.address,
            extend,
        })
    }
}

/// `i`: instrument the selected function, or uninstrument it. Nothing while a
/// change to it is already on its way. With a range, the same for all of it:
/// see [`toggle_range`].
fn toggle(props: &Props) -> Option<BrowserAction> {
    if let Some(range) = props.range() {
        return toggle_range(props, range);
    }
    let row = props.rows.get(props.selected_index()?)?;
    match row.mark {
        Mark::Off => Some(BrowserAction::Instrument(row.address)),
        Mark::On | Mark::Waiting | Mark::Chosen => Some(BrowserAction::Uninstrument(row.address)),
        Mark::Adding | Mark::Removing => None,
    }
}

/// `i` on a range: see [`toggle_batch`].
fn toggle_range(props: &Props, range: RangeInclusive<usize>) -> Option<BrowserAction> {
    // A walk over the range, which was picked a row at a time.
    let rows: Vec<(u64, Mark)> = range
        .filter_map(|index| props.rows.get(index))
        .map(|row| (row.address, row.mark))
        .collect();
    Some(match toggle_batch(&rows)? {
        Batch::Instrument(addresses) => BrowserAction::InstrumentAll(addresses),
        Batch::Uninstrument(addresses) => BrowserAction::UninstrumentAll(addresses),
    })
}

/// A change to the instrumented set for several functions at once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Batch {
    Instrument(Vec<u64>),
    Uninstrument(Vec<u64>),
}

/// `i` on several functions: instrument every one that is not instrumented.
/// If all of them are, uninstrument them all, so a second `i` undoes the first.
///
/// A function on its way in counts as instrumented, but the batch is left
/// alone until it lands: uninstrumenting the rest meanwhile would leave it
/// mixed. One on its way out is skipped.
pub(crate) fn toggle_batch(functions: &[(u64, Mark)]) -> Option<Batch> {
    let marked = |wanted: fn(Mark) -> bool| {
        functions
            .iter()
            .filter(move |(_, m)| wanted(*m))
            .map(|(address, _)| *address)
    };
    let off: Vec<u64> = marked(|m| m == Mark::Off).collect();
    if !off.is_empty() {
        return Some(Batch::Instrument(off));
    }
    if marked(|m| m == Mark::Adding).next().is_some() {
        return None;
    }
    let on: Vec<u64> = marked(Mark::is_on).collect();
    (!on.is_empty()).then_some(Batch::Uninstrument(on))
}

fn filter_line(props: &Props) -> Line<'static> {
    use ratatui::style::Stylize;

    let mut spans = vec![Span::raw("/ ").dim(), Span::raw(props.filter.to_string())];
    if props.editing {
        spans.push(Span::raw(" ").reversed());
    }
    if props.only_instrumented {
        spans.push(Span::raw("   "));
        spans.push(Span::raw("instrumented").fg(FOCUS));
    }
    if props.status == Status::Loaded {
        // The ellipsis says the count is not settled: a scan for the
        // filter is still running.
        let more = if props.pending { "…" } else { "" };
        spans.push(Span::raw(format!("   {}{more} of {}", props.rows.len(), props.total)).dim());
        if let Some(range) = props.range() {
            spans.push(Span::raw(format!(" · {} selected", range.count())).dim());
        }
    }
    Line::from(spans)
}

/// The column header, then as many rows as fit, scrolled so the selection is
/// in view.
fn draw_rows(
    props: &Props,
    view: &mut View,
    frame: &mut ratatui::Frame,
    area: ratatui::layout::Rect,
) {
    use ratatui::style::Stylize;

    let [header, rows] =
        ratatui::layout::Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
    frame.render_widget(Paragraph::new(Line::from(" I  function").bold()), header);

    let height = usize::from(rows.height);
    if let Some(selected) = props.selected_index() {
        if selected < view.top {
            view.top = selected;
        } else if selected >= view.top + height {
            view.top = selected + 1 - height;
        }
    }
    view.top = view.top.min(props.rows.len().saturating_sub(height));

    let selected = props.selected;
    let range = props.range();
    let lines: Vec<Line> = props
        .rows
        .window(view.top, height)
        .zip(view.top..)
        .map(|(row, index)| {
            let line = Line::from(format!(" {}  {}", row.mark.symbol(), row.name));
            if Some(row.address) == selected {
                line.style(
                    ratatui::style::Style::default()
                        .add_modifier(ratatui::style::Modifier::REVERSED),
                )
            } else if range.as_ref().is_some_and(|range| range.contains(&index)) {
                // Shaded as the timeline shades its selection.
                line.style(ratatui::style::Style::default().bg(ratatui::style::Color::DarkGray))
            } else {
                line
            }
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), rows);
}

//! The symbol browser: every function in the target's executable, filtered as
//! you type, with an `X` beside the ones in the instrumented set.
//!
//! The first of the two ways to choose what to instrument (docs/design.md §5).
//!
//! A target can have hundreds of thousands of functions, so the props never
//! hold a row each. They hold [`Rows`], an index into the function list, and
//! a draw builds only the rows that fit on screen.

use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use flambe_app::browser::Shown;
use flambe_app::{Functions, Intent, Model, Pane, Probe};
use flambe_aquisition::FunctionList;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use rpds::HashTrieMapSync;
use throbber_widgets_tui::{Throbber, ThrobberState};

use crate::component::Component;
use crate::timeline::FOCUS;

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
    /// Asked to come off, not yet off.
    Removing,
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
    pub editing: bool,
    /// The keys come here.
    pub focused: bool,
    /// The functions listed, in list order.
    pub rows: Rows,
    /// A scan for the filter is still running: the rows are what the last
    /// filter showed, or the first of what this one does.
    pub pending: bool,
    pub selected: Option<u64>,
    /// How many functions there are before filtering.
    pub total: usize,
}

impl Props {
    /// The selected row's index in [`Props::rows`].
    pub fn selected_index(&self) -> Option<usize> {
        self.rows.position(self.selected?)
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
    functions: Option<FunctionList>,
    shown: Shown,
    instrumented: HashTrieMapSync<u64, Probe>,
}

impl Rows {
    pub fn new(
        functions: FunctionList,
        shown: Shown,
        instrumented: HashTrieMapSync<u64, Probe>,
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
        let mark = match self.instrumented.get(&entry.address) {
            None => Mark::Off,
            Some(Probe::Adding) => Mark::Adding,
            Some(Probe::On(_)) => Mark::On,
            Some(Probe::Removing(_)) => Mark::Removing,
        };
        Some(Row {
            name: Arc::clone(&entry.name),
            address: entry.address,
            mark,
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
    pub spinner: ThrobberState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserAction {
    Select(u64),
    Instrument(u64),
    Uninstrument(u64),
    SetFilter(Arc<str>),
    EditFilter(bool),
}

impl From<BrowserAction> for Intent {
    fn from(action: BrowserAction) -> Intent {
        match action {
            BrowserAction::Select(address) => Intent::SelectFunction { address },
            BrowserAction::Instrument(address) => Intent::Instrument { address },
            BrowserAction::Uninstrument(address) => Intent::Uninstrument { address },
            BrowserAction::SetFilter(text) => Intent::SetFilter {
                text: text.to_string(),
            },
            BrowserAction::EditFilter(on) => Intent::EditFilter { on },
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
    fn props(model: &Model) -> Props {
        let browser = &model.browser;
        let base = Props {
            filter: Arc::clone(&browser.filter),
            editing: browser.editing,
            focused: model.focus == Pane::Browser,
            selected: browser.selected,
            ..Props::default()
        };
        match &model.functions {
            Functions::NotLoaded => base,
            Functions::Loading => Props {
                status: Status::Loading,
                ..base
            },
            Functions::Failed(message) => Props {
                status: Status::Failed(Arc::clone(message)),
                ..base
            },
            Functions::Loaded(list) => Props {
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
    fn on_key(props: &Props, view: &View, key: KeyEvent) -> Option<BrowserAction> {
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
                KeyCode::Char('i') => return toggle(props),
                KeyCode::Char('j') => return step(props, 1),
                KeyCode::Char('k') => return step(props, -1),
                _ => {}
            }
        }
        let page = i64::from(view.height.max(1));
        match key.code {
            KeyCode::Down => step(props, 1),
            KeyCode::Up => step(props, -1),
            KeyCode::PageDown => step(props, page),
            KeyCode::PageUp => step(props, -page),
            KeyCode::Home => step(props, i64::MIN),
            KeyCode::End => step(props, i64::MAX),
            _ => None,
        }
    }

    fn render(props: &Props, view: &mut View, frame: &mut Frame, area: Rect) {
        let title = match &props.module {
            Some(module) => format!(" Symbols · {module} "),
            None => " Symbols ".to_string(),
        };
        let mut block = Block::default().borders(Borders::ALL).title(title);
        if props.focused {
            block = block.border_style(Style::default().fg(FOCUS));
        }
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let [filter, list] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(inner);
        frame.render_widget(Paragraph::new(filter_line(props)), filter);

        view.height = list.height.saturating_sub(1);
        let message = match &props.status {
            Status::NotAttached => Some("Not attached.".to_string()),
            Status::Failed(why) => Some(format!("Could not read the symbols: {why}")),
            Status::Loaded if props.total == 0 => {
                Some("No function symbols. Is the binary stripped?".to_string())
            }
            Status::Loaded if props.rows.is_empty() && props.pending => {
                Some("searching…".to_string())
            }
            Status::Loaded if props.rows.is_empty() => {
                Some(format!("No function matches \"{}\".", props.filter))
            }
            Status::Loaded => None,
            Status::Loading => {
                view.spinner.calc_next();
                let throbber = Throbber::default().label("reading the executable's symbols…");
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
fn edit(props: &Props, key: KeyEvent) -> Option<BrowserAction> {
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

/// Select the row `by` rows from the selected one, stopping at the ends. With
/// nothing selected, moving down selects the first row and up the last.
fn step(props: &Props, by: i64) -> Option<BrowserAction> {
    let last = props.rows.len().checked_sub(1)?;
    let next = match props.selected_index() {
        Some(here) => (here as i64).saturating_add(by).clamp(0, last as i64) as usize,
        None if by < 0 => last,
        None => 0,
    };
    if Some(next) == props.selected_index() {
        return None;
    }
    props
        .rows
        .get(next)
        .map(|row| BrowserAction::Select(row.address))
}

/// `i`: instrument the selected function, or uninstrument it. Nothing while a
/// change to it is already on its way.
fn toggle(props: &Props) -> Option<BrowserAction> {
    let row = props.rows.get(props.selected_index()?)?;
    match row.mark {
        Mark::Off => Some(BrowserAction::Instrument(row.address)),
        Mark::On => Some(BrowserAction::Uninstrument(row.address)),
        Mark::Adding | Mark::Removing => None,
    }
}

fn filter_line(props: &Props) -> Line<'static> {
    let mut spans = vec![Span::raw("/ ").dim(), Span::raw(props.filter.to_string())];
    if props.editing {
        spans.push(Span::raw(" ").reversed());
    }
    if props.status == Status::Loaded {
        // NOTE: the ellipsis says the count is not settled: a scan for the
        // filter is still running.
        let more = if props.pending { "…" } else { "" };
        spans.push(Span::raw(format!("   {}{more} of {}", props.rows.len(), props.total)).dim());
    }
    Line::from(spans)
}

/// The column header, then as many rows as fit, scrolled so the selection is
/// in view.
fn draw_rows(props: &Props, view: &mut View, frame: &mut Frame, area: Rect) {
    let [header, rows] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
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
    let lines: Vec<Line> = props
        .rows
        .window(view.top, height)
        .map(|row| {
            let mark = match row.mark {
                Mark::Off => " ",
                Mark::Adding => "+",
                Mark::On => "X",
                Mark::Removing => "-",
            };
            let line = Line::from(format!(" {mark}  {}", row.name));
            if Some(row.address) == selected {
                line.style(Style::default().add_modifier(Modifier::REVERSED))
            } else {
                line
            }
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), rows);
}

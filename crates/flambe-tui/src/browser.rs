//! The symbol browser: every function in the target's executable, filtered as
//! you type, with an `X` beside the ones in the instrumented set.
//!
//! The first of the two ways to choose what to instrument (PLAN.md §5). Its
//! rows are the one expensive prop in the UI, so it zooms in two stages: see
//! [`SymbolBrowser::zoom`].

use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use flambe_app::browser::visible;
use flambe_app::{Browser, Functions, Intent, Model, Pane, Probe};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use rpds::{HashTrieMapSync, VectorSync};
use throbber_widgets_tui::{Throbber, ThrobberState};
use uniflow::Reader;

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
    /// The functions the filter shows, in list order.
    pub rows: VectorSync<Row>,
    pub selected: Option<u64>,
    /// How many functions there are before filtering.
    pub total: usize,
}

impl Props {
    /// The selected row's index in [`Props::rows`].
    pub fn selected_index(&self) -> Option<usize> {
        let selected = self.selected?;
        self.rows.iter().position(|row| row.address == selected)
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

/// What the rows are built from. Each part compares cheaply: the function list
/// by identity, the instrumented set as a small map.
#[derive(Debug, Clone, PartialEq)]
pub struct Inputs {
    pub functions: Functions,
    pub browser: Browser,
    pub instrumented: HashTrieMapSync<u64, Probe>,
    // NOTE: a change of focus rebuilds the rows too. It comes from a
    // keypress, as a filter change does, never from a recording's polls.
    pub focused: bool,
}

impl Inputs {
    pub fn of(model: &Model) -> Inputs {
        Inputs {
            functions: model.functions.clone(),
            browser: model.browser.clone(),
            instrumented: model.instrumented.clone(),
            focused: model.focus == Pane::Browser,
        }
    }
}

/// Build the props: filter the list and mark each row. Linear in the number of
/// functions, which is why [`SymbolBrowser::zoom`] runs it only when its inputs
/// change.
pub fn build(inputs: &Inputs) -> Props {
    let mark = |address| match inputs.instrumented.get(&address) {
        None => Mark::Off,
        Some(Probe::Adding) => Mark::Adding,
        Some(Probe::On(_)) => Mark::On,
        Some(Probe::Removing(_)) => Mark::Removing,
    };
    let browser = &inputs.browser;
    let base = Props {
        filter: Arc::clone(&browser.filter),
        editing: browser.editing,
        focused: inputs.focused,
        selected: browser.selected,
        ..Props::default()
    };
    match &inputs.functions {
        Functions::NotLoaded => base,
        Functions::Loading => Props {
            status: Status::Loading,
            ..base
        },
        Functions::Failed(message) => Props {
            status: Status::Failed(Arc::clone(message)),
            ..base
        },
        Functions::Loaded(list) => {
            let mut rows = VectorSync::new_sync();
            for entry in visible(list, &browser.filter) {
                rows.push_back_mut(Row {
                    name: Arc::clone(&entry.name),
                    address: entry.address,
                    mark: mark(entry.address),
                });
            }
            Props {
                status: Status::Loaded,
                module: Some(Arc::clone(list.module())),
                rows,
                total: list.len(),
                ..base
            }
        }
    }
}

impl Component for SymbolBrowser {
    type Props = Props;
    type Action = BrowserAction;
    type View = View;
    type Key = ();

    fn props(model: &Model) -> Props {
        build(&Inputs::of(model))
    }

    /// Two stages: a cheap select of the inputs, deduplicated by uniflow, then
    /// the row build. A recording's ~30 Hz polls change the model but not these
    /// inputs, so they never rebuild tens of thousands of rows.
    fn zoom(model: &Reader<Model>) -> Reader<Props> {
        model.map(|m| Inputs::of(&m)).map(|inputs| build(&inputs))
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
        spans.push(Span::raw(format!("   {} of {}", props.rows.len(), props.total)).dim());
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
        .iter()
        .skip(view.top)
        .take(height)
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

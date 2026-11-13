//! The application shell: lays out the components and routes keys to them.
//!
//! It has no behaviour of its own. Every key is offered to the components in
//! turn, and every pixel is drawn by one of them.

use flambe_app::{Action, Model};
use ratatui::backend::TestBackend;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::{Frame, Terminal};
use uniflow::{Context, Deps, Reader};

use crate::browser::{self, SymbolBrowser};
use crate::calls::InstrumentedCalls;
use crate::component::{Mounted, render_model};
use crate::header::Header;
use crate::keybar::KeyBar;
use crate::lanes::ThreadLanes;
use crate::notice::NoticeLine;

/// The status header, the thread lanes over the flame graph and the symbol
/// browser, a notice line and the key bar.
///
/// Its whole contract is a reader of the model and a context to dispatch into;
/// each component zooms the one and maps the other.
pub struct Shell<D: Deps = ()> {
    header: Mounted<Header, D>,
    lanes: Mounted<ThreadLanes, D>,
    calls: Mounted<InstrumentedCalls, D>,
    browser: Mounted<SymbolBrowser, D>,
    notice: Mounted<NoticeLine, D>,
    keys: Mounted<KeyBar, D>,
}

impl<D: Deps> Shell<D> {
    pub fn new(model: Reader<Model>, context: Context<Action, D>) -> Self {
        Shell {
            header: Mounted::new(&model, &context),
            lanes: Mounted::new(&model, &context),
            calls: Mounted::new(&model, &context),
            browser: Mounted::new(&model, &context),
            notice: Mounted::new(&model, &context),
            keys: Mounted::new(&model, &context),
        }
    }

    /// Offer a key to each component in turn. Returns whether any took it.
    ///
    /// The browser goes first: while its filter is being edited it takes every
    /// plain character, `q` and `space` included. A release never counts: with
    /// the kitty keyboard protocol a terminal reports them, and none of
    /// Flambé's keys act on letting go.
    pub fn handle_key(&self, key: crossterm::event::KeyEvent) -> bool {
        if key.kind == crossterm::event::KeyEventKind::Release {
            return false;
        }
        self.browser.handle_key(key) || self.lanes.handle_key(key) || self.keys.handle_key(key)
    }

    pub fn draw(&self, frame: &mut Frame) {
        let areas = areas(frame.area());
        self.header.draw(frame, areas.header);
        self.lanes.draw(frame, areas.lanes);
        self.calls.draw(frame, areas.calls);
        self.browser.draw(frame, areas.browser);
        self.notice.draw(frame, areas.notice);
        self.keys.draw(frame, areas.keys);
    }

    /// Something on screen moves by itself, such as the spinner while symbols
    /// load, so the caller should redraw each frame even if the model is still.
    pub fn animating(&self) -> bool {
        self.browser.props().status == browser::Status::Loading
    }

    /// How many columns the thread lanes were last drawn across.
    pub fn lane_columns(&self) -> u16 {
        self.lanes.view(|v| v.columns)
    }
}

struct Areas {
    header: Rect,
    lanes: Rect,
    calls: Rect,
    browser: Rect,
    notice: Rect,
    keys: Rect,
}

/// PLAN.md §5's layout: the header, the lanes, then the flame graph beside
/// the symbol browser, then a notice line and the key bar.
fn areas(area: Rect) -> Areas {
    let [header, body, notice, keys] = Layout::vertical([
        // Two lines inside the border: the status, then the dropped-events warning.
        Constraint::Length(4),
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(area);
    let [lanes, panes] =
        Layout::vertical([Constraint::Percentage(45), Constraint::Percentage(55)]).areas(body);
    let [calls, browser] =
        Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).areas(panes);
    Areas {
        header,
        lanes,
        calls,
        browser,
        notice,
        keys,
    }
}

/// Draw a model, as [`Shell::draw`] would with that model in its store.
///
/// Returns how many columns the thread lanes were drawn across (`0` without
/// lanes): the width a `MoveCursor` intent needs.
pub fn draw(frame: &mut Frame, model: &Model) -> u16 {
    let areas = areas(frame.area());
    render_model::<Header>(model, frame, areas.header);
    let lanes = render_model::<ThreadLanes>(model, frame, areas.lanes);
    render_model::<InstrumentedCalls>(model, frame, areas.calls);
    render_model::<SymbolBrowser>(model, frame, areas.browser);
    render_model::<NoticeLine>(model, frame, areas.notice);
    render_model::<KeyBar>(model, frame, areas.keys);
    lanes.columns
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

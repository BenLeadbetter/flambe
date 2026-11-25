//! The application shell: lays out the components and routes keys to them.
//!
//! It has no behaviour of its own. Every key is offered to the components in
//! turn, and every pixel is drawn by one of them. Which pane has the focus is
//! model state: a pane without it ignores its keys, so the shell need not
//! know.

use ratatui::layout::{Constraint, Rect};

use flambe_app as app;

use crate::{
    browser::{self, SymbolBrowser},
    callstack::CallStackTab,
    component::{Mounted, render_model},
    inspector::Inspector,
    keybar::KeyBar,
    launch::LaunchPanel,
    notice::NoticeLine,
    status::StatusLine,
    timeline::Timeline,
};

/// The timeline, the inspector over the symbol browser or the call-stack tab
/// down the right, then a footer: the notice line, the status line and the
/// key bar.
///
/// The browser, the call stack and the launch panel share their place, and
/// which of them is drawn is the model's [`Tab`](flambe_app::Tab).
///
/// Its whole contract is a reader of the model and a context to dispatch into;
/// each component zooms the one and maps the other.
pub struct Shell<D: uniflow::Deps = ()> {
    timeline: Mounted<Timeline, D>,
    inspector: Mounted<Inspector, D>,
    browser: Mounted<SymbolBrowser, D>,
    call_stack: Mounted<CallStackTab, D>,
    launch: Mounted<LaunchPanel, D>,
    tab: uniflow::Reader<app::Tab>,
    notice: Mounted<NoticeLine, D>,
    status: Mounted<StatusLine, D>,
    keys: Mounted<KeyBar, D>,
}

impl<D: uniflow::Deps> Shell<D> {
    pub fn new(
        model: uniflow::Reader<app::Model>,
        context: uniflow::Context<app::Action, D>,
    ) -> Self {
        Shell {
            timeline: Mounted::new(&model, &context),
            inspector: Mounted::new(&model, &context),
            browser: Mounted::new(&model, &context),
            call_stack: Mounted::new(&model, &context),
            launch: Mounted::new(&model, &context),
            tab: model.map(|m| m.tab),
            notice: Mounted::new(&model, &context),
            status: Mounted::new(&model, &context),
            keys: Mounted::new(&model, &context),
        }
    }

    /// Offer a key to each component in turn. Returns whether any took it.
    ///
    /// The launch panel and the browser go first: while a field or the filter
    /// is being edited, it takes every plain character, `q` and `space`
    /// included. A release never counts: with the kitty keyboard protocol a
    /// terminal reports them, and none of Flambé's keys act on letting go.
    pub fn handle_key(&self, key: crossterm::event::KeyEvent) -> bool {
        if key.kind == crossterm::event::KeyEventKind::Release {
            return false;
        }
        self.launch.handle_key(key)
            || self.browser.handle_key(key)
            || self.call_stack.handle_key(key)
            || self.timeline.handle_key(key)
            || self.keys.handle_key(key)
    }

    /// Offer pasted text to the components that take text, in the same order
    /// as keys. Returns whether one took it.
    pub fn handle_paste(&self, text: &str) -> bool {
        self.launch.handle_paste(text) || self.browser.handle_paste(text)
    }

    pub fn draw(&self, frame: &mut ratatui::Frame) {
        use uniflow::Read;

        let areas = areas(frame.area());
        self.timeline.draw(frame, areas.timeline);
        self.inspector.draw(frame, areas.inspector);
        match self.tab.get() {
            app::Tab::Symbols => self.browser.draw(frame, areas.tab),
            app::Tab::CallStack => self.call_stack.draw(frame, areas.tab),
            app::Tab::Launch => self.launch.draw(frame, areas.tab),
        }
        self.notice.draw(frame, areas.notice);
        self.status.draw(frame, areas.status);
        self.keys.draw(frame, areas.keys);
    }

    /// Something on screen moves by itself, such as the spinner while symbols
    /// load, so the caller should redraw each frame even if the model is still.
    pub fn animating(&self) -> bool {
        self.browser.props().status == browser::Status::Loading
    }
}

struct Areas {
    timeline: Rect,
    inspector: Rect,
    /// The symbol browser's, or the call-stack tab's.
    tab: Rect,
    notice: Rect,
    status: Rect,
    keys: Rect,
}

/// How much of the right-hand column the inspector takes, over the browser:
/// the golden section, the smaller part on top.
// TODO: a setting, once Flambé has a configuration (issue #23).
pub const INSPECTOR: (u32, u32) = (382, 1_000);

/// The timeline beside the inspector over the symbol browser, then a footer
/// of the notice line, the status line and the key bar.
fn areas(area: Rect) -> Areas {
    let [body, notice, status, keys] = ratatui::layout::Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(area);
    let [timeline, side] =
        ratatui::layout::Layout::horizontal([Constraint::Fill(1), Constraint::Percentage(35)])
            .areas(body);
    // NOTE: computed rather than a `Ratio` beside a `Fill`, which the layout
    // solver does not hold to exactly.
    let (part, whole) = INSPECTOR;
    let inspector_height = (u32::from(side.height) * part / whole) as u16;
    let [inspector, tab] = ratatui::layout::Layout::vertical([
        Constraint::Length(inspector_height),
        Constraint::Fill(1),
    ])
    .areas(side);
    Areas {
        timeline,
        inspector,
        tab,
        notice,
        status,
        keys,
    }
}

/// Draw a model, as [`Shell::draw`] would with that model in its store.
pub fn draw(frame: &mut ratatui::Frame, model: &app::Model) {
    let areas = areas(frame.area());
    render_model::<Timeline>(model, frame, areas.timeline);
    render_model::<Inspector>(model, frame, areas.inspector);
    match model.tab {
        app::Tab::Symbols => _ = render_model::<SymbolBrowser>(model, frame, areas.tab),
        app::Tab::CallStack => _ = render_model::<CallStackTab>(model, frame, areas.tab),
        app::Tab::Launch => render_model::<LaunchPanel>(model, frame, areas.tab),
    }
    render_model::<NoticeLine>(model, frame, areas.notice);
    render_model::<StatusLine>(model, frame, areas.status);
    render_model::<KeyBar>(model, frame, areas.keys);
}

/// Draw a model off-screen at a size, as text: what a user at a terminal that
/// size would see. Remote control's `screen` request.
///
/// Returns the screen, one line per row.
pub fn screen_text(model: &app::Model, width: u16, height: u16) -> String {
    // A `TestBackend` cannot fail to draw; the error type is `Infallible`.
    let mut terminal =
        match ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)) {
            Ok(terminal) => terminal,
            Err(never) => match never {},
        };
    if let Err(never) = terminal.draw(|f| draw(f, model)) {
        match never {}
    }
    let buffer = terminal.backend().buffer();
    (0..buffer.area.height)
        .map(|y| {
            let row: String = (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect();
            row.trim_end().to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

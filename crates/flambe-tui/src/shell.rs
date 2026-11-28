//! The application shell: lays out the components and routes keys to them.
//!
//! It has no behaviour of its own. Every key is offered to the components in
//! turn, and every pixel is drawn by one of them. Which pane has the focus is
//! model state: a pane without it ignores its keys, so the shell need not
//! know.

use std::sync::Arc;

use ratatui::layout::{Constraint, Rect};

use flambe_app as app;

use crate::{
    component::{Mounted, draw_props},
    inspector::{self, Inspector},
    keybar::{self, KeyBar},
    notice::NoticeLine,
    status::{self, StatusLine},
    tab::{self, Tab},
    timeline::{self, Timeline},
};

/// What the whole UI shows: each part's props.
///
/// A part's props are held in an `Arc` unless they are as small as one, so a
/// copy of these, which each part's zoom is handed, copies a reference per
/// part.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Props {
    pub timeline: Arc<timeline::Props>,
    pub inspector: Arc<inspector::Props>,
    pub tab: Arc<tab::Props>,
    pub notice: Option<app::Notice>,
    pub status: Arc<status::Props>,
    pub keys: keybar::Props,
}

/// The timeline, the inspector over the tab area down the right, then a
/// footer: the notice line, the status line and the key bar.
///
/// Its whole contract is a reader of its props ([`select::shell`] makes one
/// from the model) and a context to dispatch into: each part is mounted on a
/// zoom of the one, and maps the other.
///
/// [`select::shell`]: crate::select::shell
pub struct Shell<D: uniflow::Deps = ()> {
    timeline: Mounted<Timeline, D>,
    inspector: Mounted<Inspector, D>,
    tab: Tab<D>,
    notice: Mounted<NoticeLine, D>,
    status: Mounted<StatusLine, D>,
    keys: Mounted<KeyBar, D>,
}

impl<D: uniflow::Deps> Shell<D> {
    pub fn new(props: uniflow::Reader<Props>, context: uniflow::Context<app::Action, D>) -> Self {
        use uniflow::field;

        Shell {
            timeline: Mounted::shared(props.zoom(field!(Props, timeline)), &context),
            inspector: Mounted::shared(props.zoom(field!(Props, inspector)), &context),
            tab: Tab::new(&props.zoom(field!(Props, tab)), &context),
            notice: Mounted::new(props.zoom(field!(Props, notice)), &context),
            status: Mounted::shared(props.zoom(field!(Props, status)), &context),
            keys: Mounted::new(props.zoom(field!(Props, keys)), &context),
        }
    }

    /// Offer a key to each part in turn. Returns whether any took it.
    ///
    /// The tab area goes first: while a launch field or the filter is being
    /// edited, it takes every plain character, `q` and `space` included. A
    /// release never counts: with the kitty keyboard protocol a terminal
    /// reports them, and none of Flambé's keys act on letting go.
    pub fn handle_key(&self, key: crossterm::event::KeyEvent) -> bool {
        if key.kind == crossterm::event::KeyEventKind::Release {
            return false;
        }
        self.tab.handle_key(key) || self.timeline.handle_key(key) || self.keys.handle_key(key)
    }

    /// Offer pasted text to the parts that take text. Returns whether one
    /// took it.
    pub fn handle_paste(&self, text: &str) -> bool {
        self.tab.handle_paste(text)
    }

    pub fn draw(&self, frame: &mut ratatui::Frame) {
        let areas = areas(frame.area());
        self.timeline.draw(frame, areas.timeline);
        self.inspector.draw(frame, areas.inspector);
        self.tab.draw(frame, areas.tab);
        self.notice.draw(frame, areas.notice);
        self.status.draw(frame, areas.status);
        self.keys.draw(frame, areas.keys);
    }

    /// Something on screen moves by itself, such as the spinner while symbols
    /// load, so the caller should redraw each frame even if the model is still.
    pub fn animating(&self) -> bool {
        self.tab.animating()
    }
}

struct Areas {
    timeline: Rect,
    inspector: Rect,
    /// The tab area's: the launch panel, the symbol browser or the call-stack
    /// tab.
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

/// Draw `props` from scratch, as [`Shell::draw`] would with them.
pub fn draw(frame: &mut ratatui::Frame, props: &Props) {
    let areas = areas(frame.area());
    draw_props::<Timeline>(
        &props.timeline,
        &mut Default::default(),
        frame,
        areas.timeline,
    );
    draw_props::<Inspector>(&props.inspector, &mut (), frame, areas.inspector);
    tab::draw(frame, &props.tab, areas.tab);
    draw_props::<NoticeLine>(&props.notice, &mut (), frame, areas.notice);
    draw_props::<StatusLine>(&props.status, &mut (), frame, areas.status);
    draw_props::<KeyBar>(&props.keys, &mut (), frame, areas.keys);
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
    let props = crate::select::shell_of(model);
    if let Err(never) = terminal.draw(|f| draw(f, &props)) {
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

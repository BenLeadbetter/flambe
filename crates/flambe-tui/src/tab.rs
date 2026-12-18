//! The tab area down the right, under the inspector: the tab bar, over the
//! launch panel, the symbol browser or the call-stack tab, whichever the
//! [`Tab`](crate::model::Tab) in the TUI's model says is shown.
//!
//! A composite: mounted on a reader of its props, it mounts each child on a
//! zoom of them, and has no behaviour of its own. It routes keys and pastes to
//! its children and draws the bar over the one shown.

use std::sync::Arc;

use ratatui::layout::Rect;

use crate::{
    Request,
    browser::{self, SymbolBrowser},
    callstack::{self, CallStackTab},
    component::{Mounted, draw_props},
    launch::{self, LaunchPanel},
    model,
    tabbar::{self, TabBar},
};

/// Which child is shown, and each child's props, shared (see
/// [`shell::Props`](crate::shell::Props)).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Props {
    pub shown: model::Tab,
    pub launch: Arc<launch::Props>,
    pub browser: Arc<browser::Props>,
    pub call_stack: Arc<callstack::Props>,
}

pub struct Tab<D: uniflow::Deps = ()> {
    shown: uniflow::Reader<model::Tab>,
    bar: Mounted<TabBar, D>,
    launch: Mounted<LaunchPanel, D>,
    browser: Mounted<SymbolBrowser, D>,
    call_stack: Mounted<CallStackTab, D>,
}

impl<D: uniflow::Deps> Tab<D> {
    /// Mount the tab area on `props`, which its parent holds shared, and each
    /// child on its part of them.
    pub fn new(
        props: &uniflow::Reader<Arc<Props>>,
        context: &uniflow::Context<Request, D>,
    ) -> Self {
        use uniflow::{field, lens::arc};

        Tab {
            shown: props.zoom(arc(field!(Props, shown))),
            bar: Mounted::new(props.map(|props| bar(&props)), context),
            launch: Mounted::shared(props.zoom(arc(field!(Props, launch))), context),
            browser: Mounted::shared(props.zoom(arc(field!(Props, browser))), context),
            call_stack: Mounted::shared(props.zoom(arc(field!(Props, call_stack))), context),
        }
    }

    /// Offer a key to each child in turn, whether it is shown or not. Returns
    /// whether one took it.
    ///
    /// The launch panel and the browser go first: while a field or the filter
    /// is being edited, it takes every plain character. A child that is not
    /// shown has not got the focus, so it ignores the rest.
    pub fn handle_key(&self, key: crossterm::event::KeyEvent) -> bool {
        self.launch.handle_key(key)
            || self.browser.handle_key(key)
            || self.call_stack.handle_key(key)
    }

    /// Offer pasted text to the children that take text, in the same order as
    /// keys. Returns whether one took it.
    pub fn handle_paste(&self, text: &str) -> bool {
        self.launch.handle_paste(text) || self.browser.handle_paste(text)
    }

    /// Draw the tab bar over the child shown.
    pub fn draw(&self, frame: &mut ratatui::Frame, area: Rect) {
        use uniflow::Read;

        let [bar_area, area] = areas(area);
        self.bar.draw(frame, bar_area);
        match self.shown.get() {
            model::Tab::Symbols => self.browser.draw(frame, area),
            model::Tab::CallStack => self.call_stack.draw(frame, area),
            model::Tab::Launch => self.launch.draw(frame, area),
        }
    }

    /// The browser's spinner turns while symbols load, so the caller should
    /// redraw each frame even if the model is still.
    pub fn animating(&self) -> bool {
        self.browser.props().status == browser::Status::Loading
    }
}

/// Draw `props` from scratch, as [`Tab::draw`] would with them: what remote
/// control's `screen` draws.
pub fn draw(frame: &mut ratatui::Frame, props: &Props, area: Rect) {
    let [bar_area, area] = areas(area);
    draw_props::<TabBar>(&bar(props), &mut (), frame, bar_area);
    match props.shown {
        model::Tab::Symbols => {
            draw_props::<SymbolBrowser>(&props.browser, &mut Default::default(), frame, area)
        }
        model::Tab::CallStack => {
            draw_props::<CallStackTab>(&props.call_stack, &mut Default::default(), frame, area)
        }
        model::Tab::Launch => {
            draw_props::<LaunchPanel>(&props.launch, &mut Default::default(), frame, area)
        }
    }
}

/// The tab bar's row, and the shown child's area under it.
fn areas(area: Rect) -> [Rect; 2] {
    use ratatui::layout::Constraint;

    ratatui::layout::Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area)
}

/// The tab bar's props: the tab shown, and whether it has the focus.
fn bar(props: &Props) -> tabbar::Props {
    let focused = match props.shown {
        model::Tab::Symbols => props.browser.focused,
        model::Tab::CallStack => props.call_stack.focused,
        model::Tab::Launch => props.launch.focused,
    };
    tabbar::Props {
        shown: props.shown,
        focused,
    }
}

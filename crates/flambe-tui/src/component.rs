//! The contract every UI component keeps. See `crates/flambe-tui/README.md`.
//!
//! A component sees the application through two things only:
//!
//! * **its props going down**, a [`Reader`] zoomed out of the model's
//!   `Reader<Model>`. Props are stored values (plain data, `Arc`, `rpds`), so a
//!   change is noticed by a cheap `==` and nothing is redrawn for a model change
//!   the component does not show;
//! * **its own actions going up**, through a [`Context`] mapped onto the
//!   store's. A component action becomes an [`Intent`], never an arbitrary
//!   [`Action`], so a component can ask for nothing a remote client cannot.
//!
//! Everything a component decides is a pure function of its props: which
//! action a key means ([`Component::on_key`]) and what is drawn
//! ([`Component::render`]). So every behaviour is tested from a props value,
//! with no store, no backend and no process, and [`Mounted`] is the only glue.

use std::cell::RefCell;

use crossterm::event::KeyEvent;
use flambe_app::{Action, Intent, Model};
use ratatui::Frame;
use ratatui::layout::Rect;
use uniflow::{Context, Deps, Read, Reader, Value};

/// A piece of the UI.
///
/// Implemented on a marker type; the component's state lives in its props
/// (from the model) and its view (layout from the last draw), never in `self`.
pub trait Component {
    /// What the component draws, selected from the model.
    type Props: Value;
    /// What the component can ask for.
    type Action: Into<Intent> + Send + 'static;
    /// Layout remembered from the last draw, such as how wide the lanes were.
    ///
    /// NOTE: layout, not model state. It is what turns "one column right" into
    /// a span of time, and only the last draw knows it.
    type View: Default;

    /// The selector: the part of the model this component shows.
    fn props(model: &Model) -> Self::Props;

    /// The zoom: a reader of this component's props.
    ///
    /// uniflow recomputes a derived reader on every model change and stops
    /// propagating when the result is `==` to the last one. A component whose
    /// props are expensive to build overrides this to zoom in two stages: a
    /// cheap select of its inputs, then the costly `map`, which then reruns
    /// only when those inputs change.
    fn zoom(model: &Reader<Model>) -> Reader<Self::Props> {
        model.map(|m| Self::props(&m))
    }

    /// The action a key means, if any. Pure.
    fn on_key(props: &Self::Props, view: &Self::View, key: KeyEvent) -> Option<Self::Action>;

    /// Draw `props` into `area`, remembering any layout in `view`. Pure apart
    /// from the frame it draws into.
    fn render(props: &Self::Props, view: &mut Self::View, frame: &mut Frame, area: Rect);
}

/// The action of a component that asks for nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoAction {}

impl From<NoAction> for Intent {
    fn from(never: NoAction) -> Intent {
        match never {}
    }
}

/// A component wired to a store: its zoomed reader, its mapped context and its
/// view. The only place a component meets uniflow.
pub struct Mounted<C: Component, D: Deps = ()> {
    props: Reader<C::Props>,
    context: Context<C::Action, D>,
    view: RefCell<C::View>,
}

impl<C: Component, D: Deps> Mounted<C, D> {
    pub fn new(model: &Reader<Model>, context: &Context<Action, D>) -> Self {
        Mounted {
            props: C::zoom(model),
            context: context.map(|action: C::Action| Action::from(action.into())),
            view: RefCell::new(C::View::default()),
        }
    }

    pub fn props(&self) -> C::Props {
        self.props.get()
    }

    /// Dispatch whatever this key means to the component. Returns whether it
    /// meant anything.
    pub fn handle_key(&self, key: KeyEvent) -> bool {
        let action = C::on_key(&self.props.get(), &self.view.borrow(), key);
        match action {
            Some(action) => {
                self.context.dispatch(action);
                true
            }
            None => false,
        }
    }

    pub fn draw(&self, frame: &mut Frame, area: Rect) {
        C::render(&self.props.get(), &mut self.view.borrow_mut(), frame, area);
    }

    pub fn view<T>(&self, f: impl FnOnce(&C::View) -> T) -> T {
        f(&self.view.borrow())
    }
}

/// Draw a component straight from a model, with a fresh view, and return the
/// view the draw left behind. What remote control's `screen` uses, and what a
/// test of `render` can use when it starts from a model.
pub fn render_model<C: Component>(model: &Model, frame: &mut Frame, area: Rect) -> C::View {
    let mut view = C::View::default();
    C::render(&C::props(model), &mut view, frame, area);
    view
}

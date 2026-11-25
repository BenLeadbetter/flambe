//! The contract every UI component keeps. See `crates/flambe-tui/README.md`.
//!
//! A component sees the application through two things only:
//!
//! * **its props going down**, a [`Reader`](uniflow::Reader) zoomed out of the model's
//!   `Reader<Model>`. Props are stored values (plain data, `Arc`, `rpds`), so a
//!   change is noticed by a cheap `==` and nothing is redrawn for a model change
//!   the component does not show;
//! * **its own actions going up**, through a [`Context`](uniflow::Context) mapped onto the
//!   store's. A component action becomes an [`Intent`](flambe_app::Intent), never an arbitrary
//!   [`Action`](flambe_app::Action), so a component can ask for nothing a remote client cannot.
//!
//! Everything a component decides is a pure function of its props: which
//! action a key means ([`Component::on_key`]) and what is drawn
//! ([`Component::render`]). So every behaviour is tested from a props value,
//! with no store, no backend and no process, and [`Mounted`] is the only glue.
//!
//! A draw has two layers. [`Component::render`] draws the base, and
//! [`Component::overlay`] draws over it. A component whose base is costly
//! sets [`Component::CACHED`]: `Mounted` then keeps the base's cells, and
//! draws them again without calling `render` while the base's
//! [key](Component::key) and area are unchanged. The overlay is drawn every
//! time. So what changes often and costs little, such as a cursor, goes in the
//! overlay, and the costly part is redrawn only when what it shows changed.

use std::cell::RefCell;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use flambe_app as app;

/// A piece of the UI.
///
/// Implemented on a marker type; the component's state lives in its props
/// (from the model) and its view (layout from the last draw), never in `self`.
pub trait Component {
    /// What the component draws, selected from the model.
    type Props: uniflow::Value;
    /// What the component can ask for.
    type Action: Into<app::Intent> + Send + 'static;
    /// Layout remembered from the last draw, such as how wide the lanes were.
    ///
    /// NOTE: layout, not model state. It is what turns "one column right" into
    /// a span of time, and only the last draw knows it.
    type View: Default;
    /// What [`render`](Component::render) reads, for a cached component: the
    /// base is drawn again only when this changes. `()` for one that is not.
    type Key: PartialEq;

    /// Whether `Mounted` keeps the base's cells between draws.
    ///
    /// NOTE: only for a component whose `render` is a pure function of its
    /// [key](Component::key) and its area, and draws nothing outside the area.
    /// A component whose `render` moves by itself, such as a spinner advanced
    /// in its view, cannot be cached.
    const CACHED: bool = false;

    /// The selector: the part of the model this component shows.
    fn props(model: &app::Model) -> Self::Props;

    /// The zoom: a reader of this component's props.
    ///
    /// uniflow recomputes a derived reader on every model change and stops
    /// propagating when the result is `==` to the last one. A component whose
    /// props are expensive to build overrides this to zoom in two stages: a
    /// cheap select of its inputs, then the costly `map`, which then reruns
    /// only when those inputs change.
    fn zoom(model: &uniflow::Reader<app::Model>) -> uniflow::Reader<Self::Props> {
        model.map(|m| Self::props(&m))
    }

    /// The part of the props the base layer reads.
    fn key(props: &Self::Props) -> Self::Key;

    /// The action a key means, if any. Pure.
    fn on_key(
        props: &Self::Props,
        view: &Self::View,
        key: crossterm::event::KeyEvent,
    ) -> Option<Self::Action>;

    /// The action text pasted into the terminal means, if any. Pure. Most
    /// components take no text, so by default it means nothing.
    fn on_paste(_props: &Self::Props, _view: &Self::View, _text: &str) -> Option<Self::Action> {
        None
    }

    /// Draw `props` into `area`, remembering any layout in `view`. Pure apart
    /// from the frame it draws into.
    fn render(props: &Self::Props, view: &mut Self::View, frame: &mut ratatui::Frame, area: Rect);

    /// Draw over what `render` drew, every draw, cached or not. Pure apart
    /// from the frame it draws into. It reads the layout `render` left in
    /// `view`, and draws nothing by default.
    fn overlay(_props: &Self::Props, _view: &Self::View, _frame: &mut ratatui::Frame, _area: Rect) {
    }
}

/// Pasted text as one line, for a field of one: line breaks and tabs become
/// spaces, a trailing line break goes, and other control characters are
/// dropped, so a paste cannot press `enter` or draw escapes.
///
/// ```
/// use flambe_tui::component::one_line;
///
/// assert_eq!(one_line("a\r\nb\tc\n"), "a b c");
/// assert_eq!(one_line("\x1b[31mred"), "[31mred");
/// ```
pub fn one_line(text: &str) -> String {
    text.trim_end_matches(['\r', '\n'])
        .replace("\r\n", "\n")
        .chars()
        .filter_map(|c| match c {
            '\n' | '\r' | '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect()
}

/// The action of a component that asks for nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoAction {}

impl From<NoAction> for app::Intent {
    fn from(never: NoAction) -> app::Intent {
        match never {}
    }
}

/// A component wired to a store: its zoomed reader, its mapped context and its
/// view. The only place a component meets uniflow.
pub struct Mounted<C: Component, D: uniflow::Deps = ()> {
    props: uniflow::Reader<C::Props>,
    context: uniflow::Context<C::Action, D>,
    view: RefCell<C::View>,
    /// The base layer from the last draw, for a [cached](Component::CACHED)
    /// component.
    drawn: RefCell<Option<Drawn<C::Key>>>,
}

/// A base layer's cells, and what they were drawn from.
struct Drawn<K> {
    key: K,
    area: Rect,
    cells: Buffer,
}

impl<C: Component, D: uniflow::Deps> Mounted<C, D> {
    pub fn new(
        model: &uniflow::Reader<app::Model>,
        context: &uniflow::Context<app::Action, D>,
    ) -> Self {
        Mounted {
            props: C::zoom(model),
            context: context.map(|action: C::Action| app::Action::from(action.into())),
            view: RefCell::new(C::View::default()),
            drawn: RefCell::new(None),
        }
    }

    pub fn props(&self) -> C::Props {
        use uniflow::Read;

        self.props.get()
    }

    /// Dispatch whatever this key means to the component. Returns whether it
    /// meant anything.
    pub fn handle_key(&self, key: crossterm::event::KeyEvent) -> bool {
        use uniflow::Read;

        let action = C::on_key(&self.props.get(), &self.view.borrow(), key);
        match action {
            Some(action) => {
                self.context.dispatch(action);
                true
            }
            None => false,
        }
    }

    /// Dispatch whatever this pasted text means to the component. Returns
    /// whether it meant anything.
    pub fn handle_paste(&self, text: &str) -> bool {
        use uniflow::Read;

        let action = C::on_paste(&self.props.get(), &self.view.borrow(), text);
        match action {
            Some(action) => {
                self.context.dispatch(action);
                true
            }
            None => false,
        }
    }

    pub fn draw(&self, frame: &mut ratatui::Frame, area: Rect) {
        use uniflow::Read;

        let props = self.props.get();
        if !C::CACHED {
            C::render(&props, &mut self.view.borrow_mut(), frame, area);
        } else {
            let key = C::key(&props);
            let mut drawn = self.drawn.borrow_mut();
            match drawn.as_ref() {
                Some(d) if d.area == area && d.key == key => {
                    copy(&d.cells, frame.buffer_mut(), d.cells.area);
                }
                _ => {
                    C::render(&props, &mut self.view.borrow_mut(), frame, area);
                    let buffer = frame.buffer_mut();
                    let kept = area.intersection(buffer.area);
                    let mut cells = Buffer::empty(kept);
                    copy(buffer, &mut cells, kept);
                    *drawn = Some(Drawn { key, area, cells });
                }
            }
        }
        C::overlay(&props, &self.view.borrow(), frame, area);
    }

    pub fn view<T>(&self, f: impl FnOnce(&C::View) -> T) -> T {
        f(&self.view.borrow())
    }
}

/// Draw a component straight from a model, with a fresh view, and return the
/// view the draw left behind. What remote control's `screen` uses, and what a
/// test of `render` can use when it starts from a model.
pub fn render_model<C: Component>(
    model: &app::Model,
    frame: &mut ratatui::Frame,
    area: Rect,
) -> C::View {
    let mut view = C::View::default();
    draw_props::<C>(&C::props(model), &mut view, frame, area);
    view
}

/// Draw both layers from props, uncached: [`render`](Component::render), then
/// [`overlay`](Component::overlay). What a draw from scratch is, and what a
/// test of a component's drawing calls.
pub fn draw_props<C: Component>(
    props: &C::Props,
    view: &mut C::View,
    frame: &mut ratatui::Frame,
    area: Rect,
) {
    C::render(props, view, frame, area);
    C::overlay(props, view, frame, area);
}

/// Copy `area`'s cells from one buffer to another; both must hold it.
fn copy(from: &Buffer, to: &mut Buffer, area: Rect) {
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            to[(x, y)].clone_from(&from[(x, y)]);
        }
    }
}

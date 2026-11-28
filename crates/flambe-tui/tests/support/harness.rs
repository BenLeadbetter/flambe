//! A component mounted on uniflow as the app mounts it: a reader of a model the
//! test changes underneath it, and a context that records what it dispatches.
//!
//! [`Harness`] covers what only a mounted component shows. Its view keeps the
//! layout of the last draw for the next key, as in the app. A change to the
//! model reaches it through its reader. Its actions arrive at the context as
//! the store's [`Action`]s, after the mapping through `Intent` that every
//! component goes through. A component's pure behaviour, `on_key` and
//! `render` from props, is still tested from props alone.
//!
//! ```ignore
//! let ui = Harness::<Timeline>::new(frozen());
//! ui.draw(67, 12);
//! assert!(ui.press(KeyCode::Char('+')));
//! assert_eq!(ui.sent(), [Action::SetViewport(expected)]);
//! ```

use std::sync::{Arc, Mutex, Once};

use flambe_app as app;
use flambe_tui as tui;

use app::Action;
use tui::{Component, Mounted};

use super::{apply, press};

/// Install uniflow's manual executor, once for the whole test binary.
///
/// NOTE: the executor is process-global, and `init` sets it in two steps. A
/// second, concurrent `init` returns "already set" after the first step but
/// before the second, and its `Store::new` then spawns into no executor.
/// `Once` makes every test wait for the one init to finish.
pub fn init() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let _ = uniflow::manual_spawner::init();
    });
}

/// A context that keeps everything dispatched into it, in order.
///
/// uniflow's `Context` is made only by a store, so this is a store that
/// reduces nothing and writes each action down.
pub struct Sent {
    // NOTE: held so its channel stays open: the context sends into it.
    store: uniflow::Store<(), Action>,
    log: Arc<Mutex<Vec<Action>>>,
}

impl Sent {
    pub fn new() -> Sent {
        init();
        let log = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&log);
        let store = uniflow::Store::new((), move |(), action: Action| {
            sink.lock().expect("log").push(action);
        });
        Sent { store, log }
    }

    pub fn context(&self) -> uniflow::Context<Action> {
        self.store.context()
    }

    /// Everything dispatched since the last call. Runs the executor first, so
    /// what was sent has arrived.
    pub fn take(&self) -> Vec<Action> {
        uniflow::manual_spawner::step();
        std::mem::take(&mut *self.log.lock().expect("log"))
    }
}

/// A selector of props from the model, such as `flambe_tui::select::browser`.
pub type Select<P> = fn(&uniflow::Reader<app::Model>) -> uniflow::Reader<P>;

/// One component, mounted over a model the test controls.
pub struct Harness<C: Component> {
    state: uniflow::State<app::Model>,
    sent: Sent,
    mounted: Mounted<C>,
}

impl<C: Component> Harness<C> {
    /// Mount the component on `select`'s props of `model`.
    pub fn new(model: app::Model, select: Select<C::Props>) -> Harness<C> {
        let sent = Sent::new();
        let state = uniflow::State::new(model);
        let mounted = Mounted::new(select(&state.reader()), &sent.context());
        Harness {
            state,
            sent,
            mounted,
        }
    }

    pub fn model(&self) -> app::Model {
        use uniflow::Read;

        self.state.get()
    }

    /// Change the model underneath the component.
    pub fn set(&self, model: app::Model) {
        use uniflow::Write;

        self.state.set(model);
    }

    /// Change the model by running `actions` through the real reducer.
    pub fn apply(&self, actions: impl IntoIterator<Item = Action>) {
        self.set(apply(self.model(), actions));
    }

    /// What was dispatched since the last call.
    pub fn sent(&self) -> Vec<Action> {
        self.sent.take()
    }

    /// What was dispatched, then run through the reducer as the store would
    /// run it. Returns what was dispatched.
    pub fn settle(&self) -> Vec<Action> {
        let sent = self.sent();
        self.apply(sent.clone());
        sent
    }

    pub fn props(&self) -> C::Props {
        C::Props::clone(&self.mounted.props())
    }

    pub fn view<T>(&self, f: impl FnOnce(&C::View) -> T) -> T {
        self.mounted.view(f)
    }

    /// Draw the component across a `width` × `height` screen, through the
    /// mounted draw, cache included.
    pub fn draw(&self, width: u16, height: u16) -> ratatui::buffer::Buffer {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
                .expect("terminal");
        terminal
            .draw(|frame| self.mounted.draw(frame, frame.area()))
            .expect("draw");
        terminal.backend().buffer().clone()
    }

    /// Press a key, with shift for a capital. Returns whether the component
    /// took it.
    pub fn press(&self, code: crossterm::event::KeyCode) -> bool {
        let modifiers = match code {
            crossterm::event::KeyCode::Char(c) if c.is_uppercase() => {
                crossterm::event::KeyModifiers::SHIFT
            }
            _ => crossterm::event::KeyModifiers::NONE,
        };
        self.mounted.handle_key(press(code, modifiers))
    }

    /// Paste text into the terminal. Returns whether the component took it.
    pub fn paste(&self, text: &str) -> bool {
        self.mounted.handle_paste(text)
    }
}

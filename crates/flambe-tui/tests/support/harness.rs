//! A component mounted exactly as its parent mounts it: on a reader of props
//! the test holds in a `uniflow::State`, with a context that records the
//! intents it dispatches.
//!
//! This is the whole of a component's boundary. It sees nothing but its props,
//! and asks for nothing but intents, so a test gives it props and checks what
//! it asks for. Its view keeps the layout of the last draw for the next key, as
//! in the app, and a change to the props reaches it through its reader.
//!
//! ```ignore
//! let ui = Harness::<Timeline>::new(frozen());
//! ui.draw(67, 12);
//! assert!(ui.press(KeyCode::Char('+')));
//! assert_eq!(ui.sent(), [Intent::SetViewport { viewport: expected }]);
//! ```

use std::sync::{Arc, Mutex, Once};

use flambe_app as app;
use flambe_tui as tui;

use app::Intent;
use tui::{Component, Mounted};

use super::press;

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

/// A context that keeps every intent dispatched into it, in order.
///
/// uniflow's `Context` is made only by a store, so this is a store that
/// reduces nothing and writes each intent down.
pub struct Sent {
    // NOTE: held so its channel stays open: the context sends into it.
    store: uniflow::Store<(), Intent>,
    log: Arc<Mutex<Vec<Intent>>>,
}

impl Sent {
    pub fn new() -> Sent {
        init();
        let log = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&log);
        let store = uniflow::Store::new((), move |(), intent: Intent| {
            sink.lock().expect("log").push(intent);
        });
        Sent { store, log }
    }

    pub fn context(&self) -> uniflow::Context<Intent> {
        self.store.context()
    }

    /// Everything dispatched since the last call. Runs the executor first, so
    /// what was sent has arrived.
    pub fn take(&self) -> Vec<Intent> {
        uniflow::manual_spawner::step();
        std::mem::take(&mut *self.log.lock().expect("log"))
    }
}

/// One component, mounted on props the test controls.
pub struct Harness<C: Component> {
    state: uniflow::State<C::Props>,
    sent: Sent,
    mounted: Mounted<C>,
}

impl<C: Component> Harness<C> {
    /// Mount the component on `props`.
    pub fn new(props: C::Props) -> Harness<C> {
        let sent = Sent::new();
        let state = uniflow::State::new(props);
        let mounted = Mounted::new(state.reader(), &sent.context());
        Harness {
            state,
            sent,
            mounted,
        }
    }

    /// Change the props underneath the component.
    pub fn set(&self, props: C::Props) {
        use uniflow::Write;

        self.state.set(props);
    }

    /// The props the component is mounted on now.
    pub fn props(&self) -> C::Props {
        C::Props::clone(&self.mounted.props())
    }

    /// The intents dispatched since the last call.
    pub fn sent(&self) -> Vec<Intent> {
        self.sent.take()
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

//! Shared test scaffolding: fixture states over `flambe_core::testing`'s
//! captures, run through the TUI's real reducer wrapped around a stand-in for
//! the application's ([`app`]); each component's props of them ([`props`]);
//! drawing into ratatui's `TestBackend`; and a [`harness`] that mounts a
//! component on props the test holds.
//!
//! A component is tested at its boundary only: it is given props and its
//! intents are checked. The reducers here only make realistic fixtures (a
//! capture, a call stack, a filter's answer) to take props from.
#![allow(dead_code)]

pub mod app;
pub mod harness;
pub mod props;

use crossterm::event::KeyEvent;

use flambe_core as core;
use flambe_tui as tui;

use core::testing::Scripted;
use tui::{Request, State};

/// Run `requests` through the TUI's reducer, wrapped around the stand-in for
/// the application's ([`app::reduce`]), as the store would.
pub fn apply<R: Into<Request>>(state: State, requests: impl IntoIterator<Item = R>) -> State {
    let (reducer, _) = tui::store::wrap(app::reduce, core::Model::default());
    requests.into_iter().fold(state, |state, request| {
        let action = tui::store::Action::<core::Intent>::from(request.into());
        reducer(state, action).0
    })
}

/// Move the keys to `pane`.
pub fn focus(pane: tui::model::Pane) -> Request {
    Request::Tui(tui::Intent::Focus { pane })
}

/// Show `viewport` in the timeline.
pub fn viewport(viewport: core::viewport::Viewport) -> Request {
    Request::App(core::Intent::SetViewport { viewport })
}

/// Select `call`, moving the timeline to `viewport` if there is one.
pub fn select(call: core::CallRef, viewport: Option<core::viewport::Viewport>) -> Request {
    Request::App(core::Intent::SelectCall {
        thread: call.thread.0,
        depth: call.depth,
        index: call.index,
        viewport,
    })
}

/// A launch config, as the application makes one from the CLI's arguments:
/// `env` is `NAME=VALUE` pairs.
pub fn spec(
    program: &str,
    args: &[impl AsRef<str>],
    cwd: Option<&str>,
    env: &[impl AsRef<str>],
) -> Result<core::LaunchSpec, std::sync::Arc<str>> {
    let mut spec = core::LaunchSpec::new(program, args);
    spec.cwd = cwd.map(std::sync::Arc::from);
    for pair in env {
        let (name, value) = pair.as_ref().split_once('=').ok_or("not NAME=VALUE")?;
        spec = spec.with_env(name, value);
    }
    Ok(spec)
}

/// `app`, with the TUI's model as it starts.
pub fn state(app: core::Model) -> State {
    State {
        app,
        tui: tui::Model::default(),
    }
}

/// A recording of `script` (`freeze` false) or its frozen capture.
pub fn recorded(script: Vec<Scripted>, dropped: u64, freeze: bool) -> State {
    recorded_with(&[], script, dropped, freeze)
}

/// [`recorded`], with the functions at these offsets in the fake module
/// instrumented first, in probe order, so `Scripted::Enter(0, ..)` is a call
/// of the first.
pub fn recorded_with(
    functions: &[u64],
    script: Vec<Scripted>,
    dropped: u64,
    freeze: bool,
) -> State {
    let capture = core::testing::capture(functions, &script, dropped, freeze);
    state(core::testing::recording(capture))
}

/// Draw with `f` into a `width` × `height` buffer.
pub fn buffer(
    width: u16,
    height: u16,
    f: impl FnOnce(&mut ratatui::Frame, ratatui::layout::Rect),
) -> ratatui::buffer::Buffer {
    let mut terminal =
        ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| f(frame, frame.area())).unwrap();
    terminal.backend().buffer().clone()
}

pub fn row(buffer: &ratatui::buffer::Buffer, y: u16) -> String {
    (0..buffer.area.width)
        .map(|x| buffer[(x, y)].symbol())
        .collect()
}

pub fn text(buffer: &ratatui::buffer::Buffer) -> String {
    (0..buffer.area.height)
        .map(|y| row(buffer, y))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn press(
    code: crossterm::event::KeyCode,
    modifiers: crossterm::event::KeyModifiers,
) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

pub fn with_kind(mut key: KeyEvent, kind: crossterm::event::KeyEventKind) -> KeyEvent {
    key.kind = kind;
    key
}

/// A recording, and the same recording a poll later: only its capture has
/// moved on, by a thread state.
pub fn recording_and_polled() -> (State, State) {
    let recording = recorded(vec![], 0, false);
    let later = recorded(
        vec![Scripted::ThreadState {
            thread: 259,
            timestamp: 1_000_000,
            state: core::RunState::Running,
        }],
        0,
        false,
    );
    assert_ne!(
        recording.app.capture, later.app.capture,
        "the poll moved it on"
    );
    let mut polled = recording.clone();
    std::sync::Arc::make_mut(&mut polled.app).capture = later.app.capture.clone();
    (recording, polled)
}

/// `state` after the reducers have run `requests`, as the store would: the
/// next fixture, when a test follows a component's intents to the props they
/// lead to.
pub fn then(state: State, requests: impl IntoIterator<Item = Request>) -> State {
    apply(state, requests)
}

/// The intents `ui` sent since the last call, followed: `state` becomes what
/// the reducers make of them, and `ui` is set to `props` of it. For a test
/// that walks a component through several steps, each depending on the last.
pub fn follow<C: flambe_tui::Component>(
    ui: &harness::Harness<C>,
    state: &mut State,
    props: fn(&State) -> C::Props,
) -> Vec<Request> {
    let sent = ui.sent();
    *state = then(state.clone(), sent.clone());
    ui.set(props(state));
    sent
}

/// A [`harness::Harness`] that follows its component's intents through the
/// reducers, for a test that walks it through many steps: [`Driven::settle`]
/// is [`follow`] on the state it keeps.
pub struct Driven<C: flambe_tui::Component> {
    ui: harness::Harness<C>,
    state: std::cell::RefCell<State>,
    props: fn(&State) -> C::Props,
}

impl<C: flambe_tui::Component> Driven<C> {
    pub fn new(state: State, props: fn(&State) -> C::Props) -> Driven<C> {
        Driven {
            ui: harness::Harness::new(props(&state)),
            state: std::cell::RefCell::new(state),
            props,
        }
    }

    /// The intents sent since the last call, and the props they lead to set.
    pub fn settle(&self) -> Vec<Request> {
        follow(&self.ui, &mut self.state.borrow_mut(), self.props)
    }

    /// Change the state by `requests`, and the props with it.
    pub fn apply<R: Into<Request>>(&self, requests: impl IntoIterator<Item = R>) {
        let state = apply(self.state.borrow().clone(), requests);
        self.ui.set((self.props)(&state));
        *self.state.borrow_mut() = state;
    }

    pub fn state(&self) -> State {
        self.state.borrow().clone()
    }
}

impl<C: flambe_tui::Component> std::ops::Deref for Driven<C> {
    type Target = harness::Harness<C>;

    fn deref(&self) -> &harness::Harness<C> {
        &self.ui
    }
}

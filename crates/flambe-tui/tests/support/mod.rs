//! Shared test scaffolding: fixture models built by the real reducer over the
//! scripted backend, and each component's props of them ([`props`]); drawing
//! into ratatui's `TestBackend`; and a [`harness`] that mounts a component on
//! props the test holds.
//!
//! A component is tested at its boundary only: it is given props and its
//! intents are checked. The reducer here only makes realistic fixtures (a
//! capture, a call stack, a filter's answer) to take props from.
#![allow(dead_code)]

pub mod harness;
pub mod props;

use crossterm::event::KeyEvent;
use std::ops::ControlFlow;

use flambe_acquisition as acquisition;
use flambe_app as app;

use app::Action;

/// Run `actions` through the real reducer. A filter's scan, which the store
/// runs as an effect, is run here on the spot, so the model comes back with
/// its answer in.
pub fn apply(model: app::Model, actions: impl IntoIterator<Item = Action>) -> app::Model {
    actions.into_iter().fold(model, |model, action| {
        let (model, command) = app::reduce(model, action);
        let Some(app::Command::Filter {
            scan: ticket,
            functions,
            filter,
            within,
        }) = command
        else {
            return model;
        };
        let on = |_: &[u32]| ControlFlow::Continue(());
        let shown =
            app::browser::scan(&functions, &filter, &within, on).expect("nothing stops the scan");
        let filtered = Action::Filtered {
            scan: ticket,
            filter,
            shown,
            complete: true,
        };
        app::reduce(model, filtered).0
    })
}

/// Run `script` through a recording, as the store would, and return the model
/// with it recording (`freeze` false) or frozen.
pub fn recorded(
    script: Vec<acquisition::testing::Scripted>,
    dropped: u64,
    freeze: bool,
) -> app::Model {
    recorded_with(&[], script, dropped, freeze)
}

/// [`recorded`], with the functions at these offsets in the fake module
/// instrumented first, in probe order, so `Scripted::Enter(0, ..)` is a call
/// of the first.
pub fn recorded_with(
    functions: &[u64],
    script: Vec<acquisition::testing::Scripted>,
    dropped: u64,
    freeze: bool,
) -> app::Model {
    let mut session = acquisition::testing::session_with(script, dropped);
    for &offset in functions {
        session
            .instrument(&acquisition::FunctionSpec::Address(
                acquisition::testing::BASE + offset,
            ))
            .unwrap();
    }
    let target = app::Target {
        pid: session.pid(),
        backend: session.backend_info().clone(),
        kind: app::TargetKind::Attached,
    };
    let id = session.start_capture().unwrap();
    let snapshot = session.poll().unwrap();
    let mut actions = vec![
        Action::Attach(session.pid()),
        Action::Attached(target),
        Action::ToggleRecording,
        Action::RecordingStarted(id),
        Action::CaptureAdvanced(snapshot),
    ];
    if freeze {
        actions.push(Action::ToggleRecording);
        actions.push(Action::CaptureFrozen(session.freeze().unwrap()));
    }
    apply(app::Model::default(), actions)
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
pub fn recording_and_polled() -> (app::Model, app::Model) {
    let recording = recorded(vec![], 0, false);
    let later = recorded(
        vec![acquisition::testing::Scripted::ThreadState {
            thread: 259,
            timestamp: 1_000_000,
            state: acquisition::RunState::Running,
        }],
        0,
        false,
    );
    assert_ne!(recording.capture, later.capture, "the poll moved it on");
    let polled = app::Model::new(app::ModelInner {
        capture: later.capture.clone(),
        ..app::ModelInner::clone(&recording)
    });
    (recording, polled)
}

/// `model` after the reducer has run `intents`, as the store would: the next
/// fixture, when a test follows a component's intents to the props they lead
/// to.
pub fn then(model: app::Model, intents: impl IntoIterator<Item = app::Intent>) -> app::Model {
    apply(model, intents.into_iter().map(Action::from))
}

/// The intents `ui` sent since the last call, followed: `model` becomes what
/// the reducer makes of them, and `ui` is set to `props` of it. For a test
/// that walks a component through several steps, each depending on the last.
pub fn follow<C: flambe_tui::Component>(
    ui: &harness::Harness<C>,
    model: &mut app::Model,
    props: fn(&app::Model) -> C::Props,
) -> Vec<app::Intent> {
    let sent = ui.sent();
    *model = then(model.clone(), sent.clone());
    ui.set(props(model));
    sent
}

/// A [`harness::Harness`] that follows its component's intents through the
/// reducer, for a test that walks it through many steps: [`Driven::settle`]
/// is [`follow`] on the model it keeps.
pub struct Driven<C: flambe_tui::Component> {
    ui: harness::Harness<C>,
    model: std::cell::RefCell<app::Model>,
    props: fn(&app::Model) -> C::Props,
}

impl<C: flambe_tui::Component> Driven<C> {
    pub fn new(model: app::Model, props: fn(&app::Model) -> C::Props) -> Driven<C> {
        Driven {
            ui: harness::Harness::new(props(&model)),
            model: std::cell::RefCell::new(model),
            props,
        }
    }

    /// The intents sent since the last call, and the props they lead to set.
    pub fn settle(&self) -> Vec<app::Intent> {
        follow(&self.ui, &mut self.model.borrow_mut(), self.props)
    }

    /// Change the model by `actions`, and the props with it.
    pub fn apply(&self, actions: impl IntoIterator<Item = Action>) {
        let model = apply(self.model.borrow().clone(), actions);
        self.ui.set((self.props)(&model));
        *self.model.borrow_mut() = model;
    }

    pub fn model(&self) -> app::Model {
        self.model.borrow().clone()
    }
}

impl<C: flambe_tui::Component> std::ops::Deref for Driven<C> {
    type Target = harness::Harness<C>;

    fn deref(&self) -> &harness::Harness<C> {
        &self.ui
    }
}

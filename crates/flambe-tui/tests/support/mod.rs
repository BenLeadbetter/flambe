//! Shared test scaffolding: models built by the real reducer over the scripted
//! backend, drawing into ratatui's `TestBackend`, and a [`harness`] that
//! mounts a component on uniflow.
#![allow(dead_code)]

pub mod harness;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::ops::ControlFlow;

use flambe_app::browser::scan;
use flambe_app::{Action, Command, Model, Target, reduce};
use flambe_aquisition::FunctionSpec;
use flambe_aquisition::testing::{BASE, Scripted, session_with};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::{Frame, Terminal, backend::TestBackend};

/// Run `actions` through the real reducer. A filter's scan, which the store
/// runs as an effect, is run here on the spot, so the model comes back with
/// its answer in.
pub fn apply(model: Model, actions: impl IntoIterator<Item = Action>) -> Model {
    actions.into_iter().fold(model, |model, action| {
        let (model, command) = reduce(model, action);
        let Some(Command::Filter {
            scan: ticket,
            functions,
            filter,
            within,
        }) = command
        else {
            return model;
        };
        let on = |_: &[u32]| ControlFlow::Continue(());
        let shown = scan(&functions, &filter, &within, on).expect("nothing stops the scan");
        let filtered = Action::Filtered {
            scan: ticket,
            filter,
            shown,
            complete: true,
        };
        reduce(model, filtered).0
    })
}

/// Run `script` through a recording, as the store would, and return the model
/// with it recording (`freeze` false) or frozen.
pub fn recorded(script: Vec<Scripted>, dropped: u64, freeze: bool) -> Model {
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
) -> Model {
    let mut session = session_with(script, dropped);
    for &offset in functions {
        session
            .instrument(&FunctionSpec::Address(BASE + offset))
            .unwrap();
    }
    let target = Target {
        pid: session.pid(),
        backend: session.backend_info().clone(),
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
    apply(Model::default(), actions)
}

/// Draw with `f` into a `width` × `height` buffer.
pub fn buffer(width: u16, height: u16, f: impl FnOnce(&mut Frame, Rect)) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| f(frame, frame.area())).unwrap();
    terminal.backend().buffer().clone()
}

pub fn row(buffer: &Buffer, y: u16) -> String {
    (0..buffer.area.width)
        .map(|x| buffer[(x, y)].symbol())
        .collect()
}

pub fn text(buffer: &Buffer) -> String {
    (0..buffer.area.height)
        .map(|y| row(buffer, y))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn press(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

pub fn with_kind(mut key: KeyEvent, kind: KeyEventKind) -> KeyEvent {
    key.kind = kind;
    key
}

//! The shell, drawn from a plain model into ratatui's `TestBackend`: no store,
//! no terminal, no process.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use flambe_app::{Action, Intent, Model, Notice, Target, reduce};
use flambe_aquisition::RunState;
use flambe_aquisition::testing::{Scripted, session_with};
use flambe_tui::{Shell, action_for};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use uniflow::{Read, Write};

fn screen(model: &Model) -> String {
    let mut terminal = Terminal::new(TestBackend::new(100, 10)).unwrap();
    terminal
        .draw(|f| {
            flambe_tui::shell::draw(f, model);
        })
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A model recording a capture of three thread states, with five events
/// dropped.
fn recording() -> Model {
    let script = (0..3)
        .map(|i| Scripted::ThreadState {
            thread: 259,
            timestamp: 1_000_000_000 + i * 500_000_000,
            state: RunState::Running,
        })
        .collect();
    let mut session = session_with(script, 5);
    let target = Target {
        pid: session.pid(),
        backend: session.backend_info().clone(),
    };
    let id = session.start_capture().unwrap();
    let snapshot = session.poll().unwrap();
    [
        Action::Attach(session.pid()),
        Action::Attached(target),
        Action::ToggleRecording,
        Action::RecordingStarted(id),
        Action::CaptureAdvanced(snapshot),
    ]
    .into_iter()
    .fold(Model::default(), |m, a| reduce(m, a).0)
}

#[test]
fn the_header_says_what_is_being_recorded() {
    let text = screen(&recording());
    assert!(text.contains("Process: 4242 (fake)"), "{text}");
    assert!(text.contains("Recording: ON"), "{text}");
    assert!(text.contains("1.00s capture"), "{text}");
    assert!(text.contains("1 threads"), "{text}");
    assert!(!text.contains("samples"), "nothing is sampled: {text}");
    assert!(text.contains("0 calls"), "{text}");
    assert!(text.contains("5 events dropped"), "{text}");
    assert!(text.contains("[space] freeze"), "{text}");
}

#[test]
fn detached_says_so_and_shows_the_notice() {
    let model = Model {
        notice: Some(Notice::error("could not attach to pid 1: no such process")),
        ..Model::default()
    };
    let text = screen(&model);
    assert!(text.contains("Process: none"), "{text}");
    assert!(text.contains("Recording: OFF"), "{text}");
    assert!(text.contains("could not attach to pid 1"), "{text}");
    assert!(text.contains("[space] record"), "{text}");
}

fn press(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

#[test]
fn space_records_and_q_or_ctrl_c_quits() {
    let action = |k| action_for(k, 80).map(|a: Intent| format!("{a:?}"));
    assert_eq!(
        action(press(KeyCode::Char(' '), KeyModifiers::NONE)).as_deref(),
        Some("ToggleRecording")
    );
    assert_eq!(
        action(press(KeyCode::Char('q'), KeyModifiers::NONE)).as_deref(),
        Some("Quit")
    );
    assert_eq!(
        action(press(KeyCode::Char('c'), KeyModifiers::CONTROL)).as_deref(),
        Some("Quit")
    );
    assert_eq!(action(press(KeyCode::Char('c'), KeyModifiers::NONE)), None);
}

#[test]
fn releasing_space_does_not_toggle_again() {
    let mut release = press(KeyCode::Char(' '), KeyModifiers::NONE);
    release.kind = KeyEventKind::Release;
    assert!(action_for(release, 80).is_none());
}

#[test]
fn the_shell_reads_down_and_dispatches_up() {
    // A plain `State` stands in for the app store going down, and a store that
    // only records what it is sent stands in for it going up. The shell cannot
    // tell either from the real thing.
    uniflow::manual_spawner::init().expect("executor");
    let state = uniflow::State::new(Model::default());
    let sent = uniflow::Store::new(Vec::<String>::new(), |mut log: Vec<String>, a: Action| {
        log.push(format!("{a:?}"));
        log
    });
    let shell = Shell::new(state.reader(), sent.context());

    state.set(recording());
    let mut terminal = Terminal::new(TestBackend::new(100, 10)).unwrap();
    terminal.draw(|f| shell.draw(f)).unwrap();
    let drawn = format!("{:?}", terminal.backend().buffer());
    assert!(drawn.contains("Recording: ON"), "{drawn}");

    assert!(shell.handle_key(press(KeyCode::Char(' '), KeyModifiers::NONE)));
    assert!(!shell.handle_key(press(KeyCode::Char('x'), KeyModifiers::NONE)));
    // An arrow moves by a column of the lanes as last drawn: 100 wide, less
    // `tid 259 ` for the label.
    assert!(shell.handle_key(press(KeyCode::Right, KeyModifiers::NONE)));
    uniflow::manual_spawner::step();
    assert_eq!(
        sent.get(),
        [
            "ToggleRecording",
            "MoveCursor { by: 1, columns: 92, extend: false }"
        ]
    );
}

#[test]
fn arrows_move_shift_selects_and_escape_clears() {
    let action = |code, modifiers| action_for(press(code, modifiers), 40).map(|a| format!("{a:?}"));
    let moved = |by: i32, extend: bool| {
        Some(format!(
            "MoveCursor {{ by: {by}, columns: 40, extend: {extend} }}"
        ))
    };
    assert_eq!(action(KeyCode::Left, KeyModifiers::NONE), moved(-1, false));
    assert_eq!(action(KeyCode::Right, KeyModifiers::SHIFT), moved(1, true));
    assert_eq!(
        action(KeyCode::Char('h'), KeyModifiers::NONE),
        moved(-1, false)
    );
    assert_eq!(
        action(KeyCode::Char('L'), KeyModifiers::SHIFT),
        moved(1, true)
    );
    assert_eq!(
        action(KeyCode::Esc, KeyModifiers::NONE).as_deref(),
        Some("ClearSelection")
    );
}

#[test]
fn holding_an_arrow_keeps_moving_but_holding_space_does_not_toggle() {
    let mut repeat = press(KeyCode::Right, KeyModifiers::NONE);
    repeat.kind = KeyEventKind::Repeat;
    assert!(action_for(repeat, 40).is_some());
    repeat.code = KeyCode::Char(' ');
    assert!(action_for(repeat, 40).is_none());
}

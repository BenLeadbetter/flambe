//! The shell: how it lays out and routes keys to its components, and the one
//! glue test that a mounted component really reads down and dispatches up.
//! Each component's own behaviour is tested from its props in its own file.

mod support;

use crossterm::event::{KeyCode, KeyEventKind, KeyModifiers};
use flambe_app::{Action, Model, Notice};
use flambe_aquisition::RunState;
use flambe_aquisition::testing::Scripted;
use flambe_tui::Shell;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use uniflow::{Read, Write};

use support::{buffer, press, recorded, text, with_kind};

fn recording() -> Model {
    let script = (0..3)
        .map(|i| Scripted::ThreadState {
            thread: 259,
            timestamp: 1_000_000_000 + i * 500_000_000,
            state: RunState::Running,
        })
        .collect();
    recorded(script, 5, false)
}

fn screen(model: &Model) -> String {
    text(&buffer(100, 10, |f, _| {
        flambe_tui::shell::draw(f, model);
    }))
}

#[test]
fn the_shell_stacks_lanes_over_a_footer_of_notice_status_and_keys() {
    let model = Model {
        notice: Some(Notice::error("could not attach to pid 1: no such process")),
        ..Model::default()
    };
    let text = screen(&model);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with("Not attached."), "{text}");
    assert!(lines[7].starts_with("could not attach to pid 1"), "{text}");
    assert!(lines[8].starts_with("Process: none"), "{text}");
    assert!(lines[9].starts_with("[space] record"), "{text}");
}

#[test]
fn remote_controls_screen_is_the_shells_drawing() {
    let model = recording();
    let (text, columns) = flambe_tui::screen_text(&model, 100, 10);
    let drawn: Vec<String> = screen(&model)
        .lines()
        .map(|l| l.trim_end().to_string())
        .collect();
    assert_eq!(text, drawn.join("\n"));
    assert_eq!(columns, 92, "100 wide, less `tid 259 ` for the label");
}

/// A plain `State` stands in for the app store going down, and a store that
/// only records what it is sent stands in for it going up. No component can
/// tell either from the real thing.
fn mounted() -> (
    uniflow::State<Model>,
    uniflow::Store<Vec<String>, Action>,
    Shell,
) {
    // NOTE: the executor is process-global; a second init in this binary fails
    // harmlessly.
    let _ = uniflow::manual_spawner::init();
    let state = uniflow::State::new(Model::default());
    let sent = uniflow::Store::new(Vec::<String>::new(), |mut log: Vec<String>, a: Action| {
        log.push(format!("{a:?}"));
        log
    });
    let shell = Shell::new(state.reader(), sent.context());
    (state, sent, shell)
}

#[test]
fn the_shell_reads_down_and_dispatches_up() {
    let (state, sent, shell) = mounted();

    state.set(recording());
    let mut terminal = Terminal::new(TestBackend::new(100, 10)).unwrap();
    terminal.draw(|f| shell.draw(f)).unwrap();
    let drawn = format!("{:?}", terminal.backend().buffer());
    assert!(drawn.contains("Recording: ON"), "{drawn}");
    assert_eq!(shell.lane_columns(), 92);

    // The key bar's key, then the lanes' key with the width they were drawn
    // at, then a key nothing takes.
    assert!(shell.handle_key(press(KeyCode::Char(' '), KeyModifiers::NONE)));
    assert!(shell.handle_key(press(KeyCode::Right, KeyModifiers::NONE)));
    assert!(!shell.handle_key(press(KeyCode::Char('x'), KeyModifiers::NONE)));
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
fn a_released_key_reaches_no_component() {
    let (_state, sent, shell) = mounted();
    for code in [KeyCode::Char(' '), KeyCode::Right, KeyCode::Char('q')] {
        let release = with_kind(press(code, KeyModifiers::NONE), KeyEventKind::Release);
        assert!(!shell.handle_key(release));
    }
    uniflow::manual_spawner::step();
    assert!(sent.get().is_empty());
}

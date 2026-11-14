//! The shell: how it lays out and routes keys to its components, and the one
//! glue test that a mounted component really reads down and dispatches up.
//! Each component's own behaviour is tested from its props in its own file.

mod support;

use crossterm::event::{KeyCode, KeyEventKind, KeyModifiers};
use flambe_app::{Action, Model, Notice, Pane};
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
    assert!(lines[0].starts_with(" Threads"), "{text}");
    assert!(lines[2].starts_with("Not attached."), "{text}");
    assert!(lines[7].starts_with("could not attach to pid 1"), "{text}");
    assert!(lines[8].starts_with("Process: none"), "{text}");
    assert!(lines[9].starts_with("[space] record"), "{text}");
}

#[test]
fn the_timeline_runs_beside_the_browser_and_both_close_on_one_row() {
    let text = flambe_tui::screen_text(&recording(), 100, 20);
    let lines: Vec<Vec<char>> = text.lines().map(|l| l.chars().collect()).collect();
    let at = |y: usize, x: usize| lines[y].get(x).copied().unwrap_or(' ');
    assert!(
        text.lines().next().unwrap().starts_with(" Threads"),
        "{text}"
    );
    // 65 columns of timeline, then the browser's left edge.
    assert_eq!(at(0, 65), '┌', "{text}");
    // The row above the three footer lines closes both.
    assert_eq!(at(16, 0), '─', "{text}");
    assert_eq!(at(16, 65), '└', "{text}");
}

#[test]
fn remote_controls_screen_is_the_shells_drawing() {
    let model = recording();
    let text = flambe_tui::screen_text(&model, 100, 10);
    let drawn: Vec<String> = screen(&model)
        .lines()
        .map(|l| l.trim_end().to_string())
        .collect();
    assert_eq!(text, drawn.join("\n"));
}

/// A plain `State` stands in for the app store going down, and a store that
/// only records what it is sent stands in for it going up. No component can
/// tell either from the real thing.
fn mounted() -> (
    uniflow::State<Model>,
    uniflow::Store<Vec<String>, Action>,
    Shell,
) {
    // NOTE: the executor is process-global, and `init` sets it in two steps.
    // A second, concurrent `init` returns "already set" after the first step
    // but before the second, and its `Store::new` then spawns into no executor.
    // `Once` makes every test wait for the one init to finish.
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let _ = uniflow::manual_spawner::init();
    });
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

    // The key bar's keys, then the browser's (it has the focus), then a key
    // nothing takes.
    assert!(shell.handle_key(press(KeyCode::Char(' '), KeyModifiers::NONE)));
    assert!(shell.handle_key(press(KeyCode::Char('T'), KeyModifiers::SHIFT)));
    assert!(shell.handle_key(press(KeyCode::Char('/'), KeyModifiers::NONE)));
    assert!(!shell.handle_key(press(KeyCode::Char('x'), KeyModifiers::NONE)));
    uniflow::manual_spawner::step();
    assert_eq!(
        sent.get(),
        ["ToggleRecording", "Focus(Timeline)", "EditFilter(true)"]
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

#[test]
fn keys_go_to_the_pane_with_the_focus() {
    let (state, sent, shell) = mounted();
    let frozen = support::apply(
        support::recorded_with(
            &[0x20],
            vec![Scripted::Enter(0, 259, 100), Scripted::Exit(0, 259, 200)],
            0,
            true,
        ),
        [Action::Focus(Pane::Timeline)],
    );
    state.set(frozen.clone());
    // The timeline takes `l` and `/` is not its key, so it is no one's.
    assert!(shell.handle_key(press(KeyCode::Char('l'), KeyModifiers::NONE)));
    assert!(!shell.handle_key(press(KeyCode::Char('/'), KeyModifiers::NONE)));

    state.set(support::apply(frozen, [Action::Focus(Pane::Browser)]));
    // Now the browser takes `/`, and the timeline does not take `l`.
    assert!(shell.handle_key(press(KeyCode::Char('/'), KeyModifiers::NONE)));
    assert!(!shell.handle_key(press(KeyCode::Char('l'), KeyModifiers::NONE)));
    uniflow::manual_spawner::step();
    let sent = sent.get();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent[0].starts_with("SelectCall(Some(CallRef"), "{sent:?}");
    assert_eq!(sent[1], "EditFilter(true)");
}

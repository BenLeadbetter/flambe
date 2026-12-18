//! The shell: how it lays out and routes keys to its components, mounted on
//! uniflow over a model that changes underneath it. Each component's own
//! behaviour is tested in its own file, from its props and mounted on the
//! [harness](support::harness).

mod support;

use crossterm::event::{KeyCode, KeyModifiers};

use flambe_core as core;
use flambe_tui as tui;

use core::Intent;
use core::testing::Scripted;
use tui::Request;
use tui::Shell;
use tui::State;
use tui::model::Pane;

use support::harness::Sent;
use support::{buffer, press, recorded, text, with_kind};

fn recording() -> State {
    let script = (0..3)
        .map(|i| Scripted::ThreadState {
            thread: 259,
            timestamp: 1_000_000_000 + i * 500_000_000,
            state: core::RunState::Running,
        })
        .collect();
    recorded(script, 5, false)
}

fn screen(model: &State) -> String {
    text(&buffer(100, 10, |f, _| {
        tui::shell::draw(f, &support::props::shell(model));
    }))
}

#[test]
fn the_shell_stacks_lanes_over_a_footer_of_notice_status_and_keys() {
    let model = support::state(core::Model::new(core::ModelInner {
        notice: Some(core::Notice::error(
            "could not attach to pid 1: no such process",
        )),
        ..core::ModelInner::default()
    }));
    let text = screen(&model);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with(" Threads"), "{text}");
    assert!(lines[2].trim().starts_with("Not attached."), "{text}");
    assert!(lines[7].starts_with("could not attach to pid 1"), "{text}");
    assert!(lines[8].starts_with("Process: none"), "{text}");
    assert!(lines[9].starts_with("[space] record"), "{text}");
}

#[test]
fn the_timeline_runs_beside_the_browser_and_both_close_on_one_row() {
    let text = tui::screen_text(&support::props::shell(&recording()), 100, 20);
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
fn the_inspector_sits_over_the_browser_at_the_golden_section() {
    // 17 rows over the footer: the inspector takes 38.2% of them, 6, and the
    // tab area the other 11, the tab bar's row over the browser's ten.
    let text = tui::screen_text(&support::props::shell(&recording()), 100, 20);
    let lines: Vec<&str> = text.lines().collect();
    let right = |y: usize| lines[y].chars().skip(65).collect::<String>();
    assert!(right(0).starts_with("┌ Inspector "), "{text}");
    assert!(right(1).contains("No call selected."), "{text}");
    assert!(right(5).starts_with('└'), "{text}");
    assert!(
        right(6).contains("[B] Symbols"),
        "the tab bar below it:\n{text}"
    );
    assert!(right(7).starts_with('┌'), "the browser below that:\n{text}");
}

#[test]
fn remote_controls_screen_is_the_shells_drawing() {
    let model = recording();
    let text = tui::screen_text(&support::props::shell(&model), 100, 10);
    let drawn: Vec<String> = screen(&model)
        .lines()
        .map(|l| l.trim_end().to_string())
        .collect();
    assert_eq!(text, drawn.join("\n"));
}

/// A plain `State` of props stands in for the binary's selected props going
/// down, and a context that only records the intents it is sent stands in for
/// the store going up. No component can tell either from the real thing.
fn mounted() -> (uniflow::State<tui::shell::Props>, Sent, Shell) {
    let sent = Sent::new();
    let state = uniflow::State::new(support::props::shell(&State::default()));
    let shell = Shell::new(state.reader(), sent.context());
    (state, sent, shell)
}

#[test]
fn the_shell_reads_down_and_dispatches_up() {
    use uniflow::Write;

    let (state, sent, shell) = mounted();

    state.set(support::props::shell(&recording()));
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 10)).unwrap();
    terminal.draw(|f| shell.draw(f)).unwrap();
    let drawn = format!("{:?}", terminal.backend().buffer());
    assert!(drawn.contains("Recording: ON"), "{drawn}");

    // The key bar's keys, then the browser's (it has the focus), then a key
    // nothing takes.
    assert!(shell.handle_key(press(KeyCode::Char(' '), KeyModifiers::NONE)));
    assert!(shell.handle_key(press(KeyCode::Char('T'), KeyModifiers::SHIFT)));
    assert!(shell.handle_key(press(KeyCode::Char('/'), KeyModifiers::NONE)));
    assert!(!shell.handle_key(press(KeyCode::Char('x'), KeyModifiers::NONE)));
    assert_eq!(
        sent.take(),
        [
            Request::App(Intent::ToggleRecording),
            Request::Tui(tui::Intent::Focus {
                pane: Pane::Timeline
            }),
            Request::Tui(tui::Intent::EditFilter { on: true })
        ]
    );
}

#[test]
fn a_released_key_reaches_no_component() {
    let (_state, sent, shell) = mounted();
    for code in [KeyCode::Char(' '), KeyCode::Right, KeyCode::Char('q')] {
        let release = with_kind(
            press(code, KeyModifiers::NONE),
            crossterm::event::KeyEventKind::Release,
        );
        assert!(!shell.handle_key(release));
    }
    assert!(sent.take().is_empty());
}

#[test]
fn keys_go_to_the_pane_with_the_focus() {
    use uniflow::Write;

    let (state, sent, shell) = mounted();
    let frozen = support::apply(
        support::recorded_with(
            &[0x20],
            vec![Scripted::Enter(0, 259, 100), Scripted::Exit(0, 259, 200)],
            0,
            true,
        ),
        [support::focus(Pane::Timeline)],
    );
    state.set(support::props::shell(&frozen.clone()));
    // The timeline takes `l` and `/` is not its key, so it is no one's.
    assert!(shell.handle_key(press(KeyCode::Char('l'), KeyModifiers::NONE)));
    assert!(!shell.handle_key(press(KeyCode::Char('/'), KeyModifiers::NONE)));

    state.set(support::props::shell(&support::apply(
        frozen,
        [support::focus(Pane::Browser)],
    )));
    // Now the browser takes `/`, and the timeline does not take `l`.
    assert!(shell.handle_key(press(KeyCode::Char('/'), KeyModifiers::NONE)));
    assert!(!shell.handle_key(press(KeyCode::Char('l'), KeyModifiers::NONE)));
    let first = core::CallRef {
        thread: core::ThreadId(259),
        depth: 0,
        index: 0,
    };
    assert_eq!(
        sent.take(),
        [
            Request::App(Intent::SelectCall {
                thread: first.thread.0,
                depth: first.depth,
                index: first.index,
                viewport: None
            }),
            Request::Tui(tui::Intent::EditFilter { on: true })
        ]
    );
}

#[test]
fn the_call_stack_tab_takes_the_browsers_place_until_the_browser_has_the_focus() {
    let model = recording();
    let right = |model: &State| {
        let text = tui::screen_text(&support::props::shell(model), 100, 20);
        text.lines()
            .nth(7)
            .map(|l| l.chars().skip(65).collect::<String>())
            .unwrap_or_default()
    };
    assert!(right(&model).starts_with("┌ Symbols"), "{}", right(&model));

    let model = support::apply(model, [support::focus(Pane::CallStack)]);
    assert!(
        right(&model).starts_with("┌ Call stack"),
        "{}",
        right(&model)
    );
    let model = support::apply(model, [support::focus(Pane::Timeline)]);
    assert!(
        right(&model).starts_with("┌ Call stack"),
        "it stays while the timeline has the keys: {}",
        right(&model)
    );
    let model = support::apply(model, [support::focus(Pane::Browser)]);
    assert!(right(&model).starts_with("┌ Symbols"), "{}", right(&model));
}

#[test]
fn the_call_stack_tab_takes_its_keys_before_the_timeline() {
    use uniflow::Write;

    let (state, sent, shell) = mounted();
    let frozen = support::recorded_with(
        &[0x20],
        vec![
            Scripted::Stack {
                id: 1,
                parent: 0,
                thread: 259,
                frames: vec![core::testing::BASE + 0x210],
            },
            Scripted::EnterFrom {
                probe: 0,
                thread: 259,
                timestamp: 100,
                stack: 1,
            },
            Scripted::Exit(0, 259, 200),
        ],
        0,
        true,
    );
    let first = core::CallRef {
        thread: core::ThreadId(259),
        depth: 0,
        index: 0,
    };
    let selected = support::apply(
        frozen,
        [
            support::select(first, None),
            support::focus(Pane::CallStack),
        ],
    );
    state.set(support::props::shell(&selected));
    // `j` selects the stack's frame, and the timeline, without the focus,
    // does not move its call for `l`.
    assert!(shell.handle_key(press(KeyCode::Char('j'), KeyModifiers::NONE)));
    assert!(!shell.handle_key(press(KeyCode::Char('l'), KeyModifiers::NONE)));
    assert_eq!(
        sent.take(),
        [Request::App(Intent::SelectFrame {
            stack: 0,
            frame: 0,
            extend: false
        })]
    );
}

#[test]
fn the_launch_panel_takes_the_tabs_place_and_its_typing_comes_first() {
    use uniflow::Write;

    let model = support::apply(
        support::state(core::Model::new(core::ModelInner {
            launch: support::spec("/bin/demo", &[] as &[&str], None, &[] as &[&str]).unwrap(),
            ..core::ModelInner::default()
        })),
        [support::focus(Pane::Launch)],
    );
    let text = tui::screen_text(&support::props::shell(&model), 100, 20);
    assert!(text.contains("Launch"), "{text}");
    assert!(text.contains("/bin/demo"), "{text}");

    let (state, sent, shell) = mounted();
    state.set(support::props::shell(&support::apply(
        model,
        [Request::Tui(tui::Intent::EditLaunch {
            field: core::launch::LaunchField::Args,
        })],
    )));
    // While a field is typed into, `q` and space are text.
    assert!(shell.handle_key(press(KeyCode::Char('q'), KeyModifiers::NONE)));
    assert!(shell.handle_key(press(KeyCode::Char(' '), KeyModifiers::NONE)));
    assert_eq!(
        sent.take(),
        [
            Request::Tui(tui::Intent::SetLaunchDraft { text: "q".into() }),
            Request::Tui(tui::Intent::SetLaunchDraft { text: " ".into() })
        ]
    );
}

#[test]
fn a_paste_reaches_the_field_or_filter_being_typed_into_and_nothing_else() {
    use uniflow::Write;

    let (state, sent, shell) = mounted();
    assert!(!shell.handle_paste("ls"), "nothing is being typed into");

    state.set(support::props::shell(&support::apply(
        State::default(),
        [
            support::focus(Pane::Launch),
            Request::Tui(tui::Intent::EditLaunch {
                field: core::launch::LaunchField::Program,
            }),
        ],
    )));
    assert!(shell.handle_paste("/bin/ls"));
    assert_eq!(
        sent.take(),
        [Request::Tui(tui::Intent::SetLaunchDraft {
            text: "/bin/ls".into()
        })]
    );

    state.set(support::props::shell(&support::apply(
        State::default(),
        [
            support::focus(Pane::Browser),
            Request::Tui(tui::Intent::EditFilter { on: true }),
        ],
    )));
    assert!(shell.handle_paste("main"));
    assert_eq!(
        sent.take(),
        [Request::App(Intent::SetFilter {
            text: "main".into()
        })]
    );
}

//! The key bar: the global commands, and the keys it lists.

mod support;

use crossterm::event::{KeyCode, KeyModifiers};

use flambe_core as core;
use flambe_tui as tui;

use tui::Component;
use tui::Request;
use tui::keybar::{KeyBar, KeyBarAction, Props};
use tui::model::Pane;

use support::{buffer, press, row, with_kind};

fn on(code: KeyCode, modifiers: KeyModifiers) -> Option<KeyBarAction> {
    KeyBar::on_key(&Props::default(), &(), press(code, modifiers))
}

#[test]
fn space_records_and_q_or_ctrl_c_quits() {
    assert_eq!(
        on(KeyCode::Char(' '), KeyModifiers::NONE),
        Some(KeyBarAction::ToggleRecording)
    );
    assert_eq!(
        on(KeyCode::Char('q'), KeyModifiers::NONE),
        Some(KeyBarAction::Quit)
    );
    assert_eq!(
        on(KeyCode::Char('c'), KeyModifiers::CONTROL),
        Some(KeyBarAction::Quit)
    );
    assert_eq!(on(KeyCode::Char('c'), KeyModifiers::NONE), None);
}

#[test]
fn capital_t_b_c_and_p_move_the_focus() {
    assert_eq!(
        on(KeyCode::Char('T'), KeyModifiers::SHIFT),
        Some(KeyBarAction::Focus(Pane::Timeline))
    );
    assert_eq!(
        on(KeyCode::Char('B'), KeyModifiers::SHIFT),
        Some(KeyBarAction::Focus(Pane::Browser))
    );
    assert_eq!(
        on(KeyCode::Char('C'), KeyModifiers::SHIFT),
        Some(KeyBarAction::Focus(Pane::CallStack))
    );
    assert_eq!(
        on(KeyCode::Char('P'), KeyModifiers::SHIFT),
        Some(KeyBarAction::Focus(Pane::Launch))
    );
    assert_eq!(on(KeyCode::Char('t'), KeyModifiers::NONE), None);
}

#[test]
fn holding_space_does_not_toggle_again() {
    let repeat = with_kind(
        press(KeyCode::Char(' '), KeyModifiers::NONE),
        crossterm::event::KeyEventKind::Repeat,
    );
    assert_eq!(KeyBar::on_key(&Props::default(), &(), repeat), None);
}

#[test]
fn its_actions_are_the_intents_of_the_same_name() {
    assert_eq!(
        Request::from(KeyBarAction::ToggleRecording),
        Request::App(core::Intent::ToggleRecording)
    );
    assert_eq!(
        Request::from(KeyBarAction::Quit),
        Request::App(core::Intent::Quit)
    );
    assert_eq!(
        Request::from(KeyBarAction::Focus(Pane::Timeline)),
        Request::Tui(tui::Intent::Focus {
            pane: Pane::Timeline
        })
    );
}

#[test]
fn the_bar_lists_what_the_keys_do_now() {
    let bar = |props| {
        row(
            &buffer(160, 1, |f, area| KeyBar::render(&props, &mut (), f, area)),
            0,
        )
    };
    let detached = bar(Props::default());
    assert!(
        detached.starts_with("[space] record  [T] timeline  [P] launch  [C] call stack  [q] quit"),
        "{detached}"
    );

    let attached = bar(Props {
        attached: true,
        ..Props::default()
    });
    assert!(
        attached.starts_with(
            "[space] record  [/] filter  [I] instrumented  [jk] function  [JK] range  [i] instrument  [y] copy  [T] timeline  [P] launch  [C] call stack  [q] quit"
        ),
        "{attached}"
    );

    let recording = bar(Props {
        attached: true,
        recording: true,
        ..Props::default()
    });
    assert!(recording.starts_with("[space] freeze"), "{recording}");

    let timeline = bar(Props {
        attached: true,
        focus: Pane::Timeline,
        ..Props::default()
    });
    assert!(
        timeline.starts_with("[space] record  [P] launch  [B] symbols  [C] call stack  [q] quit"),
        "nothing to select yet: {timeline}"
    );

    let frozen = bar(Props {
        attached: true,
        frozen: true,
        focus: Pane::Timeline,
        ..Props::default()
    });
    assert!(
        frozen.starts_with(
            "[space] record  [hjkl] call  [+-] zoom  [z] fit  [0] all  [HL] scroll  [esc] none  [P] launch  [B] symbols  [C] call stack  [q] quit"
        ),
        "{frozen}"
    );

    let following = bar(Props {
        attached: true,
        recording: true,
        focus: Pane::Timeline,
        ..Props::default()
    });
    assert!(
        following.starts_with("[space] freeze  [+-] zoom  [HL] scroll  [G] follow  [P] launch  [B] symbols  [C] call stack  [q] quit"),
        "{following}"
    );

    let call_stack = bar(Props {
        attached: true,
        focus: Pane::CallStack,
        ..Props::default()
    });
    assert!(
        call_stack.starts_with("[space] record  [T] timeline  [P] launch  [B] symbols  [q] quit"),
        "no call, so no frames: {call_stack}"
    );
    let call_stack = bar(Props {
        attached: true,
        focus: Pane::CallStack,
        selected: true,
        ..Props::default()
    });
    assert!(
        call_stack.starts_with(
            "[space] record  [jk] frame  [JK] range  [{}] stack  [i] instrument  [I] whole stack  [T] timeline  [P] launch  [B] symbols  [q] quit"
        ),
        "{call_stack}"
    );

    let launch = bar(Props {
        focus: Pane::Launch,
        ..Props::default()
    });
    assert_eq!(
        launch.trim_end(),
        "[space] record  [jk] field  [enter] edit  [y] copy  [T] timeline  [B] symbols  [C] call stack  [q] quit"
    );

    let editing = bar(Props {
        attached: true,
        editing: true,
        ..Props::default()
    });
    assert!(
        editing.starts_with("typing a filter  [enter] done"),
        "{editing}"
    );
}

/// Mounted, the bar follows its props as they change underneath it, and its
/// keys reach the context as intents.
#[test]
fn mounted_it_lists_the_keys_of_whichever_pane_has_the_focus() {
    use core::Intent;
    use support::harness::Harness;
    use tui::State;

    let ui = Harness::<KeyBar>::new(support::props::keys(&State::default()));
    assert!(row(&ui.draw(100, 1), 0).contains("[T] timeline"));

    let model = support::apply(State::default(), [support::focus(Pane::Timeline)]);
    ui.set(support::props::keys(&model));
    let drawn = row(&ui.draw(100, 1), 0);
    assert!(drawn.contains("[B] symbols"), "{drawn}");
    assert!(!drawn.contains("[T] timeline"), "{drawn}");

    assert!(ui.press(KeyCode::Char('B')));
    assert!(ui.press(KeyCode::Char(' ')));
    let sent = ui.sent();
    assert_eq!(
        sent,
        [
            Request::Tui(tui::Intent::Focus {
                pane: Pane::Browser
            }),
            Request::App(Intent::ToggleRecording)
        ]
    );
    ui.set(support::props::keys(&support::then(model, sent)));
    assert_eq!(ui.props().focus, Pane::Browser, "the dispatched focus took");
}

#[test]
fn capital_p_shows_the_launch_panel_and_x_kills() {
    assert_eq!(
        on(KeyCode::Char('P'), KeyModifiers::SHIFT),
        Some(KeyBarAction::Focus(Pane::Launch))
    );
    assert_eq!(
        on(KeyCode::Char('R'), KeyModifiers::SHIFT),
        None,
        "space runs a program, as it records"
    );
    assert_eq!(
        on(KeyCode::Char('X'), KeyModifiers::SHIFT),
        Some(KeyBarAction::Kill)
    );
    assert_eq!(
        Request::from(KeyBarAction::Kill),
        Request::App(core::Intent::Kill)
    );
}

#[test]
fn the_bar_says_space_runs_or_runs_again_and_x_kills() {
    let bar = |props| {
        row(
            &buffer(160, 1, |f, area| KeyBar::render(&props, &mut (), f, area)),
            0,
        )
    };
    let ready = bar(Props {
        can_launch: true,
        ..Props::default()
    });
    assert!(ready.starts_with("[space] run  "), "{ready}");
    let exited = bar(Props {
        can_launch: true,
        exited: true,
        ..Props::default()
    });
    assert!(exited.starts_with("[space] run again  "), "{exited}");
    let running = bar(Props {
        attached: true,
        can_kill: true,
        ..Props::default()
    });
    assert!(
        running.starts_with("[space] record  [X] kill  "),
        "{running}"
    );
    let panel = bar(Props {
        can_launch: true,
        focus: Pane::Launch,
        ..Props::default()
    });
    assert!(panel.contains("[jk] field  [enter] edit"), "{panel}");
    let locked = bar(Props {
        attached: true,
        launch_locked: true,
        focus: Pane::Launch,
        ..Props::default()
    });
    assert!(locked.contains("[jk] field  [y] copy"), "{locked}");
    assert!(!locked.contains("[enter] edit"), "{locked}");
    let typing = bar(Props {
        editing_launch: true,
        ..Props::default()
    });
    assert!(
        typing.starts_with("typing  [enter] done  [esc] cancel"),
        "{typing}"
    );
}

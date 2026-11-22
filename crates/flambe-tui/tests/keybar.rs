//! The key bar: the global commands, and the keys it lists.

mod support;

use crossterm::event::{KeyCode, KeyModifiers};
use flambe_app::Pane;
use flambe_tui::Component;
use flambe_tui::keybar::{KeyBar, KeyBarAction, Props};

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
fn capital_t_b_and_c_move_the_focus() {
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
        flambe_app::Intent::from(KeyBarAction::ToggleRecording),
        flambe_app::Intent::ToggleRecording
    );
    assert_eq!(
        flambe_app::Intent::from(KeyBarAction::Quit),
        flambe_app::Intent::Quit
    );
    assert_eq!(
        flambe_app::Intent::from(KeyBarAction::Focus(Pane::Timeline)),
        flambe_app::Intent::Focus {
            pane: Pane::Timeline
        }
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
        detached.starts_with("[space] record  [T] timeline  [C] call stack  [q] quit"),
        "{detached}"
    );

    let attached = bar(Props {
        attached: true,
        ..Props::default()
    });
    assert!(
        attached.starts_with(
            "[space] record  [/] filter  [I] instrumented  [jk] function  [JK] range  [i] instrument  [T] timeline  [C] call stack  [q] quit"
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
        timeline.starts_with("[space] record  [B] symbols  [C] call stack  [q] quit"),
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
            "[space] record  [hjkl] call  [+-] zoom  [z] fit  [0] all  [HL] scroll  [esc] none  [B] symbols"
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
        following.starts_with("[space] freeze  [+-] zoom  [HL] scroll  [G] follow  [B] symbols"),
        "{following}"
    );

    let call_stack = bar(Props {
        attached: true,
        focus: Pane::CallStack,
        ..Props::default()
    });
    assert!(
        call_stack.starts_with("[space] record  [T] timeline  [B] symbols  [q] quit"),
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
            "[space] record  [jk] frame  [JK] range  [{}] stack  [i] instrument  [I] whole stack  [T] timeline  [B] symbols  [q] quit"
        ),
        "{call_stack}"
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

/// Mounted, the bar follows the model as it changes underneath it, and its
/// keys reach the context as the store's actions.
#[test]
fn mounted_it_lists_the_keys_of_whichever_pane_has_the_focus() {
    use flambe_app::{Action, Model};
    use support::harness::Harness;

    let ui = Harness::<KeyBar>::new(Model::default());
    assert!(row(&ui.draw(100, 1), 0).contains("[T] timeline"));

    ui.apply([Action::Focus(Pane::Timeline)]);
    let drawn = row(&ui.draw(100, 1), 0);
    assert!(drawn.contains("[B] symbols"), "{drawn}");
    assert!(!drawn.contains("[T] timeline"), "{drawn}");

    assert!(ui.press(KeyCode::Char('B')));
    assert!(ui.press(KeyCode::Char(' ')));
    assert_eq!(
        ui.settle(),
        [Action::Focus(Pane::Browser), Action::ToggleRecording]
    );
    assert_eq!(ui.props().focus, Pane::Browser, "the dispatched focus took");
}

//! The key bar: the global commands, and the keys it lists.

mod support;

use crossterm::event::{KeyCode, KeyEventKind, KeyModifiers};
use flambe_app::{Intent, Pane};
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
fn capital_t_and_b_move_the_focus() {
    assert_eq!(
        on(KeyCode::Char('T'), KeyModifiers::SHIFT),
        Some(KeyBarAction::Focus(Pane::Timeline))
    );
    assert_eq!(
        on(KeyCode::Char('B'), KeyModifiers::SHIFT),
        Some(KeyBarAction::Focus(Pane::Browser))
    );
    assert_eq!(on(KeyCode::Char('t'), KeyModifiers::NONE), None);
}

#[test]
fn holding_space_does_not_toggle_again() {
    let repeat = with_kind(
        press(KeyCode::Char(' '), KeyModifiers::NONE),
        KeyEventKind::Repeat,
    );
    assert_eq!(KeyBar::on_key(&Props::default(), &(), repeat), None);
}

#[test]
fn its_actions_are_the_intents_of_the_same_name() {
    assert_eq!(
        Intent::from(KeyBarAction::ToggleRecording),
        Intent::ToggleRecording
    );
    assert_eq!(Intent::from(KeyBarAction::Quit), Intent::Quit);
    assert_eq!(
        Intent::from(KeyBarAction::Focus(Pane::Timeline)),
        Intent::Focus {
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
        detached.starts_with("[space] record  [T] timeline  [q] quit"),
        "{detached}"
    );

    let attached = bar(Props {
        attached: true,
        ..Props::default()
    });
    assert!(
        attached.starts_with(
            "[space] record  [/] filter  [jk] function  [i] instrument  [T] timeline  [q] quit"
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
        timeline.starts_with("[space] record  [B] symbols  [q] quit"),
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
            "[space] record  [hl] along  [k] caller  [j] callee  [esc] none  [B] symbols"
        ),
        "{frozen}"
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

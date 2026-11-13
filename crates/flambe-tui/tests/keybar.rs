//! The key bar: the global commands, and the keys it lists.

mod support;

use crossterm::event::{KeyCode, KeyEventKind, KeyModifiers};
use flambe_app::Intent;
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
        detached.starts_with("[space] record  [q] quit"),
        "{detached}"
    );

    let attached = bar(Props {
        attached: true,
        ..Props::default()
    });
    assert!(
        attached.starts_with("[space] record  [/] filter  [↑↓] function  [i] instrument  [q] quit"),
        "{attached}"
    );

    let recording = bar(Props {
        attached: true,
        recording: true,
        ..Props::default()
    });
    assert!(recording.starts_with("[space] freeze"), "{recording}");

    let frozen = bar(Props {
        attached: true,
        frozen: true,
        ..Props::default()
    });
    assert!(frozen.contains("[shift ←→] select"), "{frozen}");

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

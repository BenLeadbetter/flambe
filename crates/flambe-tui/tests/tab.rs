//! The tab area: a composite mounted on its props, which mounts each child on
//! its part of them, routes keys and pastes to them, and draws the one shown.

mod support;

use std::sync::Arc;

use crossterm::event::{KeyCode, KeyModifiers};

use flambe_core as core;
use flambe_tui as tui;

use core::launch::LaunchField;
use tui::Request;
use tui::State;
use tui::tab::{Props, Tab};

use support::harness::Sent;
use support::{buffer, press, row, text};

/// The tab area's props for `model`, read once.
fn props(model: &State) -> Props {
    support::props::tab(model)
}

/// A program set to launch, with `pane` focused and `tab` shown.
fn model(pane: tui::model::Pane) -> State {
    let launch = support::spec("/bin/demo", &["-v"], None, &[] as &[&str]).unwrap();
    support::apply(
        support::state(core::Model::new(core::ModelInner {
            launch,
            ..core::ModelInner::default()
        })),
        [support::focus(pane)],
    )
}

/// The tab area mounted on a props state the test controls.
fn mounted(props: Props) -> (uniflow::State<Arc<Props>>, Sent, Tab) {
    let sent = Sent::new();
    let state = uniflow::State::new(Arc::new(props));
    let tab = Tab::new(&state.reader(), &sent.context());
    (state, sent, tab)
}

fn drawn(tab: &Tab) -> ratatui::buffer::Buffer {
    buffer(60, 10, |f, area| tab.draw(f, area))
}

#[test]
fn its_props_are_which_child_is_shown_and_each_childs() {
    let props = props(&model(tui::model::Pane::Launch));
    assert_eq!(props.shown, tui::model::Tab::Launch);
    assert!(props.launch.focused);
    assert_eq!(&*props.launch.launch.program, "/bin/demo");
    assert!(!props.browser.focused);
    assert!(!props.call_stack.focused);
}

#[test]
fn it_draws_the_child_shown_and_follows_its_props() {
    use uniflow::Write;

    let (state, _sent, tab) = mounted(props(&model(tui::model::Pane::Launch)));
    let launch = drawn(&tab);
    assert!(row(&launch, 1).contains("┌ Launch"), "{}", text(&launch));

    state.set(Arc::new(props(&model(tui::model::Pane::Browser))));
    let symbols = drawn(&tab);
    assert!(row(&symbols, 1).contains("┌ Symbols"), "{}", text(&symbols));
}

#[test]
fn the_tab_bar_over_the_child_lists_every_tab() {
    let (_state, _sent, tab) = mounted(props(&model(tui::model::Pane::CallStack)));
    let drawn = drawn(&tab);
    let bar = row(&drawn, 0);
    for title in ["[P] Launch", "[B] Symbols", "[C] Call stack"] {
        assert!(bar.contains(title), "{bar}");
    }
}

#[test]
fn the_tab_bar_highlights_the_tab_shown_in_the_focus_colour_while_it_has_the_keys() {
    use uniflow::Write;

    // NOTE: the bar's dividers are wider than a byte, so a title's column is
    // the characters before it.
    let at = |buffer: &ratatui::buffer::Buffer, title: &str| {
        let bar = row(buffer, 0);
        let x = bar[..bar.find(title).expect(title)].chars().count();
        buffer[(x as u16, 0)].style()
    };
    let (state, _sent, tab) = mounted(props(&model(tui::model::Pane::CallStack)));
    let focused = drawn(&tab);
    assert_eq!(
        at(&focused, "[C] Call stack").fg,
        Some(tui::timeline::FOCUS)
    );

    let timeline = support::apply(
        model(tui::model::Pane::CallStack),
        [support::focus(tui::model::Pane::Timeline)],
    );
    state.set(Arc::new(props(&timeline)));
    let unfocused = drawn(&tab);
    let shown = at(&unfocused, "[C] Call stack");
    assert_ne!(
        shown.fg,
        Some(tui::timeline::FOCUS),
        "the timeline has the keys"
    );
    assert!(shown.add_modifier.contains(ratatui::style::Modifier::BOLD));
}

#[test]
fn the_screen_draws_what_the_mounted_tab_does() {
    for pane in [
        tui::model::Pane::Launch,
        tui::model::Pane::Browser,
        tui::model::Pane::CallStack,
    ] {
        let props = props(&model(pane));
        let (_state, _sent, tab) = mounted(props.clone());
        let fresh = buffer(60, 10, |f, area| tui::tab::draw(f, &props, area));
        assert_eq!(drawn(&tab), fresh, "{pane:?}");
    }
}

#[test]
fn keys_reach_the_focused_child_and_a_field_being_typed_into_first() {
    use uniflow::Write;

    let (state, sent, tab) = mounted(props(&model(tui::model::Pane::Launch)));
    assert!(tab.handle_key(press(KeyCode::Char('j'), KeyModifiers::NONE)));
    assert_eq!(
        sent.take(),
        [Request::Tui(tui::Intent::SelectLaunchField {
            field: LaunchField::Args
        })]
    );

    // While a field is typed into, `j` is text, not the next field.
    let editing = support::apply(
        model(tui::model::Pane::Launch),
        [Request::Tui(tui::Intent::EditLaunch {
            field: LaunchField::Program,
        })],
    );
    state.set(Arc::new(props(&editing)));
    assert!(tab.handle_key(press(KeyCode::Char('j'), KeyModifiers::NONE)));
    assert!(tab.handle_paste("x"));
    assert_eq!(
        sent.take(),
        [
            Request::Tui(tui::Intent::SetLaunchDraft {
                text: "/bin/demoj".into()
            }),
            Request::Tui(tui::Intent::SetLaunchDraft {
                text: "/bin/demox".into()
            })
        ]
    );

    // With the focus elsewhere and nothing typed into, the tab takes nothing.
    state.set(Arc::new(props(&model(tui::model::Pane::Timeline))));
    assert!(!tab.handle_key(press(KeyCode::Char('j'), KeyModifiers::NONE)));
    assert!(!tab.handle_paste("x"));
    assert!(sent.take().is_empty());
}

#[test]
fn a_child_is_told_only_of_changes_to_its_own_props() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use uniflow::{Read, Write};

    let state = uniflow::State::new(props(&model(tui::model::Pane::Launch)));
    let browser = state.reader().zoom(uniflow::field!(Props, browser));
    let changes = Arc::new(AtomicUsize::new(0));
    let counted = changes.clone();
    browser.watch(move |_| {
        counted.fetch_add(1, Ordering::Relaxed);
    });

    // The launch panel's field moves: news to the launch panel only.
    let mut moved = state.get();
    Arc::make_mut(&mut moved.launch).field = LaunchField::Env;
    state.set(moved);
    assert_eq!(changes.load(Ordering::Relaxed), 0);

    state.set(props(&model(tui::model::Pane::Browser)));
    assert_eq!(
        changes.load(Ordering::Relaxed),
        1,
        "the browser has the focus"
    );
}

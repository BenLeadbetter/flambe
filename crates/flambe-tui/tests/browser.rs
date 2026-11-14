//! The symbol browser, from its props alone: every key, every status, and
//! the two-stage zoom.

mod support;

use std::sync::Arc;

use crossterm::event::{KeyCode, KeyModifiers};
use flambe_app::{Action, Browser, Functions, Intent, Model, Probe};
use flambe_aquisition::{FunctionEntry, FunctionList, ProbeId};
use flambe_tui::Component;
use flambe_tui::browser::{
    BrowserAction, Inputs, Mark, Props, Row, Status, SymbolBrowser, View, build,
};
use ratatui::buffer::Buffer;
use ratatui::style::Modifier;
use rpds::{HashTrieMapSync, VectorSync};
use uniflow::{Read, Write};

use support::{buffer, press, row, text};

fn functions() -> FunctionList {
    let entry = |name: &str, address| FunctionEntry {
        name: name.into(),
        address,
    };
    FunctionList::new(
        "demo".into(),
        vec![
            entry("render_frame", 0x10),
            entry("update_scene", 0x20),
            entry("update_nodes", 0x30),
        ],
    )
}

fn inputs(filter: &str, selected: Option<u64>) -> Inputs {
    Inputs {
        functions: Functions::Loaded(functions()),
        browser: Browser {
            filter: filter.into(),
            selected,
            editing: false,
        },
        instrumented: HashTrieMapSync::new_sync(),
        focused: true,
    }
}

fn row_of(name: &str, address: u64, mark: Mark) -> Row {
    Row {
        name: name.into(),
        address,
        mark,
    }
}

/// Hand-made props: `names` at addresses 1, 2, 3…, all off.
fn listing(names: &[&str], selected: Option<u64>) -> Props {
    let mut rows = VectorSync::new_sync();
    for (i, name) in names.iter().enumerate() {
        rows.push_back_mut(row_of(name, i as u64 + 1, Mark::Off));
    }
    Props {
        status: Status::Loaded,
        module: Some("demo".into()),
        total: names.len(),
        rows,
        selected,
        focused: true,
        ..Props::default()
    }
}

fn key(props: &Props, code: KeyCode) -> Option<BrowserAction> {
    SymbolBrowser::on_key(props, &View::default(), press(code, KeyModifiers::NONE))
}

fn draw(props: &Props, width: u16, height: u16) -> (Buffer, View) {
    let mut view = View::default();
    let drawn = buffer(width, height, |f, area| {
        SymbolBrowser::render(props, &mut view, f, area)
    });
    (drawn, view)
}

// ── props ────────────────────────────────────────────────────────────────────

#[test]
fn rows_are_the_filtered_functions_marked_by_the_instrumented_set() {
    let mut inputs = inputs("update", Some(0x20));
    inputs.instrumented.insert_mut(0x20, Probe::On(ProbeId(0)));
    inputs.instrumented.insert_mut(0x30, Probe::Adding);
    let props = build(&inputs);
    assert_eq!(props.status, Status::Loaded);
    assert_eq!(props.total, 3);
    let rows: Vec<Row> = props.rows.iter().cloned().collect();
    assert_eq!(
        rows,
        [
            row_of("update_nodes", 0x30, Mark::Adding),
            row_of("update_scene", 0x20, Mark::On),
        ]
    );
    assert_eq!(props.selected_index(), Some(1));
    assert_eq!(props.module.as_deref(), Some("demo"));
}

#[test]
fn the_status_follows_the_functions() {
    let status = |functions| {
        build(&Inputs {
            functions,
            ..inputs("", None)
        })
        .status
    };
    assert_eq!(status(Functions::NotLoaded), Status::NotAttached);
    assert_eq!(status(Functions::Loading), Status::Loading);
    assert_eq!(
        status(Functions::Failed("gone".into())),
        Status::Failed("gone".into())
    );
}

#[test]
fn props_from_a_model_are_the_build_of_its_inputs() {
    let model = Model {
        functions: Functions::Loaded(functions()),
        ..Model::default()
    };
    assert_eq!(SymbolBrowser::props(&model), build(&Inputs::of(&model)));
}

// ── on_key ───────────────────────────────────────────────────────────────────

#[test]
fn without_the_focus_no_key_is_taken_unless_the_filter_is_being_typed_into() {
    let props = Props {
        focused: false,
        ..listing(&["a", "b"], Some(1))
    };
    for code in [
        KeyCode::Down,
        KeyCode::Char('j'),
        KeyCode::Char('i'),
        KeyCode::Char('/'),
    ] {
        assert_eq!(key(&props, code), None, "{code:?}");
    }
    let editing = Props {
        editing: true,
        ..props
    };
    assert_eq!(
        key(&editing, KeyCode::Char('x')),
        Some(BrowserAction::SetFilter("x".into()))
    );
}

#[test]
fn with_the_focus_its_frame_is_drawn_in_the_accent_colour() {
    let focused = listing(&["a"], Some(1));
    let unfocused = Props {
        focused: false,
        ..focused.clone()
    };
    let corner = |props: &Props| draw(props, 30, 6).0[(0, 0)].fg;
    assert_eq!(corner(&focused), flambe_tui::timeline::FOCUS);
    assert_ne!(corner(&unfocused), flambe_tui::timeline::FOCUS);
}

#[test]
fn up_and_down_select_by_address_and_stop_at_the_ends() {
    let props = listing(&["a", "b", "c"], Some(2));
    assert_eq!(key(&props, KeyCode::Down), Some(BrowserAction::Select(3)));
    assert_eq!(
        key(&props, KeyCode::Char('j')),
        Some(BrowserAction::Select(3))
    );
    assert_eq!(key(&props, KeyCode::Up), Some(BrowserAction::Select(1)));
    assert_eq!(
        key(&props, KeyCode::Char('k')),
        Some(BrowserAction::Select(1))
    );
    assert_eq!(key(&props, KeyCode::Home), Some(BrowserAction::Select(1)));
    assert_eq!(key(&props, KeyCode::End), Some(BrowserAction::Select(3)));

    let at_end = listing(&["a", "b", "c"], Some(3));
    assert_eq!(key(&at_end, KeyCode::Down), None, "already at the end");
}

#[test]
fn with_nothing_selected_down_takes_the_first_and_up_the_last() {
    let props = listing(&["a", "b", "c"], None);
    assert_eq!(key(&props, KeyCode::Down), Some(BrowserAction::Select(1)));
    assert_eq!(key(&props, KeyCode::Up), Some(BrowserAction::Select(3)));
    assert_eq!(key(&listing(&[], None), KeyCode::Down), None);
}

#[test]
fn page_keys_move_by_the_rows_last_drawn() {
    let names: Vec<String> = (0..50).map(|i| format!("f{i:02}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let props = listing(&names, Some(1));
    let view = View {
        height: 10,
        ..View::default()
    };
    let page = |code| SymbolBrowser::on_key(&props, &view, press(code, KeyModifiers::NONE));
    assert_eq!(page(KeyCode::PageDown), Some(BrowserAction::Select(11)));
    assert_eq!(page(KeyCode::PageUp), None, "already at the top");
}

#[test]
fn i_instruments_or_uninstruments_the_selected_function_by_address() {
    let mut props = listing(&["a", "b"], Some(2));
    assert_eq!(
        key(&props, KeyCode::Char('i')),
        Some(BrowserAction::Instrument(2))
    );
    props.rows.set_mut(1, row_of("b", 2, Mark::On));
    assert_eq!(
        key(&props, KeyCode::Char('i')),
        Some(BrowserAction::Uninstrument(2))
    );
    for pending in [Mark::Adding, Mark::Removing] {
        props.rows.set_mut(1, row_of("b", 2, pending));
        assert_eq!(key(&props, KeyCode::Char('i')), None, "{pending:?}");
    }
    assert_eq!(key(&listing(&["a"], None), KeyCode::Char('i')), None);
}

#[test]
fn slash_starts_editing_and_then_keys_go_into_the_filter() {
    let props = listing(&["a"], Some(1));
    assert_eq!(
        key(&props, KeyCode::Char('/')),
        Some(BrowserAction::EditFilter(true))
    );

    let editing = Props {
        editing: true,
        filter: "up".into(),
        ..props
    };
    let typed = |code| key(&editing, code);
    // Every plain character is text while editing, the app's own keys too.
    for c in ['d', 'q', ' ', 'i', 'j', '/'] {
        assert_eq!(
            typed(KeyCode::Char(c)),
            Some(BrowserAction::SetFilter(format!("up{c}").into()))
        );
    }
    assert_eq!(
        typed(KeyCode::Backspace),
        Some(BrowserAction::SetFilter("u".into()))
    );
    assert_eq!(
        typed(KeyCode::Enter),
        Some(BrowserAction::EditFilter(false))
    );
    assert_eq!(typed(KeyCode::Esc), Some(BrowserAction::EditFilter(false)));
    // The list can still be moved while typing.
    assert_eq!(typed(KeyCode::Down), None, "one row, already selected");

    // A control key is not text: ctrl-c must still reach the key bar.
    assert_eq!(
        SymbolBrowser::on_key(
            &editing,
            &View::default(),
            press(KeyCode::Char('c'), KeyModifiers::CONTROL)
        ),
        None
    );
    // Backspace on an empty filter asks for nothing.
    let empty = Props {
        filter: "".into(),
        ..editing
    };
    assert_eq!(key(&empty, KeyCode::Backspace), None);
}

#[test]
fn keys_it_does_not_own_pass_through() {
    let props = listing(&["a", "b"], Some(1));
    for code in [
        KeyCode::Esc,
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::Char(' '),
        KeyCode::Char('q'),
        KeyCode::Char('h'),
    ] {
        assert_eq!(key(&props, code), None, "{code:?}");
    }
}

#[test]
fn its_actions_are_intents_that_name_their_function() {
    assert_eq!(
        Intent::from(BrowserAction::Select(7)),
        Intent::SelectFunction { address: 7 }
    );
    assert_eq!(
        Intent::from(BrowserAction::Instrument(7)),
        Intent::Instrument { address: 7 }
    );
    assert_eq!(
        Intent::from(BrowserAction::Uninstrument(7)),
        Intent::Uninstrument { address: 7 }
    );
    assert_eq!(
        Intent::from(BrowserAction::SetFilter("x".into())),
        Intent::SetFilter { text: "x".into() }
    );
    assert_eq!(
        Intent::from(BrowserAction::EditFilter(true)),
        Intent::EditFilter { on: true }
    );
}

// ── render ───────────────────────────────────────────────────────────────────

#[test]
fn rows_show_an_x_for_each_instrumented_function_and_the_selection_reversed() {
    let mut inputs = inputs("", Some(0x20));
    inputs.instrumented.insert_mut(0x20, Probe::On(ProbeId(0)));
    inputs.instrumented.insert_mut(0x30, Probe::Adding);
    let (drawn, view) = draw(&build(&inputs), 40, 8);
    let text = text(&drawn);
    assert!(row(&drawn, 0).contains("Symbols · demo"), "{text}");
    assert!(row(&drawn, 1).contains("3 of 3"), "{text}");
    assert!(row(&drawn, 2).contains(" I  function"), "{text}");
    assert!(row(&drawn, 3).contains("    render_frame"), "{text}");
    assert!(row(&drawn, 4).contains(" +  update_nodes"), "{text}");
    assert!(row(&drawn, 5).contains(" X  update_scene"), "{text}");
    assert!(drawn[(3, 5)].modifier.contains(Modifier::REVERSED));
    assert!(!drawn[(3, 3)].modifier.contains(Modifier::REVERSED));
    // Box, filter line and column header leave four rows of list.
    assert_eq!(view.height, 4);
}

#[test]
fn the_list_scrolls_to_keep_the_selection_in_view() {
    let names: Vec<String> = (0..50).map(|i| format!("f{i:02}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let (drawn, view) = draw(&listing(&names, Some(40)), 30, 10);
    // Box, filter line and column header leave six rows, so f39 (address 40)
    // is the last of them.
    assert_eq!(view.top, 34);
    assert!(row(&drawn, 8).contains("f39"), "{}", text(&drawn));
}

#[test]
fn an_edited_filter_shows_a_cursor() {
    let props = Props {
        editing: true,
        filter: "upd".into(),
        ..listing(&["a"], None)
    };
    let (drawn, _) = draw(&props, 30, 5);
    assert!(row(&drawn, 1).contains("/ upd"), "{}", text(&drawn));
    // `│/ upd` puts the cursor in column 6.
    assert!(
        drawn[(6, 1)].modifier.contains(Modifier::REVERSED),
        "the cursor"
    );
}

#[test]
fn each_status_says_what_is_going_on() {
    let says = |props: Props| text(&draw(&props, 60, 6).0);
    assert!(says(Props::default()).contains("Not attached."));
    assert!(
        says(Props {
            status: Status::Loading,
            ..Props::default()
        })
        .contains("reading the executable's symbols")
    );
    assert!(
        says(Props {
            status: Status::Failed("no file".into()),
            ..Props::default()
        })
        .contains("Could not read the symbols: no file")
    );
    assert!(says(listing(&[], None)).contains("Is the binary stripped?"));
    let filtered_out = Props {
        rows: VectorSync::new_sync(),
        filter: "zzz".into(),
        ..listing(&["a"], None)
    };
    assert!(says(filtered_out).contains("No function matches \"zzz\""));
}

// ── the zoom ─────────────────────────────────────────────────────────────────

#[test]
fn a_model_change_it_does_not_show_does_not_rebuild_the_rows() {
    let state = uniflow::State::new(Model {
        functions: Functions::Loaded(functions()),
        ..Model::default()
    });
    let props = SymbolBrowser::zoom(&state.reader());
    let builds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = builds.clone();
    props.watch(move |_| {
        counted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    });

    // A poll's worth of change: a notice. Nothing the browser shows.
    let mut model = state.get();
    model.notice = Some(flambe_app::Notice::warning("elsewhere"));
    state.set(model.clone());
    assert_eq!(builds.load(std::sync::atomic::Ordering::Relaxed), 0);

    // The filter is an input, so the rows are rebuilt.
    let model = support::apply(model, [Action::SetFilter("update".into())]);
    state.set(model);
    assert_eq!(builds.load(std::sync::atomic::Ordering::Relaxed), 1);
    assert_eq!(props.get().rows.len(), 2);
}

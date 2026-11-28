//! The symbol browser, from its props alone: every key, every status, and
//! rows that are an index rather than a row each.

mod support;

use std::sync::Arc;

use crossterm::event::{KeyCode, KeyModifiers};
use ratatui::style::Modifier;

use flambe_acquisition as acquisition;
use flambe_app as app;
use flambe_tui as tui;

use acquisition::ProbeId;
use app::{Action, Intent, Probe};
use tui::Component;
use tui::browser::{BrowserAction, Mark, Props, Row, Rows, Status, SymbolBrowser, View};

use support::harness::Harness;
use support::{buffer, press, row, text};

fn functions() -> acquisition::FunctionList {
    let entry = |name: &str, address| acquisition::FunctionEntry {
        name: name.into(),
        address,
    };
    acquisition::FunctionList::new(
        "demo".into(),
        vec![
            entry("render_frame", 0x10),
            entry("update_scene", 0x20),
            entry("update_nodes", 0x30),
        ],
    )
}

/// A model with [`functions`] loaded, filtered and marked, as the reducer
/// leaves it once the filter's scan has answered.
fn model(filter: &str, selected: Option<u64>, probes: &[(u64, Probe)]) -> app::Model {
    let loading = app::Model::new(app::ModelInner {
        functions: app::Functions::Loading,
        ..app::ModelInner::default()
    });
    let mut model = support::apply(
        loading,
        [
            Action::FunctionsLoaded(Ok(functions())),
            Action::SetFilter(filter.into()),
        ],
    );
    std::sync::Arc::make_mut(&mut model).browser.selected = selected;
    for &(address, probe) in probes {
        std::sync::Arc::make_mut(&mut model)
            .instrumented
            .insert_mut(demo(address), probe);
    }
    model
}

/// The function at `address` in the `demo` module, whose list is read at 0.
fn demo(address: u64) -> app::Function {
    app::Function {
        module: "demo".into(),
        offset: address,
    }
}

fn row_of(name: &str, address: u64, mark: Mark) -> Row {
    Row {
        name: name.into(),
        address,
        mark,
    }
}

/// Hand-made props: `names`, which must be sorted, at addresses 1, 2, 3…,
/// with these probes on them.
fn marked(names: &[&str], selected: Option<u64>, probes: &[(u64, Probe)]) -> Props {
    let entries = names
        .iter()
        .enumerate()
        .map(|(i, name)| acquisition::FunctionEntry {
            name: (*name).into(),
            address: i as u64 + 1,
        });
    let mut instrumented = rpds::HashTrieMapSync::new_sync();
    for &(address, probe) in probes {
        instrumented.insert_mut(demo(address), probe);
    }
    Props {
        status: Status::Loaded,
        module: Some("demo".into()),
        total: names.len(),
        rows: Rows::new(
            acquisition::FunctionList::new("demo".into(), entries.collect()),
            app::browser::Shown::All,
            instrumented,
        ),
        selected,
        focused: true,
        ..Props::default()
    }
}

/// [`marked`], all off.
fn listing(names: &[&str], selected: Option<u64>) -> Props {
    marked(names, selected, &[])
}

/// Moving the selection to `address`, dropping any range.
fn select(address: u64) -> Option<BrowserAction> {
    Some(BrowserAction::Select {
        address,
        extend: false,
    })
}

/// Moving the selection to `address`, extending the range.
fn extend(address: u64) -> Option<BrowserAction> {
    Some(BrowserAction::Select {
        address,
        extend: true,
    })
}

fn key(props: &Props, code: KeyCode) -> Option<BrowserAction> {
    SymbolBrowser::on_key(props, &View::default(), press(code, KeyModifiers::NONE))
}

fn draw(props: &Props, width: u16, height: u16) -> (ratatui::buffer::Buffer, View) {
    let mut view = View::default();
    let drawn = buffer(width, height, |f, area| {
        SymbolBrowser::render(props, &mut view, f, area)
    });
    (drawn, view)
}

// ── props ────────────────────────────────────────────────────────────────────

#[test]
fn rows_are_the_filtered_functions_marked_by_the_instrumented_set() {
    let probes = [(0x20, Probe::On(ProbeId(0))), (0x30, Probe::Adding)];
    let props = tui::select::read(tui::select::browser, &model("update", Some(0x20), &probes));
    assert_eq!(props.status, Status::Loaded);
    assert_eq!(props.total, 3);
    assert!(!props.pending);
    let rows: Vec<Row> = props.rows.window(0, 10).collect();
    assert_eq!(
        rows,
        [
            row_of("update_nodes", 0x30, Mark::Adding),
            row_of("update_scene", 0x20, Mark::On),
        ]
    );
    assert_eq!(props.rows.len(), 2);
    assert_eq!(props.selected_index(), Some(1));
    assert_eq!(props.module.as_deref(), Some("demo"));
}

#[test]
fn a_function_waiting_for_its_module_is_marked_and_i_takes_it_out() {
    let props = marked(&["a", "b"], Some(1), &[(1, Probe::Waiting(ProbeId(2)))]);
    assert_eq!(props.rows.get(0).map(|r| r.mark), Some(Mark::Waiting));
    let (drawn, _) = draw(&props, 40, 6);
    assert!(text(&drawn).contains(" ~  a"), "{}", text(&drawn));
    assert_eq!(
        key(&props, KeyCode::Char('i')),
        Some(BrowserAction::Uninstrument(1))
    );
}

#[test]
fn a_function_chosen_with_no_process_is_marked_and_i_takes_it_out() {
    let props = marked(&["a", "b"], Some(2), &[(2, Probe::Chosen)]);
    assert_eq!(props.rows.get(1).map(|r| r.mark), Some(Mark::Chosen));
    let (drawn, _) = draw(&props, 40, 6);
    assert!(text(&drawn).contains(" x  b"), "{}", text(&drawn));
    assert_eq!(
        key(&props, KeyCode::Char('i')),
        Some(BrowserAction::Uninstrument(2))
    );
}

#[test]
fn rows_are_built_only_as_asked_for() {
    let props = tui::select::read(tui::select::browser, &model("", None, &[]));
    assert_eq!(props.rows.len(), 3);
    assert_eq!(
        props.rows.get(1),
        Some(row_of("update_nodes", 0x30, Mark::Off))
    );
    assert_eq!(props.rows.get(3), None);
    assert_eq!(props.rows.position(0x20), Some(2));
    assert_eq!(props.rows.position(0x21), None, "not a function's address");
    let window: Vec<Row> = props.rows.window(2, 5).collect();
    assert_eq!(window, [row_of("update_scene", 0x20, Mark::Off)]);
    assert_eq!(props.rows.window(7, 5).count(), 0, "past the end");

    let filtered = tui::select::read(tui::select::browser, &model("update", None, &[]));
    assert_eq!(filtered.rows.position(0x10), None, "filtered out");
    assert_eq!(filtered.rows.position(0x20), Some(1));
}

#[test]
fn the_status_follows_the_functions() {
    let status = |functions| {
        tui::select::read(
            tui::select::browser,
            &app::Model::new(app::ModelInner {
                functions,
                ..app::ModelInner::default()
            }),
        )
        .status
    };
    assert_eq!(status(app::Functions::NotLoaded), Status::NotAttached);
    assert_eq!(status(app::Functions::Loading), Status::Loading);
    assert_eq!(
        status(app::Functions::Failed("gone".into())),
        Status::Failed("gone".into())
    );
}

#[test]
fn a_filter_whose_scan_has_not_answered_is_pending_over_the_old_rows() {
    let settled = model("update", Some(0x20), &[]);
    // The reducer alone, so the scan it asks for never answers.
    let (waiting, _) = app::reduce(settled.clone(), Action::SetFilter("update_n".into()));
    let props = tui::select::read(tui::select::browser, &waiting);
    assert!(props.pending);
    assert_eq!(&*props.filter, "update_n");
    assert_eq!(
        props.rows,
        tui::select::read(tui::select::browser, &settled).rows
    );
}

/// [`model`], listing only the instrumented set, as the reducer leaves it.
fn only_instrumented(filter: &str, probes: &[(u64, Probe)]) -> app::Model {
    let model = model(filter, None, probes);
    support::apply(model, [Action::FilterInstrumented(true)])
}

#[test]
fn with_only_the_instrumented_set_on_only_it_is_listed() {
    let probes = [(0x20, Probe::On(ProbeId(0))), (0x10, Probe::Adding)];
    let props = tui::select::read(tui::select::browser, &only_instrumented("", &probes));
    assert!(props.only_instrumented);
    assert!(!props.pending);
    let names: Vec<_> = props.rows.window(0, 10).map(|row| row.name).collect();
    assert_eq!(
        names,
        [Arc::from("render_frame"), Arc::from("update_scene")]
    );
    assert_eq!(props.total, 3, "the count is still of every function");

    let props = tui::select::read(tui::select::browser, &model("", None, &probes));
    assert!(!props.only_instrumented);
    assert_eq!(props.rows.len(), 3);
}

// ── on_key ───────────────────────────────────────────────────────────────────

#[test]
fn capital_i_lists_only_the_instrumented_set_or_everything_again() {
    let props = listing(&["a"], Some(1));
    assert_eq!(
        key(&props, KeyCode::Char('I')),
        Some(BrowserAction::FilterInstrumented(true))
    );
    let on = Props {
        only_instrumented: true,
        ..props
    };
    assert_eq!(
        key(&on, KeyCode::Char('I')),
        Some(BrowserAction::FilterInstrumented(false))
    );
}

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
        KeyCode::Char('I'),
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
    assert_eq!(corner(&focused), tui::timeline::FOCUS);
    assert_ne!(corner(&unfocused), tui::timeline::FOCUS);
}

#[test]
fn up_and_down_select_by_address_and_stop_at_the_ends() {
    let props = listing(&["a", "b", "c"], Some(2));
    assert_eq!(key(&props, KeyCode::Down), select(3));
    assert_eq!(key(&props, KeyCode::Char('j')), select(3));
    assert_eq!(key(&props, KeyCode::Up), select(1));
    assert_eq!(key(&props, KeyCode::Char('k')), select(1));
    assert_eq!(key(&props, KeyCode::Home), select(1));
    assert_eq!(key(&props, KeyCode::End), select(3));

    let at_end = listing(&["a", "b", "c"], Some(3));
    assert_eq!(key(&at_end, KeyCode::Down), None, "already at the end");
}

#[test]
fn with_nothing_selected_down_takes_the_first_and_up_the_last() {
    let props = listing(&["a", "b", "c"], None);
    assert_eq!(key(&props, KeyCode::Down), select(1));
    assert_eq!(key(&props, KeyCode::Up), select(3));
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
    assert_eq!(page(KeyCode::PageDown), select(11));
    assert_eq!(page(KeyCode::PageUp), None, "already at the top");
}

#[test]
fn i_instruments_or_uninstruments_the_selected_function_by_address() {
    let props = listing(&["a", "b"], Some(2));
    assert_eq!(
        key(&props, KeyCode::Char('i')),
        Some(BrowserAction::Instrument(2))
    );
    let on = marked(&["a", "b"], Some(2), &[(2, Probe::On(ProbeId(0)))]);
    assert_eq!(
        key(&on, KeyCode::Char('i')),
        Some(BrowserAction::Uninstrument(2))
    );
    for pending in [Probe::Adding, Probe::Removing(ProbeId(0))] {
        let props = marked(&["a", "b"], Some(2), &[(2, pending)]);
        assert_eq!(key(&props, KeyCode::Char('i')), None, "{pending:?}");
    }
    assert_eq!(key(&listing(&["a"], None), KeyCode::Char('i')), None);
}

#[test]
fn shift_and_one_row_extends_the_range_and_any_other_move_drops_it() {
    let props = listing(&["a", "b", "c"], Some(2));
    let shifted =
        |code| SymbolBrowser::on_key(&props, &View::default(), press(code, KeyModifiers::SHIFT));
    assert_eq!(shifted(KeyCode::Down), extend(3));
    assert_eq!(shifted(KeyCode::Up), extend(1));
    assert_eq!(key(&props, KeyCode::Char('J')), extend(3));
    assert_eq!(key(&props, KeyCode::Char('K')), extend(1));

    // A page, or the whole list, is never taken in one key.
    assert_eq!(shifted(KeyCode::Home), select(1));
    assert_eq!(shifted(KeyCode::End), select(3));
    let tall = View {
        height: 10,
        ..View::default()
    };
    assert_eq!(
        SymbolBrowser::on_key(&props, &tall, press(KeyCode::PageDown, KeyModifiers::SHIFT)),
        select(3)
    );

    // While typing a filter, `J` and `K` are text.
    let editing = Props {
        editing: true,
        ..props.clone()
    };
    assert_eq!(
        key(&editing, KeyCode::Char('J')),
        Some(BrowserAction::SetFilter("J".into()))
    );
}

#[test]
fn the_range_is_the_rows_from_the_anchor_to_the_selection_in_order() {
    let props = Props {
        anchor: Some(3),
        ..listing(&["a", "b", "c", "d"], Some(1))
    };
    assert_eq!(props.range(), Some(0..=2));
    let one = Props {
        anchor: Some(2),
        ..listing(&["a", "b"], Some(2))
    };
    assert_eq!(one.range(), Some(1..=1), "the anchor row alone");
    assert_eq!(listing(&["a"], Some(1)).range(), None, "no anchor");
    let unlisted = Props {
        anchor: Some(9),
        ..listing(&["a"], Some(1))
    };
    assert_eq!(unlisted.range(), None, "an anchor that is not listed");

    let props = tui::select::read(
        tui::select::browser,
        &app::Model::new(app::ModelInner {
            browser: app::Browser {
                anchor: Some(0x10),
                ..model("", Some(0x30), &[]).browser.clone()
            },
            ..app::ModelInner::clone(&model("", Some(0x30), &[]))
        }),
    );
    assert_eq!(props.anchor, Some(0x10), "selected from the model");
    assert_eq!(props.range(), Some(0..=1));
}

#[test]
fn i_on_a_range_instruments_what_is_off_or_else_uninstruments_it_all() {
    let names = ["a", "b", "c"];
    let range = |probes: &[(u64, Probe)]| {
        let props = Props {
            anchor: Some(1),
            ..marked(&names, Some(3), probes)
        };
        key(&props, KeyCode::Char('i'))
    };
    let on = Probe::On(ProbeId(0));
    assert_eq!(
        range(&[]),
        Some(BrowserAction::InstrumentAll(vec![1, 2, 3])),
        "all off"
    );
    assert_eq!(
        range(&[(2, on)]),
        Some(BrowserAction::InstrumentAll(vec![1, 3])),
        "mixed: the ones that are off"
    );
    assert_eq!(
        range(&[(1, on), (2, on), (3, on)]),
        Some(BrowserAction::UninstrumentAll(vec![1, 2, 3])),
        "all on"
    );
    assert_eq!(
        range(&[(1, on), (2, on), (3, Probe::Removing(ProbeId(0)))]),
        Some(BrowserAction::UninstrumentAll(vec![1, 2])),
        "one on its way out is skipped"
    );
    assert_eq!(
        range(&[(1, on), (2, on), (3, Probe::Adding)]),
        None,
        "one still on its way in"
    );
    assert_eq!(
        range(&[
            (1, Probe::Adding),
            (2, Probe::Removing(ProbeId(0))),
            (3, Probe::Removing(ProbeId(1)))
        ]),
        None,
        "nothing settled to change"
    );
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
    for c in ['d', 'q', ' ', 'i', 'I', 'j', '/'] {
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
        Intent::from(BrowserAction::Select {
            address: 7,
            extend: true
        }),
        Intent::SelectFunction {
            address: 7,
            extend: true
        }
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
        Intent::from(BrowserAction::InstrumentAll(vec![7, 8])),
        Intent::InstrumentAll {
            addresses: vec![7, 8]
        }
    );
    assert_eq!(
        Intent::from(BrowserAction::UninstrumentAll(vec![7, 8])),
        Intent::UninstrumentAll {
            addresses: vec![7, 8]
        }
    );
    assert_eq!(
        Intent::from(BrowserAction::SetFilter("x".into())),
        Intent::SetFilter { text: "x".into() }
    );
    assert_eq!(
        Intent::from(BrowserAction::EditFilter(true)),
        Intent::EditFilter { on: true }
    );
    assert_eq!(
        Intent::from(BrowserAction::FilterInstrumented(true)),
        Intent::FilterInstrumented { on: true }
    );
}

// ── render ───────────────────────────────────────────────────────────────────

#[test]
fn the_filter_line_says_only_the_instrumented_set_is_listed() {
    let probes = [(0x20, Probe::On(ProbeId(0)))];
    let (drawn, _) = draw(
        &tui::select::read(tui::select::browser, &only_instrumented("upd", &probes)),
        50,
        8,
    );
    let line = row(&drawn, 1);
    assert!(line.contains("/ upd   instrumented   1 of 3"), "{line}");
    let at = line.find("instrumented").expect("the tag") as u16;
    assert_eq!(drawn[(at, 1)].fg, tui::timeline::FOCUS);
    assert!(
        row(&drawn, 3).contains(" X  update_scene"),
        "{}",
        text(&drawn)
    );

    let (drawn, _) = draw(
        &tui::select::read(tui::select::browser, &model("upd", None, &probes)),
        50,
        8,
    );
    assert!(!row(&drawn, 1).contains("instrumented"), "{}", text(&drawn));
}

#[test]
fn an_empty_list_of_the_instrumented_set_says_why() {
    let (drawn, _) = draw(
        &tui::select::read(tui::select::browser, &only_instrumented("", &[])),
        50,
        8,
    );
    assert!(
        text(&drawn).contains("Nothing is instrumented."),
        "{}",
        text(&drawn)
    );

    let probes = [(0x10, Probe::On(ProbeId(0)))];
    let (drawn, _) = draw(
        &tui::select::read(tui::select::browser, &only_instrumented("upd", &probes)),
        50,
        8,
    );
    assert!(
        text(&drawn).contains("No instrumented function matches \"upd\"."),
        "{}",
        text(&drawn)
    );
}

#[test]
fn rows_show_an_x_for_each_instrumented_function_and_the_selection_reversed() {
    let probes = [(0x20, Probe::On(ProbeId(0))), (0x30, Probe::Adding)];
    let props = tui::select::read(tui::select::browser, &model("", Some(0x20), &probes));
    let (drawn, view) = draw(&props, 40, 8);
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
fn a_range_is_shaded_and_counted() {
    let props = Props {
        anchor: Some(1),
        ..listing(&["a", "b", "c"], Some(2))
    };
    let (drawn, _) = draw(&props, 40, 8);
    let text = text(&drawn);
    assert!(row(&drawn, 1).contains("3 of 3 · 2 selected"), "{text}");
    // Rows 3, 4 and 5 are a, b and c: a is the anchor, b the selection.
    assert_eq!(drawn[(3, 3)].bg, ratatui::style::Color::DarkGray, "{text}");
    assert!(drawn[(3, 4)].modifier.contains(Modifier::REVERSED));
    assert_ne!(
        drawn[(3, 5)].bg,
        ratatui::style::Color::DarkGray,
        "outside the range"
    );

    let (drawn, _) = draw(&listing(&["a", "b", "c"], Some(2)), 40, 8);
    assert!(!row(&drawn, 1).contains("selected"), "no range");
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
    assert!(says(Props::default()).contains("choose one in the launch panel"));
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
    let filtered_out = tui::select::read(tui::select::browser, &model("zzz", None, &[]));
    assert!(says(filtered_out.clone()).contains("No function matches \"zzz\""));
    let searching = Props {
        pending: true,
        ..filtered_out
    };
    assert!(says(searching).contains("searching…"));
}

#[test]
fn a_pending_filter_marks_its_count_as_unsettled() {
    let settled = tui::select::read(tui::select::browser, &model("update", None, &[]));
    let (drawn, _) = draw(&settled, 40, 8);
    assert!(row(&drawn, 1).contains("2 of 3"), "{}", text(&drawn));
    let pending = Props {
        pending: true,
        ..settled
    };
    let (drawn, _) = draw(&pending, 40, 8);
    assert!(row(&drawn, 1).contains("2… of 3"), "{}", text(&drawn));
}

// ── mounted ──────────────────────────────────────────────────────────────────

#[test]
fn only_a_filter_changes_which_functions_the_rows_hold() {
    use uniflow::{Read, Write};

    let state = uniflow::State::new(model("", Some(0x10), &[]));
    let props = tui::select::browser(&state.reader());
    let changes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = changes.clone();
    props.watch(move |_| {
        counted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    });
    let changed = || changes.load(std::sync::atomic::Ordering::Relaxed);

    // A poll's worth of change: a notice. Nothing the browser shows.
    let mut model = state.get();
    std::sync::Arc::make_mut(&mut model).notice = Some(app::Notice::warning("elsewhere"));
    state.set(model.clone());
    assert_eq!(changed(), 0);

    // Moving the selection and instrumenting change the props, but the rows
    // go on sharing one function list and one scan's answer.
    let before = model.browser.shown.clone();
    std::sync::Arc::make_mut(&mut model).phase = app::Phase::Idle;
    let model = support::apply(
        model,
        [
            Action::SelectFunction {
                address: 0x20,
                extend: false,
            },
            Action::Instrument(0x20),
        ],
    );
    state.set(model.clone());
    assert!(changed() > 0);
    assert_eq!(model.browser.shown, before, "the same scan, by identity");
    let mark = props.get().rows.get(2).map(|row| row.mark);
    assert_eq!(mark, Some(Mark::Adding));

    let model = support::apply(model, [Action::SetFilter("update".into())]);
    state.set(model);
    assert_eq!(props.get().rows.len(), 2);
}

#[test]
fn mounted_a_page_key_reads_the_last_draw_and_typing_filters_the_list() {
    let ui = Harness::<SymbolBrowser>::new(model("", Some(0x10), &[]), tui::select::browser);
    // Box, filter line and column header leave two rows of list.
    ui.draw(40, 6);
    assert!(ui.press(KeyCode::PageDown));
    assert_eq!(
        ui.settle(),
        [Action::SelectFunction {
            address: 0x20,
            extend: false
        }]
    );
    assert_eq!(ui.props().selected_index(), Some(2));

    assert!(ui.press(KeyCode::Char('/')));
    ui.settle();
    assert!(ui.press(KeyCode::Char('n')));
    assert_eq!(ui.settle(), [Action::SetFilter("n".into())]);
    // The scan has answered: three names hold an `n`, and the selection
    // stayed where it was.
    let props = ui.props();
    assert!(!props.pending);
    assert_eq!(props.rows.len(), 3);
    assert!(text(&ui.draw(40, 6)).contains("/ n"));

    assert!(ui.press(KeyCode::Char('o')));
    ui.settle();
    let props = ui.props();
    assert_eq!(props.rows.len(), 1, "only update_nodes holds `no`");
    assert_eq!(props.selected, Some(0x30), "the selection moved to it");
}

#[test]
fn mounted_a_range_is_extended_toggled_as_one_batch_and_dropped_by_a_filter() {
    let mut start = model("", Some(0x10), &[]);
    std::sync::Arc::make_mut(&mut start).phase = app::Phase::Idle;
    let ui = Harness::<SymbolBrowser>::new(start, tui::select::browser);
    ui.draw(40, 8);
    for _ in 0..2 {
        assert!(ui.press(KeyCode::Char('J')));
        ui.settle();
    }
    assert_eq!(ui.model().browser.anchor, Some(0x10));
    assert_eq!(ui.props().range(), Some(0..=2));

    assert!(ui.press(KeyCode::Char('i')));
    assert_eq!(
        ui.settle(),
        [Action::InstrumentAll([0x10, 0x30, 0x20].into())],
        "list order: render_frame, update_nodes, update_scene"
    );

    // The filter changes underneath, and the range goes with it.
    ui.apply([Action::SetFilter("update".into())]);
    assert_eq!(ui.props().anchor, None);
    assert_eq!(ui.props().range(), None);
}

#[test]
fn y_copies_the_selected_functions_name() {
    let props = listing(&["alpha", "beta"], Some(2));
    assert_eq!(
        key(&props, KeyCode::Char('y')),
        Some(BrowserAction::Copy("beta".into()))
    );
    assert_eq!(key(&listing(&["alpha"], None), KeyCode::Char('y')), None);
    let editing = Props {
        editing: true,
        ..props
    };
    assert_eq!(
        key(&editing, KeyCode::Char('y')),
        Some(BrowserAction::SetFilter("y".into())),
        "while editing, y is text"
    );
    assert_eq!(
        Intent::from(BrowserAction::Copy("beta".into())),
        Intent::Copy {
            text: "beta".into()
        }
    );
}

#[test]
fn a_paste_goes_on_the_end_of_the_filter_while_it_is_being_typed_into() {
    let props = Props {
        filter: "up".into(),
        ..listing(&["a"], Some(1))
    };
    assert_eq!(
        SymbolBrowser::on_paste(&props, &View::default(), "date"),
        None,
        "not editing"
    );
    let editing = Props {
        editing: true,
        ..props
    };
    assert_eq!(
        SymbolBrowser::on_paste(&editing, &View::default(), "date\r\n"),
        Some(BrowserAction::SetFilter("update".into()))
    );
}

#[test]
fn a_recordings_polls_do_not_reach_its_props() {
    let (recording, polled) = support::recording_and_polled();
    assert_eq!(
        support::props_changes(tui::select::browser, recording, [polled]),
        0
    );
}

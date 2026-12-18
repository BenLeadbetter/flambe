//! The call-stack tab, from its props alone: every key, what it draws, and the
//! frames it instruments.

mod support;

use crossterm::event::KeyCode;
use ratatui::style::{Color, Modifier};

use flambe_core as core;
use flambe_tui as tui;

use core::Intent;
use core::callstack::FrameRef;
use core::callstack::Way;
use core::model::Probe;
use tui::Component;
use tui::Request;
use tui::State;
use tui::callstack::{CallStackAction, CallStackTab, Props, View};

use support::harness::Harness;
use support::{buffer, press, row, text};

fn frame(name: &str, address: Option<u64>) -> core::callstack::Frame {
    core::callstack::Frame {
        name: name.into(),
        address,
        function: address.map(demo),
    }
}

/// The function at `address` in the `demo` module.
fn demo(address: u64) -> core::model::Function {
    core::model::Function {
        module: "demo".into(),
        offset: address,
    }
}

/// `c`, reached three ways: through `b`, through `detour` past a frame
/// nobody can name, and from a stack that was not captured.
fn stack(selected: Option<FrameRef>) -> core::callstack::CallStack {
    core::callstack::CallStack {
        function: "c".into(),
        ways: [
            Way {
                calls: 6,
                this_call: true,
                frames: Some([frame("b", Some(0x20)), frame("main", Some(0x30))].into()),
            },
            Way {
                calls: 3,
                this_call: false,
                frames: Some(
                    [
                        frame("detour", Some(0x40)),
                        frame("<unmapped>", None),
                        frame("main", Some(0x30)),
                    ]
                    .into(),
                ),
            },
            Way {
                calls: 1,
                this_call: false,
                frames: None,
            },
        ]
        .into(),
        selected,
        anchor: None,
    }
}

fn at(stack: usize, frame: usize) -> FrameRef {
    FrameRef { stack, frame }
}

fn props(selected: Option<FrameRef>, probes: &[(u64, Probe)]) -> Props {
    let mut instrumented = rpds::HashTrieMapSync::new_sync();
    for &(address, probe) in probes {
        instrumented.insert_mut(demo(address), probe);
    }
    Props {
        stack: Some(stack(selected)),
        instrumented,
        focused: true,
    }
}

fn key(props: &Props, code: KeyCode) -> Option<CallStackAction> {
    let modifiers = match code {
        KeyCode::Char(c) if c.is_uppercase() => crossterm::event::KeyModifiers::SHIFT,
        _ => crossterm::event::KeyModifiers::NONE,
    };
    CallStackTab::on_key(props, &View::default(), press(code, modifiers))
}

fn select(stack: usize, frame: usize) -> Option<CallStackAction> {
    Some(CallStackAction::Select(Some(at(stack, frame))))
}

// ── props ────────────────────────────────────────────────────────────────────

#[test]
fn props_are_the_models_call_stack_and_instrumented_set() {
    assert_eq!(
        support::props::call_stack(&State::default()),
        Props::default()
    );

    let enter = |timestamp| core::testing::Scripted::EnterFrom {
        probe: 0,
        thread: 259,
        timestamp,
        stack: 1,
    };
    let script = vec![
        core::testing::Scripted::Stack {
            id: 1,
            parent: 0,
            thread: 259,
            frames: vec![0x1_0000_0210, 0x1_0000_0310],
        },
        enter(1_000),
        core::testing::Scripted::Exit(0, 259, 1_100),
    ];
    let frozen = support::recorded_with(&[0x20], script, 0, true);
    let call = core::CallRef {
        thread: core::ThreadId(259),
        depth: 0,
        index: 0,
    };
    let model = support::apply(
        frozen,
        [
            support::select(call, None),
            support::focus(tui::model::Pane::CallStack),
        ],
    );
    let props = support::props::call_stack(&model);
    assert!(props.focused);
    assert_eq!(props.stack, model.app.call_stack);
    let stack = props.stack.expect("a call is selected");
    assert_eq!(stack.ways.len(), 1);
    assert_eq!(stack.ways[0].calls, 1);
    assert_eq!(stack.ways[0].frames.as_ref().map(|f| f.len()), Some(2));
}

// ── on_key ───────────────────────────────────────────────────────────────────

#[test]
fn j_and_k_move_through_every_stacks_frames() {
    let none = props(None, &[]);
    assert_eq!(key(&none, KeyCode::Char('j')), select(0, 0));
    assert_eq!(key(&none, KeyCode::Char('k')), select(1, 2));

    assert_eq!(
        key(&props(Some(at(0, 0)), &[]), KeyCode::Char('j')),
        select(0, 1)
    );
    assert_eq!(
        key(&props(Some(at(0, 1)), &[]), KeyCode::Down),
        select(1, 0),
        "into the next stack"
    );
    assert_eq!(
        key(&props(Some(at(1, 0)), &[]), KeyCode::Up),
        select(0, 1),
        "back out of it"
    );
    assert_eq!(
        key(&props(Some(at(0, 0)), &[]), KeyCode::Char('k')),
        None,
        "at the top"
    );
    assert_eq!(
        key(&props(Some(at(1, 2)), &[]), KeyCode::Char('j')),
        None,
        "at the bottom: the last stack has no frames"
    );
}

#[test]
fn braces_move_a_stack_at_a_time() {
    let brace = |selected, code| key(&props(selected, &[]), KeyCode::Char(code));
    assert_eq!(brace(None, '}'), select(0, 0));
    assert_eq!(brace(Some(at(0, 1)), '}'), select(1, 0));
    assert_eq!(
        brace(Some(at(1, 0)), '}'),
        None,
        "no later stack has frames"
    );

    assert_eq!(
        brace(Some(at(1, 2)), '{'),
        select(1, 0),
        "this stack's top first"
    );
    assert_eq!(brace(Some(at(1, 0)), '{'), select(0, 0));
    assert_eq!(brace(Some(at(0, 0)), '{'), None);
    assert_eq!(brace(None, '{'), select(1, 0));
}

fn extend(stack: usize, frame: usize) -> Option<CallStackAction> {
    Some(CallStackAction::Extend(at(stack, frame)))
}

#[test]
fn shift_j_and_k_or_shift_arrows_extend_a_range_a_frame_at_a_time() {
    assert_eq!(
        key(&props(Some(at(0, 0)), &[]), KeyCode::Char('J')),
        extend(0, 1)
    );
    assert_eq!(
        key(&props(Some(at(0, 1)), &[]), KeyCode::Char('J')),
        extend(1, 0),
        "across stacks"
    );
    assert_eq!(
        key(&props(Some(at(1, 0)), &[]), KeyCode::Char('K')),
        extend(0, 1)
    );
    assert_eq!(key(&props(None, &[]), KeyCode::Char('J')), extend(0, 0));
    assert_eq!(
        key(&props(Some(at(0, 0)), &[]), KeyCode::Char('K')),
        None,
        "at the top"
    );

    let shifted = |code| {
        CallStackTab::on_key(
            &props(Some(at(0, 1)), &[]),
            &View::default(),
            press(code, crossterm::event::KeyModifiers::SHIFT),
        )
    };
    assert_eq!(shifted(KeyCode::Down), extend(1, 0));
    assert_eq!(shifted(KeyCode::Up), extend(0, 0));
}

/// [`props`], with a range from `anchor` to `selected`.
fn ranged(anchor: FrameRef, selected: FrameRef, probes: &[(u64, Probe)]) -> Props {
    let mut props = props(Some(selected), probes);
    if let Some(stack) = &mut props.stack {
        stack.anchor = Some(anchor);
    }
    props
}

#[test]
fn i_on_a_range_toggles_all_of_it_as_one_batch() {
    let on = Probe::On(core::ProbeId(1));
    // `main`, then `detour` and `<unmapped>` in the next stack.
    assert_eq!(
        key(&ranged(at(0, 1), at(1, 1), &[]), KeyCode::Char('i')),
        Some(CallStackAction::InstrumentAll(vec![0x30, 0x40])),
        "every frame that can be"
    );
    assert_eq!(
        key(&ranged(at(1, 1), at(0, 1), &[]), KeyCode::Char('i')),
        Some(CallStackAction::InstrumentAll(vec![0x30, 0x40])),
        "whichever way round it was picked"
    );
    // `main` twice, once in each stack.
    let both = ranged(at(0, 1), at(1, 2), &[(0x30, on), (0x40, on)]);
    assert_eq!(
        key(&both, KeyCode::Char('i')),
        Some(CallStackAction::UninstrumentAll(vec![0x30, 0x40])),
        "a function the range lists twice is counted once"
    );
    assert_eq!(
        key(
            &ranged(at(0, 1), at(1, 0), &[(0x30, on), (0x40, Probe::Adding)]),
            KeyCode::Char('i')
        ),
        None,
        "left alone until the one on its way in lands"
    );
    assert_eq!(
        key(&ranged(at(1, 1), at(1, 1), &[]), KeyCode::Char('i')),
        None,
        "nothing in it can be instrumented"
    );
}

#[test]
fn shift_i_is_the_selected_frames_stack_whatever_the_range() {
    assert_eq!(
        key(&ranged(at(0, 0), at(1, 0), &[]), KeyCode::Char('I')),
        Some(CallStackAction::InstrumentAll(vec![0x40, 0x30]))
    );
}

#[test]
fn home_end_and_esc() {
    let middle = props(Some(at(0, 1)), &[]);
    assert_eq!(key(&middle, KeyCode::Home), select(0, 0));
    assert_eq!(key(&middle, KeyCode::End), select(1, 2));
    assert_eq!(
        key(&middle, KeyCode::Esc),
        Some(CallStackAction::Select(None))
    );
    assert_eq!(
        key(&props(None, &[]), KeyCode::Esc),
        None,
        "nothing to clear"
    );
}

#[test]
fn i_toggles_the_selected_frames_function() {
    let on = Probe::On(core::ProbeId(1));
    assert_eq!(
        key(&props(Some(at(0, 0)), &[]), KeyCode::Char('i')),
        Some(CallStackAction::Instrument(0x20))
    );
    assert_eq!(
        key(&props(Some(at(0, 0)), &[(0x20, on)]), KeyCode::Char('i')),
        Some(CallStackAction::Uninstrument(0x20))
    );
    for pending in [Probe::Adding, Probe::Removing(core::ProbeId(1))] {
        assert_eq!(
            key(
                &props(Some(at(0, 0)), &[(0x20, pending)]),
                KeyCode::Char('i')
            ),
            None,
            "{pending:?} is on its way"
        );
    }
    assert_eq!(
        key(&props(Some(at(1, 1)), &[]), KeyCode::Char('i')),
        None,
        "where an unmapped frame's function starts is not known"
    );
    assert_eq!(key(&props(None, &[]), KeyCode::Char('i')), None);
}

#[test]
fn shift_i_toggles_the_whole_stack_as_one_batch() {
    let on = Probe::On(core::ProbeId(1));
    assert_eq!(
        key(&props(Some(at(1, 1)), &[]), KeyCode::Char('I')),
        Some(CallStackAction::InstrumentAll(vec![0x40, 0x30])),
        "every frame that can be"
    );
    assert_eq!(
        key(&props(Some(at(1, 0)), &[(0x30, on)]), KeyCode::Char('I')),
        Some(CallStackAction::InstrumentAll(vec![0x40])),
        "only what is not instrumented"
    );
    assert_eq!(
        key(
            &props(Some(at(1, 0)), &[(0x30, on), (0x40, on)]),
            KeyCode::Char('I')
        ),
        Some(CallStackAction::UninstrumentAll(vec![0x40, 0x30])),
        "all of it, so a second I undoes the first"
    );
    assert_eq!(
        key(
            &props(Some(at(1, 0)), &[(0x30, on), (0x40, Probe::Adding)]),
            KeyCode::Char('I')
        ),
        None,
        "left alone until the one on its way in lands"
    );
    assert_eq!(key(&props(None, &[]), KeyCode::Char('I')), None);
}

#[test]
fn a_function_a_stack_lists_twice_is_batched_once() {
    let recursive = Props {
        stack: Some(core::callstack::CallStack {
            function: "f".into(),
            ways: [Way {
                calls: 1,
                this_call: true,
                frames: Some([frame("f", Some(0x10)), frame("f", Some(0x10))].into()),
            }]
            .into(),
            selected: Some(at(0, 0)),
            anchor: None,
        }),
        instrumented: rpds::HashTrieMapSync::new_sync(),
        focused: true,
    };
    assert_eq!(
        key(&recursive, KeyCode::Char('I')),
        Some(CallStackAction::InstrumentAll(vec![0x10]))
    );
}

#[test]
fn keys_are_ignored_without_the_focus_or_a_call() {
    let unfocused = Props {
        focused: false,
        ..props(Some(at(0, 0)), &[])
    };
    let empty = Props {
        focused: true,
        ..Props::default()
    };
    for code in [
        KeyCode::Char('j'),
        KeyCode::Char('k'),
        KeyCode::Char('J'),
        KeyCode::Char('}'),
        KeyCode::Char('i'),
        KeyCode::Char('I'),
        KeyCode::Esc,
    ] {
        assert_eq!(key(&unfocused, code), None, "{code:?} without the focus");
        assert_eq!(key(&empty, code), None, "{code:?} with no call");
    }
    let focused = props(Some(at(0, 0)), &[]);
    for code in [
        KeyCode::Char('x'),
        KeyCode::Char('/'),
        KeyCode::Enter,
        KeyCode::Char(' '),
    ] {
        assert_eq!(key(&focused, code), None, "{code:?} is not the tab's");
    }
}

// ── render ───────────────────────────────────────────────────────────────────

fn draw(props: &Props, width: u16, height: u16) -> ratatui::buffer::Buffer {
    buffer(width, height, |frame, area| {
        tui::draw_props::<CallStackTab>(props, &mut View::default(), frame, area)
    })
}

#[test]
fn with_no_call_it_says_how_to_choose_one() {
    let drawn = text(&draw(&Props::default(), 70, 4));
    assert!(drawn.contains("Call stack"), "{drawn}");
    assert!(
        drawn.contains("Select a call in the flame chart"),
        "{drawn}"
    );
}

#[test]
fn each_stack_is_its_share_of_the_calls_then_its_frames() {
    let on = Probe::On(core::ProbeId(1));
    let drawn = draw(&props(None, &[(0x30, on), (0x40, Probe::Adding)]), 50, 14);
    let rows: Vec<String> = (1..12)
        .map(|y| row(&drawn, y).trim_end().to_string())
        .collect();
    assert!(
        row(&drawn, 0).contains("Call stack · c"),
        "{}",
        text(&drawn)
    );
    assert_eq!(
        rows,
        [
            "│reached 3 ways · 10 calls                       │",
            "│─ 6 calls · 60% · this call                     │",
            "│    b                                           │",
            "│ X  main                                        │",
            "│─ 3 calls · 30%                                 │",
            "│ +  detour                                      │",
            "│    <unmapped>                                  │",
            "│ X  main                                        │",
            "│─ 1 calls · 10% · stack not captured            │",
            "│                                                │",
            "│                                                │",
        ]
    );
}

#[test]
fn the_selected_frame_is_reversed_and_an_unaddressed_one_dim() {
    let drawn = draw(&props(Some(at(1, 0)), &[]), 40, 12);
    // The box, the summary and three rows of the first stack come first.
    assert!(row(&drawn, 6).contains("detour"));
    assert!(drawn[(5, 6)].modifier.contains(Modifier::REVERSED));
    assert!(!drawn[(5, 3)].modifier.contains(Modifier::REVERSED));
    assert!(row(&drawn, 7).contains("<unmapped>"));
    assert!(drawn[(5, 7)].modifier.contains(Modifier::DIM));
}

#[test]
fn a_range_is_shaded_and_counted() {
    let drawn = draw(&ranged(at(0, 1), at(1, 1), &[]), 40, 12);
    assert!(row(&drawn, 1).contains("· 3 selected"), "{}", text(&drawn));
    // The box, the summary, then the first stack's header, `b` and `main`.
    assert!(row(&drawn, 3).contains("b"));
    assert_eq!(drawn[(5, 3)].bg, Color::Reset, "b is not in it");
    assert!(row(&drawn, 4).contains("main"));
    assert_eq!(drawn[(5, 4)].bg, Color::DarkGray);
    assert_eq!(drawn[(5, 5)].bg, Color::Reset, "nor is the next header");
    assert_eq!(drawn[(5, 6)].bg, Color::DarkGray, "detour");
    assert!(row(&drawn, 7).contains("<unmapped>"));
    assert!(
        drawn[(5, 7)].modifier.contains(Modifier::REVERSED),
        "the selection"
    );
    assert!(row(&drawn, 8).contains("main"));
    assert_eq!(drawn[(5, 8)].bg, Color::Reset, "past the selection");

    let plain = text(&draw(&props(Some(at(0, 1)), &[]), 40, 12));
    assert!(!plain.contains("selected"), "{plain}");
}

#[test]
fn a_tiny_share_is_not_rounded_to_nothing() {
    let props = Props {
        stack: Some(core::callstack::CallStack {
            function: "c".into(),
            ways: [
                Way {
                    calls: 999,
                    this_call: false,
                    frames: None,
                },
                Way {
                    calls: 1,
                    this_call: false,
                    frames: None,
                },
            ]
            .into(),
            selected: None,
            anchor: None,
        }),
        ..Props::default()
    };
    let drawn = text(&draw(&props, 50, 6));
    assert!(drawn.contains("1 calls · <1%"), "{drawn}");
}

// ── actions ──────────────────────────────────────────────────────────────────

#[test]
fn each_action_is_the_intent_of_the_same_name() {
    assert_eq!(
        Request::from(CallStackAction::Select(Some(at(1, 2)))),
        Request::App(Intent::SelectFrame {
            stack: 1,
            frame: 2,
            extend: false
        })
    );
    assert_eq!(
        Request::from(CallStackAction::Extend(at(1, 2))),
        Request::App(Intent::SelectFrame {
            stack: 1,
            frame: 2,
            extend: true
        })
    );
    assert_eq!(
        Request::from(CallStackAction::Select(None)),
        Request::App(Intent::ClearFrame)
    );
    assert_eq!(
        Request::from(CallStackAction::Instrument(0x20)),
        Request::App(Intent::Instrument { address: 0x20 })
    );
    assert_eq!(
        Request::from(CallStackAction::Uninstrument(0x20)),
        Request::App(Intent::Uninstrument { address: 0x20 })
    );
    assert_eq!(
        Request::from(CallStackAction::InstrumentAll(vec![0x20, 0x30])),
        Request::App(Intent::InstrumentAll {
            addresses: vec![0x20, 0x30]
        })
    );
    assert_eq!(
        Request::from(CallStackAction::UninstrumentAll(vec![0x20])),
        Request::App(Intent::UninstrumentAll {
            addresses: vec![0x20]
        })
    );
}

// ── mounted ──────────────────────────────────────────────────────────────────

fn pick(at: FrameRef) -> Request {
    Request::App(Intent::SelectFrame {
        stack: at.stack,
        frame: at.frame,
        extend: false,
    })
}

fn extend_to(at: FrameRef) -> Request {
    Request::App(Intent::SelectFrame {
        stack: at.stack,
        frame: at.frame,
        extend: true,
    })
}

fn focused(stack: core::callstack::CallStack) -> State {
    let state = support::state(core::Model::new(core::ModelInner {
        call_stack: Some(stack),
        ..core::ModelInner::default()
    }));
    support::apply(state, [support::focus(tui::model::Pane::CallStack)])
}

#[test]
fn mounted_keys_reach_the_context_as_intents() {
    let mut model = focused(stack(None));
    let ui = Harness::<CallStackTab>::new(support::props::call_stack(&model));
    ui.draw(40, 12);
    assert!(ui.press(KeyCode::Char('j')));
    assert_eq!(
        support::follow(&ui, &mut model, support::props::call_stack),
        [pick(at(0, 0))]
    );
    assert!(ui.press(KeyCode::Char('}')));
    assert_eq!(
        support::follow(&ui, &mut model, support::props::call_stack),
        [pick(at(1, 0))]
    );
    assert!(ui.press(KeyCode::Char('i')));
    assert_eq!(
        ui.sent(),
        [Request::App(Intent::Instrument { address: 0x40 })]
    );
    assert!(ui.press(KeyCode::Char('I')));
    assert_eq!(
        ui.sent(),
        [Request::App(Intent::InstrumentAll {
            addresses: vec![0x40, 0x30]
        })]
    );

    // A range back up into the first stack, through the real reducer.
    assert!(ui.press(KeyCode::Char('K')));
    assert_eq!(
        support::follow(&ui, &mut model, support::props::call_stack),
        [extend_to(at(0, 1))]
    );
    assert!(ui.press(KeyCode::Char('K')));
    assert_eq!(
        support::follow(&ui, &mut model, support::props::call_stack),
        [extend_to(at(0, 0))]
    );
    let stack = model.app.call_stack.clone().unwrap();
    assert_eq!(stack.anchor, Some(at(1, 0)));
    assert_eq!(stack.range(), Some(0..=2));
    assert!(ui.press(KeyCode::Char('i')));
    assert_eq!(
        ui.sent(),
        [Request::App(Intent::InstrumentAll {
            addresses: vec![0x20, 0x30, 0x40]
        })]
    );
    assert!(ui.press(KeyCode::Char('j')));
    support::follow(&ui, &mut model, support::props::call_stack);
    assert_eq!(
        model.app.call_stack.clone().unwrap().anchor,
        None,
        "a plain move drops it"
    );
    assert!(!ui.press(KeyCode::Char('x')));
}

#[test]
fn mounted_it_follows_its_props_underneath() {
    let model = support::apply(
        State::default(),
        [support::focus(tui::model::Pane::CallStack)],
    );
    let ui = Harness::<CallStackTab>::new(support::props::call_stack(&model));
    assert!(text(&ui.draw(70, 6)).contains("Select a call"));
    assert!(!ui.press(KeyCode::Char('j')), "no call, no frames");

    let mut model = focused(stack(Some(at(0, 1))));
    ui.set(support::props::call_stack(&model));
    let drawn = ui.draw(40, 12);
    assert!(row(&drawn, 4).contains("main"));
    assert!(drawn[(5, 4)].modifier.contains(Modifier::REVERSED));

    std::sync::Arc::make_mut(&mut model.app)
        .instrumented
        .insert_mut(demo(0x30), Probe::On(core::ProbeId(1)));
    ui.set(support::props::call_stack(&model));
    assert!(ui.press(KeyCode::Char('i')));
    assert_eq!(
        ui.sent(),
        [Request::App(Intent::Uninstrument { address: 0x30 })]
    );
}

#[test]
fn mounted_the_selection_scrolls_into_view_with_its_stacks_header() {
    let mut model = focused(stack(None));
    let ui = Harness::<CallStackTab>::new(support::props::call_stack(&model));
    // The box and the summary leave three rows of list.
    ui.draw(40, 6);
    assert!(ui.press(KeyCode::End));
    support::follow(&ui, &mut model, support::props::call_stack);
    let drawn = text(&ui.draw(40, 6));
    assert!(drawn.contains("<unmapped>"), "{drawn}");
    assert!(drawn.contains("main"), "{drawn}");
    assert_eq!(ui.view(|v| v.top), 5, "the last stack's header shows too");
    assert!(drawn.contains("stack not captured"), "{drawn}");

    assert!(ui.press(KeyCode::Char('{')));
    support::follow(&ui, &mut model, support::props::call_stack);
    ui.draw(40, 6);
    assert_eq!(ui.view(|v| v.top), 3, "the header above detour shows too");
    assert!(ui.press(KeyCode::Home));
    support::follow(&ui, &mut model, support::props::call_stack);
    ui.draw(40, 6);
    assert_eq!(ui.view(|v| v.top), 0);
}

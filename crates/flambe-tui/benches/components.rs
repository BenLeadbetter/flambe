//! What each component costs the app per change: its props change under it,
//! mounted as its parent mounts it, and it is drawn.
//!
//! ```sh
//! just bench-tui                       # every component
//! just bench-tui -- timeline           # one, by name
//! just bench-tui -- --save-baseline main  # then `-- --baseline main` to compare
//! ```
//!
//! Each case flips the props between two values a user would see one after
//! the other, so each iteration is a real change: uniflow propagates it, the
//! mounted component reads it, and the frame is drawn into a `TestBackend`.
//! A component whose base layer is cached is benched for a change outside its
//! key (the overlay alone redrawn) and one inside it.

use std::sync::Arc;

use criterion::{Criterion, criterion_group, criterion_main};
use ratatui::backend::TestBackend;

use flambe_core as core;
use flambe_tui as tui;

use core::testing::Scripted;
use tui::State;
use tui::browser::SymbolBrowser;
use tui::callstack::CallStackTab;
use tui::inspector::Inspector;
use tui::keybar::KeyBar;
use tui::launch::LaunchPanel;
use tui::notice::NoticeLine;
use tui::status::StatusLine;
use tui::tabbar::TabBar;
use tui::timeline::Timeline;
use tui::{Component, Mounted, Shell};

// NOTE: the tests' fixtures, so a case's props are the ones the tests use.
#[path = "../tests/support/mod.rs"]
mod support;

use support::harness::Sent;
use support::{apply, props};

/// The terminal the shell draws into, about a laptop's.
const WIDTH: u16 = 160;
const HEIGHT: u16 = 45;

/// About the area each part gets of that terminal in the shell's layout.
const TIMELINE: (u16, u16) = (104, 42);
const SIDE: (u16, u16) = (56, 26);
const INSPECTOR: (u16, u16) = (56, 16);
const LINE: (u16, u16) = (WIDTH, 1);

/// Bench `C` in an area of `size`, mounted on props flipping between `a` and
/// `b`, then drawn.
fn change<C: Component>(c: &mut Criterion, name: &str, size: (u16, u16), a: C::Props, b: C::Props) {
    use uniflow::Write;

    let sent = Sent::new();
    let state = uniflow::State::new(a.clone());
    let mounted = Mounted::<C>::new(state.reader(), &sent.context());
    let mut terminal = ratatui::Terminal::new(TestBackend::new(size.0, size.1)).expect("terminal");
    let mut flip = false;
    c.bench_function(name, |bench| {
        bench.iter(|| {
            flip = !flip;
            state.set(if flip { b.clone() } else { a.clone() });
            terminal
                .draw(|frame| mounted.draw(frame, frame.area()))
                .expect("draw");
        })
    });
}

/// Frozen over two seconds of two threads, each calling the first function
/// 500 times and the second inside each of those: 2,000 calls in all.
fn frozen() -> State {
    let mut script = Vec::new();
    for thread in [259, 515] {
        script.push(Scripted::ThreadState {
            thread,
            timestamp: 0,
            state: core::RunState::Running,
        });
        for i in 0..500 {
            let at = 1_000_000 + i * 4_000_000;
            script.push(Scripted::Enter(0, thread, at));
            script.push(Scripted::Enter(1, thread, at + 500_000));
            script.push(Scripted::Exit(1, thread, at + 1_500_000));
            script.push(Scripted::Exit(0, thread, at + 2_000_000));
        }
        script.push(Scripted::ThreadState {
            thread,
            timestamp: 2_000_000_000,
            state: core::RunState::Running,
        });
    }
    support::recorded_with(&[0x20, 0x40], script, 0, true)
}

/// `model` with the `index`th call of thread 259 selected.
fn selecting(model: &State, index: usize) -> State {
    apply(
        model.clone(),
        [support::select(
            core::CallRef {
                thread: core::ThreadId(259),
                depth: 0,
                index,
            },
            None,
        )],
    )
}

/// A recording, and the same recording a poll later.
fn polled() -> (State, State) {
    support::recording_and_polled()
}

/// A symbol browser over `count` functions, focused, the `selected`th
/// selected.
fn browsing(count: u64, selected: u64) -> tui::browser::Props {
    let entries = (0..count)
        .map(|i| core::FunctionEntry {
            name: format!("demo::module_{}::function_{i}", i % 97).into(),
            address: 0x1000 + i * 0x10,
        })
        .collect();
    let list = core::FunctionList::new("demo".into(), entries);
    let browser = core::browser::Browser {
        selected: Some(0x1000 + selected * 0x10),
        ..core::browser::Browser::default()
    };
    tui::browser::props(
        &browser,
        false,
        true,
        &core::Functions::Loaded(list),
        rpds::HashTrieMapSync::new_sync(),
    )
}

/// The floor under every case: a full terminal drawn with nothing changed in
/// it, the cost of the terminal and not of any component.
fn floor(c: &mut Criterion) {
    let mut terminal = ratatui::Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    c.bench_function("terminal/draw nothing", |bench| {
        bench.iter(|| {
            terminal.draw(|_| {}).expect("draw");
        })
    });
}

fn components(c: &mut Criterion) {
    let frozen = apply(frozen(), [support::focus(tui::model::Pane::Timeline)]);
    let first = selecting(&frozen, 10);
    let second = selecting(&frozen, 11);
    let zoomed = apply(
        first.clone(),
        [support::viewport(core::viewport::Viewport::At {
            start: std::time::Duration::from_millis(100),
            per_column: std::time::Duration::from_millis(2),
        })],
    );

    change::<Timeline>(
        c,
        "timeline/select a call (overlay)",
        TIMELINE,
        props::timeline(&first),
        props::timeline(&second),
    );
    change::<Timeline>(
        c,
        "timeline/zoom (base)",
        TIMELINE,
        props::timeline(&first),
        props::timeline(&zoomed),
    );
    change::<Inspector>(
        c,
        "inspector/select a call",
        INSPECTOR,
        props::inspector(&first),
        props::inspector(&second),
    );

    let (recording, later) = polled();
    change::<StatusLine>(
        c,
        "status/a poll",
        LINE,
        props::status(&recording),
        props::status(&later),
    );
    change::<KeyBar>(
        c,
        "keybar/focus",
        LINE,
        props::keys(&frozen),
        props::keys(&apply(
            frozen.clone(),
            [support::focus(tui::model::Pane::Browser)],
        )),
    );
    change::<NoticeLine>(
        c,
        "notice/a new notice",
        LINE,
        Some(core::Notice::warning("could not instrument 2 functions")),
        Some(core::Notice::info("Copied demo::module_3::function_3")),
    );

    change::<TabBar>(
        c,
        "tabbar/show another tab",
        (SIDE.0, 1),
        tui::tabbar::Props {
            shown: tui::model::Tab::Symbols,
            focused: true,
        },
        tui::tabbar::Props {
            shown: tui::model::Tab::CallStack,
            focused: true,
        },
    );

    change::<SymbolBrowser>(
        c,
        "browser/select a function (100k)",
        SIDE,
        browsing(100_000, 50_000),
        browsing(100_000, 50_001),
    );

    let stack = apply(
        apply(first.clone(), [support::focus(tui::model::Pane::CallStack)]),
        [tui::Request::App(core::Intent::SelectFrame {
            stack: 0,
            frame: 0,
            extend: false,
        })],
    );
    change::<CallStackTab>(
        c,
        "callstack/select a frame",
        SIDE,
        props::call_stack(&apply(
            first.clone(),
            [support::focus(tui::model::Pane::CallStack)],
        )),
        props::call_stack(&stack),
    );

    let launch = apply(
        support::state(core::Model::new(core::ModelInner {
            launch: support::spec(
                "/Users/me/dev/app/target/release/app",
                &["--threads", "8", "--input", "big file.wav"],
                None,
                &["RUST_LOG=info"],
            )
            .expect("a config"),
            ..core::ModelInner::default()
        })),
        [
            support::focus(tui::model::Pane::Launch),
            tui::Request::Tui(tui::Intent::EditLaunch {
                field: core::launch::LaunchField::Args,
            }),
        ],
    );
    let typed = apply(
        launch.clone(),
        [tui::Intent::SetLaunchDraft {
            text: "--threads 8 -".into(),
        }],
    );
    change::<LaunchPanel>(
        c,
        "launch/type into a field",
        SIDE,
        props::launch(&launch),
        props::launch(&typed),
    );
}

/// The composites: the tab area and the whole shell, as the app mounts them.
fn composites(c: &mut Criterion) {
    use uniflow::Write;

    let frozen = apply(frozen(), [support::focus(tui::model::Pane::Browser)]);
    let listing = |selected| {
        let mut props = props::shell(&frozen);
        props.tab = Arc::new(tui::tab::Props {
            shown: tui::model::Tab::Symbols,
            browser: Arc::new(browsing(100_000, selected)),
            ..tui::tab::Props::clone(&props.tab)
        });
        props
    };
    let (first, second) = (listing(50_000), listing(50_001));
    {
        let sent = Sent::new();
        let (a, b) = (first.tab.clone(), second.tab.clone());
        let state = uniflow::State::new(a.clone());
        let tab = tui::tab::Tab::new(&state.reader(), &sent.context());
        let mut terminal =
            ratatui::Terminal::new(TestBackend::new(SIDE.0, SIDE.1)).expect("terminal");
        let mut flip = false;
        c.bench_function("tab/select a function (100k)", |bench| {
            bench.iter(|| {
                flip = !flip;
                state.set(if flip { b.clone() } else { a.clone() });
                terminal
                    .draw(|frame| tab.draw(frame, frame.area()))
                    .expect("draw");
            })
        });
    }

    let (recording, later) = polled();
    for (name, a, b) in [
        (
            "shell/a poll",
            props::shell(&recording),
            props::shell(&later),
        ),
        ("shell/select a function (100k)", first, second),
    ] {
        let sent = Sent::new();
        let state = uniflow::State::new(a.clone());
        let shell = Shell::new(state.reader(), sent.context());
        let mut terminal =
            ratatui::Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
        let mut flip = false;
        c.bench_function(name, |bench| {
            bench.iter(|| {
                flip = !flip;
                state.set(if flip { b.clone() } else { a.clone() });
                terminal.draw(|frame| shell.draw(frame)).expect("draw");
            })
        });
    }
}

criterion_group!(benches, floor, components, composites);
criterion_main!(benches);

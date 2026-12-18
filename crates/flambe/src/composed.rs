//! The composed store end to end: the TUI's reducer wrapped around the
//! application's, as [`store`] builds it for the binary, with the real
//! effects, the real acquisition thread and a scripted session.
//!
//! flambe-tui's own tests run its components and its reducer against a
//! stand-in for the application's reducer (`flambe-tui/tests/support/app.rs`),
//! so that the crate depends on nothing of ours but `flambe-core`. These tests
//! cover what that leaves out:
//!
//! * keys pressed on the real [`tui::Shell`], over the props [`select::shell`]
//!   builds, reaching the real reducers and coming back as the next props:
//!   the filter's scan, a call followed to its stack, the launch panel's edits
//!   that the application takes and refuses, and the TUI's state following the
//!   application's when the target goes;
//! * the stand-in itself, checked against the real reducer for every intent it
//!   stands in for, so that it cannot drift from what the application does.

use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use uniflow::{Dispatch, Read};

use flambe_acquisition as acquisition;
use flambe_app as app;
use flambe_core as core;
use flambe_tui as tui;

use acquisition::testing::{BASE, Scripted, session_with};
use core::launch::LaunchField;
use core::{Functions, Phase, Probe};
use tui::model::{Pane, Tab};

use crate::{Action, Store, requests, select, store};

/// The functions the scripted module lists, by offset: what the browser shows.
const LISTED: [(u64, &str); 3] = [
    (0x100, "update_scene"),
    (0x200, "draw_frame"),
    (0x300, "scene_graph::walk"),
];

/// A thread's calls of the first instrumented function, each from the same
/// two callers (stack 1), and one whose stack never arrives (stack 2).
fn calls_with_stacks() -> Vec<Scripted> {
    let enter = |timestamp, stack| Scripted::EnterFrom {
        probe: 0,
        thread: 259,
        timestamp,
        stack,
    };
    let state = |timestamp| Scripted::ThreadState {
        thread: 259,
        timestamp,
        state: core::RunState::Running,
    };
    vec![
        state(500),
        Scripted::Stack {
            id: 1,
            parent: 0,
            thread: 259,
            frames: vec![BASE + 0x210, BASE + 0x310],
        },
        enter(1_000, 1),
        Scripted::Exit(0, 259, 1_100),
        enter(2_000, 1),
        Scripted::Exit(0, 259, 2_100),
        enter(3_000, 2),
        Scripted::Exit(0, 259, 3_100),
        state(4_000),
    ]
}

fn start_executor() {
    // NOTE: the executor is process-global and every test calls this; only the
    // first call wins, and the rest are harmless errors.
    let _ = uniflow::any_spawner::Executor::init_tokio();
}

/// The binary's store, over a scripted session (always pid 4242) that sends
/// `script` once recording, whose module lists [`LISTED`].
fn fake_store(script: Vec<Scripted>) -> Store {
    start_executor();
    let acquisition =
        app::Acquisition::spawn(Arc::new(move |_pid| Ok(session_with(script.clone(), 0))))
            .expect("acquisition thread");
    let mut deps = app::Deps::new(acquisition);
    deps.functions = Arc::new(|module| Ok(listing(module)));
    deps.clipboard = Arc::new(|_| Ok(()));
    store(deps)
}

/// [`LISTED`], as the real reader would read it from `module`.
fn listing(module: &acquisition::Module) -> core::FunctionList {
    let entries = LISTED.iter().map(|&(offset, name)| core::FunctionEntry {
        name: name.into(),
        address: BASE + offset,
    });
    core::FunctionList::new(module.name.clone(), entries.collect()).with_base(module.base)
}

/// The real shell, mounted on the store as the binary mounts it, drawn into
/// a test terminal.
struct Ui {
    store: Store,
    props: uniflow::Reader<tui::shell::Props>,
    shell: tui::Shell<app::Deps>,
    terminal: ratatui::Terminal<ratatui::backend::TestBackend>,
}

impl Ui {
    fn new(store: Store) -> Ui {
        let props = select::shell(&store.reader());
        let shell = tui::Shell::new(props.clone(), requests(&store));
        let backend = ratatui::backend::TestBackend::new(120, 40);
        let terminal = ratatui::Terminal::new(backend).expect("a test terminal");
        Ui {
            store,
            props,
            shell,
            terminal,
        }
    }

    fn dispatch(&self, action: app::Action) {
        self.store.dispatch(Action::App(action));
    }

    /// Press `code`, after a draw, as the binary's loop would: a component
    /// reads its layout from the last draw.
    fn press(&mut self, code: KeyCode) {
        let shell = &self.shell;
        self.terminal
            .draw(|frame| shell.draw(frame))
            .expect("draws");
        shell.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    /// Type `text` into what `typed` reads, a key a character, each landing
    /// before the next is pressed.
    ///
    /// NOTE: a key into text sends the whole text, built from the props, so a
    /// key pressed before the last has reached them would build on stale
    /// text. A person sees each character drawn before typing the next.
    /// FIXME: a fast burst of keys loses all but the last few (issue #47).
    async fn type_text(&mut self, text: &str, typed: fn(&tui::State) -> String) {
        for c in text.chars() {
            let want = format!("{}{c}", typed(&self.store.get()));
            self.press(KeyCode::Char(c));
            self.until("the key to land", |s| typed(s) == want).await;
        }
    }

    /// Delete `count` characters from the end of what `typed` reads, each
    /// landing before the next.
    async fn backspace(&mut self, count: usize, typed: fn(&tui::State) -> String) {
        for _ in 0..count {
            let mut want = typed(&self.store.get());
            want.pop();
            self.press(KeyCode::Backspace);
            self.until("the key to land", |s| typed(s) == want).await;
        }
    }

    /// Wait until the state satisfies `pred` and the props the shell is
    /// mounted on have caught up with it, or fail with what it looked like.
    async fn until(&self, what: &str, pred: impl Fn(&tui::State) -> bool) -> tui::State {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let state = self.store.get();
            if pred(&state) && self.props.get() == select::shell_of(&state) {
                return state;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {what}; the state is {state:#?}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn quit(mut self) {
        self.press(KeyCode::Char('q'));
        self.until("the quit", |s| s.app.finished()).await;
    }
}

/// The function `offset` into the scripted module.
fn fake(offset: u64) -> core::model::Function {
    core::model::Function {
        module: "fake".into(),
        offset,
    }
}

/// The browser's filter, as typed.
fn filter(state: &tui::State) -> String {
    state.app.browser.filter.to_string()
}

/// The launch panel's text being typed.
fn draft(state: &tui::State) -> String {
    state
        .tui
        .launch_panel
        .draft
        .as_deref()
        .unwrap_or_default()
        .to_string()
}

/// The names the browser shows, in order.
fn shown(state: &tui::State) -> Vec<String> {
    let Some(functions) = state.app.functions.loaded() else {
        return Vec::new();
    };
    let total = functions.len();
    let browser = &state.app.browser;
    (0..browser.shown.len(total))
        .filter_map(|row| browser.shown.entry(row, total))
        .map(|entry| functions.entries()[entry].name.to_string())
        .collect()
}

/// Attached to the scripted process, its functions read.
async fn attached(script: Vec<Scripted>) -> Ui {
    let ui = Ui::new(fake_store(script));
    ui.dispatch(app::Action::Attach(4242));
    ui.until("the functions", |s| {
        matches!(s.app.functions, Functions::Loaded(_))
    })
    .await;
    ui
}

// ── keys on the real shell, through the real reducers ───────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn a_filter_typed_into_the_browser_is_scanned_and_shown() {
    let mut ui = attached(vec![]).await;

    ui.press(KeyCode::Char('/'));
    ui.until("the typing", |s| s.tui.filter_editing).await;
    ui.type_text("scene", filter).await;
    let state = ui
        .until("the scan", |s| {
            &*s.app.browser.filter == "scene" && !s.app.browser.pending()
        })
        .await;
    assert_eq!(
        shown(&state),
        ["scene_graph::walk", "update_scene"],
        "by name"
    );
    assert_eq!(
        state.app.browser.selected,
        Some(BASE + 0x300),
        "the first row shown, as draw_frame is not"
    );

    ui.press(KeyCode::Enter);
    let state = ui
        .until("the typing to stop", |s| !s.tui.filter_editing)
        .await;
    assert_eq!(&*state.app.browser.filter, "scene", "the filter stays");

    ui.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn letting_go_of_the_target_stops_typing_into_its_filter() {
    let mut ui = attached(vec![]).await;

    ui.press(KeyCode::Char('/'));
    ui.until("the typing", |s| s.tui.filter_editing).await;
    ui.dispatch(app::Action::Detach);
    let state = ui
        .until("the detach", |s| s.app.phase == Phase::Detached)
        .await;
    assert!(!state.tui.filter_editing, "the list it filtered is gone");
    assert_eq!(state.app.functions, Functions::NotLoaded);

    ui.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_is_followed_from_the_timeline_to_how_it_was_reached() {
    let mut ui = attached(calls_with_stacks()).await;

    // `i` instruments the function the browser has selected: the first by
    // name, draw_frame.
    ui.press(KeyCode::Char('i'));
    ui.until("the probe", |s| {
        matches!(s.app.instrumented.get(&fake(0x200)), Some(Probe::On(_)))
    })
    .await;
    ui.press(KeyCode::Char(' '));
    ui.until("the recording", |s| s.app.phase.is_recording())
        .await;
    ui.press(KeyCode::Char(' '));
    ui.until("the freeze", |s| {
        s.app.phase == Phase::Idle && s.app.capture.as_ref().is_some_and(|c| c.is_frozen())
    })
    .await;

    // With nothing selected, a step selects a call in the view.
    ui.press(KeyCode::Char('T'));
    ui.until("the timeline", |s| s.tui.focus == Pane::Timeline)
        .await;
    ui.press(KeyCode::Char('l'));
    let state = ui
        .until("the call's stack", |s| s.app.call_stack.is_some())
        .await;
    let stack = state.app.call_stack.as_ref().expect("a stack");
    assert_eq!(stack.ways.len(), 2, "{stack:#?}");
    let callers: Vec<_> = stack.ways[0]
        .frames
        .iter()
        .flat_map(|frames| frames.iter())
        .map(|frame| &*frame.name)
        .collect();
    assert_eq!(callers, ["fake+0x20f", "fake+0x30f"]);

    ui.press(KeyCode::Char('C'));
    let state = ui
        .until("the call-stack tab", |s| s.tui.focus == Pane::CallStack)
        .await;
    assert_eq!(state.tui.tab, Tab::CallStack);
    ui.press(KeyCode::Char('j'));
    let state = ui
        .until("a frame", |s| {
            s.app
                .call_stack
                .as_ref()
                .is_some_and(|stack| stack.selected.is_some())
        })
        .await;
    assert_eq!(
        state
            .app
            .call_stack
            .as_ref()
            .and_then(|stack| stack.selected),
        Some(core::callstack::FrameRef { stack: 0, frame: 0 })
    );

    ui.quit().await;
}

/// Detached, with `/bin/ls -v` set to launch and the launch panel focused.
async fn launch_panel() -> Ui {
    let mut ui = Ui::new(fake_store(vec![]));
    let spec = app::launch::spec("/bin/ls", &["-v"], None, &[] as &[&str]);
    ui.dispatch(app::Action::SetLaunch(spec));
    ui.until("the program's functions", |s| {
        matches!(s.app.functions, Functions::Loaded(_))
    })
    .await;
    ui.press(KeyCode::Char('P'));
    ui.until("the launch panel", |s| s.tui.focus == Pane::Launch)
        .await;
    ui
}

/// The launch config's arguments.
fn args(state: &tui::State) -> Vec<String> {
    state
        .app
        .launch
        .args
        .iter()
        .map(|a| a.to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn text_the_application_refuses_stays_in_the_launch_panel_to_be_put_right() {
    let mut ui = launch_panel().await;

    ui.press(KeyCode::Char('j'));
    ui.until("the arguments", |s| {
        s.tui.launch_panel.field == LaunchField::Args
    })
    .await;
    ui.press(KeyCode::Enter);
    let state = ui
        .until("the draft", |s| s.tui.launch_panel.draft.is_some())
        .await;
    assert_eq!(state.tui.launch_panel.field, LaunchField::Args);
    assert_eq!(
        state.tui.launch_panel.draft.as_deref(),
        Some("-v"),
        "from the field's text"
    );

    ui.type_text(" 'unclosed", draft).await;
    ui.press(KeyCode::Enter);
    let state = ui
        .until("the refusal", |s| s.app.launch_refused.is_some())
        .await;
    assert_eq!(
        state.tui.launch_panel.draft.as_deref(),
        Some("-v 'unclosed")
    );
    assert_eq!(args(&state), ["-v"], "the config is as it was");
    assert_eq!(
        state.app.notice.as_ref().map(|n| n.severity),
        Some(core::Severity::Warning)
    );

    ui.backspace("'unclosed".len(), draft).await;
    ui.type_text("'two words'", draft).await;
    ui.press(KeyCode::Enter);
    let state = ui
        .until("the edit to be taken", |s| {
            s.tui.launch_panel.draft.is_none()
        })
        .await;
    assert_eq!(args(&state), ["-v", "two words"]);
    assert_eq!(state.app.launch_refused, None);

    ui.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_launch_config_is_not_edited_under_an_attached_process() {
    let mut ui = launch_panel().await;

    // Typing starts with no process, and one is attached before it ends: the
    // application refuses the text, which stays.
    ui.press(KeyCode::Enter);
    ui.until("the draft", |s| s.tui.launch_panel.draft.is_some())
        .await;
    ui.dispatch(app::Action::Attach(4242));
    ui.until("the attach", |s| s.app.phase == Phase::Idle).await;
    ui.type_text("x", draft).await;
    ui.press(KeyCode::Enter);
    let state = ui
        .until("the refusal", |s| s.app.launch_refused.is_some())
        .await;
    assert_eq!(&*state.app.launch.program, "/bin/ls");
    assert_eq!(state.tui.launch_panel.draft.as_deref(), Some("/bin/lsx"));

    // Attached, enter starts no typing: the panel does not offer it.
    ui.press(KeyCode::Esc);
    ui.until("the draft dropped", |s| s.tui.launch_panel.draft.is_none())
        .await;
    ui.press(KeyCode::Enter);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let state = ui.until("the state to settle", |_| true).await;
    assert_eq!(state.tui.launch_panel.draft, None);

    ui.quit().await;
}

// ── the stand-in the TUI's tests use, against the real reducer ──────────────

// NOTE: the file flambe-tui's tests use, compiled here too, so that the
// application's real reducer can be put beside it.
#[allow(dead_code)]
#[path = "../../flambe-tui/tests/support/app.rs"]
mod stand_in;

/// What the stand-in claims to model: the timeline's view and selection, the
/// call stack, the browser's filter and selection, and the instrumented set.
#[derive(Debug, PartialEq)]
struct Modelled {
    viewport: core::viewport::Viewport,
    selected: Option<core::CallRef>,
    call_stack: Option<core::callstack::CallStack>,
    filter: Arc<str>,
    only_instrumented: bool,
    rows: Vec<u64>,
    browser_selected: Option<u64>,
    browser_anchor: Option<u64>,
    instrumented: Vec<(core::model::Function, Probe)>,
}

fn modelled(model: &core::ModelInner) -> Modelled {
    let browser = &model.browser;
    let rows = model.functions.loaded().map_or_else(Vec::new, |functions| {
        let total = functions.len();
        (0..browser.shown.len(total))
            .filter_map(|row| browser.shown.entry(row, total))
            .map(|entry| functions.entries()[entry].address)
            .collect()
    });
    let mut instrumented: Vec<_> = model
        .instrumented
        .iter()
        .map(|(function, probe)| (function.clone(), *probe))
        .collect();
    instrumented.sort_by(|(a, _), (b, _)| (&a.module, a.offset).cmp(&(&b.module, b.offset)));
    Modelled {
        viewport: model.viewport,
        selected: model.selected,
        call_stack: model.call_stack.clone(),
        filter: Arc::clone(&browser.filter),
        only_instrumented: browser.only_instrumented,
        rows,
        browser_selected: browser.selected,
        browser_anchor: browser.anchor,
        instrumented,
    }
}

/// `intents` through the real reducer, its effects not run: for the intents
/// whose change is made in the reducer itself.
fn real(model: core::Model, intents: &[core::Intent]) -> core::Model {
    intents.iter().fold(model, |model, intent| {
        app::reducer(model, app::Action::from(intent.clone())).0
    })
}

/// `intents` through the stand-in.
fn standing_in(model: core::Model, intents: &[core::Intent]) -> core::Model {
    intents.iter().fold(model, |model, intent| {
        stand_in::reduce(model, intent.clone()).0
    })
}

/// A frozen capture of [`calls_with_stacks`], draw_frame traced and all
/// three listed: the model the stand-in is checked from.
async fn frozen() -> core::Model {
    let mut ui = attached(calls_with_stacks()).await;
    ui.press(KeyCode::Char('i'));
    ui.until("the probe", |s| {
        matches!(s.app.instrumented.get(&fake(0x200)), Some(Probe::On(_)))
    })
    .await;
    ui.press(KeyCode::Char(' '));
    ui.until("the recording", |s| s.app.phase.is_recording())
        .await;
    ui.press(KeyCode::Char(' '));
    let state = ui
        .until("the freeze", |s| {
            s.app.phase == Phase::Idle && s.app.capture.as_ref().is_some_and(|c| c.is_frozen())
        })
        .await;
    ui.quit().await;
    state.app
}

fn call(index: usize) -> core::Intent {
    core::Intent::SelectCall {
        thread: 259,
        depth: 0,
        index,
        viewport: Some(core::viewport::Viewport::At {
            start: Duration::from_nanos(1_234),
            per_column: Duration::from_nanos(37),
        }),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_stand_in_does_what_the_application_does_with_each_intent_it_stands_in_for() {
    use core::Intent::*;

    let frozen = frozen().await;
    let cases: Vec<(&str, Vec<core::Intent>)> = vec![
        (
            "a viewport, snapped",
            vec![SetViewport {
                viewport: core::viewport::Viewport::At {
                    start: Duration::from_nanos(1_001),
                    per_column: Duration::from_nanos(13),
                },
            }],
        ),
        ("a call and its stack", vec![call(2)]),
        ("a call not there", vec![call(99)]),
        ("the same call again", vec![call(2), call(2)]),
        ("no call", vec![call(2), ClearCall]),
        (
            "a frame, a range and none",
            vec![
                call(2),
                SelectFrame {
                    stack: 0,
                    frame: 0,
                    extend: false,
                },
                SelectFrame {
                    stack: 0,
                    frame: 1,
                    extend: true,
                },
            ],
        ),
        (
            "a frame not there",
            vec![
                call(2),
                SelectFrame {
                    stack: 5,
                    frame: 0,
                    extend: false,
                },
            ],
        ),
        (
            "no frame",
            vec![
                call(2),
                SelectFrame {
                    stack: 0,
                    frame: 1,
                    extend: false,
                },
                ClearFrame,
            ],
        ),
        (
            "a function, then a range of them",
            vec![
                SelectFunction {
                    address: BASE + 0x200,
                    extend: false,
                },
                SelectFunction {
                    address: BASE + 0x300,
                    extend: true,
                },
            ],
        ),
        (
            "probes asked for under a process",
            vec![
                Instrument {
                    address: BASE + 0x100,
                },
                InstrumentAll {
                    addresses: vec![BASE + 0x100, BASE + 0x300],
                },
            ],
        ),
        (
            "probes asked off under a process",
            vec![
                Uninstrument {
                    address: BASE + 0x200,
                },
                UninstrumentAll {
                    addresses: vec![BASE + 0x200, BASE + 0x300],
                },
            ],
        ),
    ];
    for (case, intents) in cases {
        assert_eq!(
            modelled(&standing_in(frozen.clone(), &intents)),
            modelled(&real(frozen.clone(), &intents)),
            "{case}: {intents:?}"
        );
    }
}

/// `intents` through a real store started from `model`, once the scans they
/// start have answered: for the filter, whose change is made in an effect.
async fn settled(model: core::Model, intents: &[core::Intent]) -> core::Model {
    start_executor();
    let acquisition = app::Acquisition::spawn(Arc::new(|_pid| Ok(session_with(vec![], 0))))
        .expect("acquisition thread");
    let store =
        uniflow::Store::builder_with_deps(model, app::reducer, app::Deps::new(acquisition)).build();
    for intent in intents {
        store.dispatch(app::Action::from(intent.clone()));
    }
    let last = intents.len();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        // NOTE: the dispatches are asynchronous: wait for the last to land,
        // as well as for its scan.
        let model = store.get();
        let landed = landed(&model, &intents[last - 1]);
        if landed && !model.browser.pending() {
            return model;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {intents:?}; the model is {model:#?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Whether `intent`, a filter's, is what `model` shows.
fn landed(model: &core::ModelInner, intent: &core::Intent) -> bool {
    match intent {
        core::Intent::SetFilter { text } => *model.browser.filter == **text,
        core::Intent::FilterInstrumented { on } => model.browser.only_instrumented == *on,
        _ => true,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_stand_ins_filter_shows_what_the_applications_scan_shows() {
    use core::Intent::*;

    let frozen = frozen().await;
    let text = |text: &str| SetFilter { text: text.into() };
    let cases: Vec<(&str, Vec<core::Intent>)> = vec![
        ("a filter", vec![text("scene")]),
        ("in either case", vec![text("SCENE")]),
        ("matching nothing", vec![text("nothing")]),
        ("cleared", vec![text("draw"), text("")]),
        (
            "keeping a selection it still shows",
            vec![
                SelectFunction {
                    address: BASE + 0x300,
                    extend: false,
                },
                text("scene"),
            ],
        ),
        (
            "only the instrumented",
            vec![FilterInstrumented { on: true }],
        ),
        (
            "only the instrumented, filtered",
            vec![FilterInstrumented { on: true }, text("draw")],
        ),
    ];
    for (case, intents) in cases {
        let real = settled(frozen.clone(), &intents).await;
        assert_eq!(
            modelled(&standing_in(frozen.clone(), &intents)),
            modelled(&real),
            "{case}: {intents:?}"
        );
    }
}

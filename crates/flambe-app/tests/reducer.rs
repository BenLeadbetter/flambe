//! The pure reducer, with no runtime, no store and no thread.
//!
//! [`reduce`] returns the effect it wants as a plain [`Command`], so every
//! transition here is an exact assertion on two values: the new model and the
//! command.

mod support;

use std::ops::ControlFlow;
use std::sync::Arc;
use std::time::Duration;

use flambe_acquisition as acquisition;
use flambe_app as app;

use acquisition::ProbeId;
use acquisition::testing::{BASE, Scripted};
use app::browser::{Shown, scan};
use app::viewport::{self, Viewport};
use app::{
    Action, Command, FrameRef, Function, Functions, Model, ModelInner, Op, Pane, Phase, Placed,
    Probe, Severity, Tab, reduce,
};

/// Apply actions in turn, collecting the commands they asked for.
fn run(model: Model, actions: impl IntoIterator<Item = Action>) -> (Model, Vec<Command>) {
    let mut commands = Vec::new();
    let model = actions.into_iter().fold(model, |model, action| {
        let (model, command) = reduce(model, action);
        commands.extend(command);
        model
    });
    (model, commands)
}

fn idle() -> Model {
    let session = support::session();
    let (model, _) = run(
        Model::default(),
        [
            Action::Attach(session.pid()),
            Action::Attached(support::target(&session)),
        ],
    );
    assert_eq!(model.phase, Phase::Idle);
    model
}

#[test]
fn toggling_while_detached_says_why_and_asks_for_nothing() {
    let (model, command) = reduce(Model::default(), Action::ToggleRecording);
    assert_eq!(model.phase, Phase::Detached);
    assert_eq!(command, None);
    assert_eq!(
        model.notice.clone().map(|n| n.severity),
        Some(Severity::Warning)
    );
}

#[test]
fn a_record_freeze_cycle_issues_each_command_once() {
    let (session, snapshot) = support::recording();
    let id = snapshot.id();
    let (model, commands) = run(
        Model::default(),
        [
            Action::Attach(4242),
            Action::Attached(support::target(&session)),
            Action::ToggleRecording,
            Action::RecordingStarted(id),
            Action::CaptureAdvanced(snapshot.clone()),
            Action::ToggleRecording,
        ],
    );
    assert_eq!(
        commands,
        [
            Command::Attach(4242),
            Command::LoadFunctions,
            Command::Start,
            Command::Poll,
            Command::Freeze
        ]
    );
    assert_eq!(model.phase, Phase::Freezing);
    assert_eq!(model.capture, Some(snapshot));
}

#[test]
fn a_second_space_while_starting_does_not_race_the_first() {
    let (model, commands) = run(idle(), [Action::ToggleRecording, Action::ToggleRecording]);
    assert_eq!(model.phase, Phase::Starting);
    assert_eq!(commands, [Command::Start]);
}

#[test]
fn a_snapshot_landing_after_the_freeze_does_not_replace_the_frozen_capture() {
    let (mut session, snapshot) = support::recording();
    let frozen = session.freeze().expect("freeze");
    let (model, _) = run(
        idle(),
        [
            Action::ToggleRecording,
            Action::RecordingStarted(snapshot.id()),
            Action::ToggleRecording,
            Action::CaptureFrozen(frozen.clone()),
            // The poll that was in flight when the user pressed space.
            Action::CaptureAdvanced(snapshot),
        ],
    );
    assert_eq!(model.phase, Phase::Idle);
    assert!(Arc::ptr_eq(model.capture.as_ref().unwrap(), &frozen));
}

#[test]
fn a_snapshot_of_another_capture_or_an_older_generation_is_ignored() {
    let (mut session, first) = support::recording();
    let newer = session.poll().expect("poll");
    assert!(newer.generation() > first.generation());
    session.freeze().expect("freeze");
    session.start_capture().expect("second start");
    let other = session.poll().expect("poll");
    assert_ne!(other.id(), first.id());

    let (model, _) = run(
        idle(),
        [
            Action::ToggleRecording,
            Action::RecordingStarted(first.id()),
            Action::CaptureAdvanced(newer.clone()),
            Action::CaptureAdvanced(first),
            Action::CaptureAdvanced(other),
        ],
    );
    assert!(Arc::ptr_eq(model.capture.as_ref().unwrap(), &newer));
}

#[test]
fn each_failure_falls_back_to_a_phase_that_is_true() {
    let failed = |op| Action::AcquisitionFailed {
        op,
        message: "nope".into(),
    };

    let (model, commands) = run(Model::default(), [Action::Attach(1), failed(Op::Attach)]);
    assert_eq!(
        (model.phase, model.target.is_none()),
        (Phase::Detached, true)
    );
    assert_eq!(commands, [Command::Attach(1)]);
    assert_eq!(
        model.notice.clone().map(|n| n.severity),
        Some(Severity::Error)
    );

    let (model, _) = run(idle(), [Action::ToggleRecording, failed(Op::Start)]);
    assert_eq!(model.phase, Phase::Idle);

    let (_session, snapshot) = support::recording();
    let recording = || {
        run(
            idle(),
            [
                Action::ToggleRecording,
                Action::RecordingStarted(snapshot.id()),
            ],
        )
        .0
    };

    let (model, _) = run(recording(), [Action::ToggleRecording, failed(Op::Freeze)]);
    assert_eq!(model.phase, Phase::Idle);

    // A failed drain ends the poll loop, so freeze what there is rather than
    // claim to still be recording.
    let (model, commands) = run(recording(), [failed(Op::Poll)]);
    assert_eq!(model.phase, Phase::Freezing);
    assert_eq!(commands, [Command::Freeze]);
}

#[test]
fn quitting_detaches_before_it_finishes() {
    let (model, commands) = run(idle(), [Action::Quit]);
    assert_eq!(model.phase, Phase::Detaching);
    assert_eq!(commands, [Command::Detach]);
    assert!(!model.finished());

    let (model, _) = run(model, [Action::Detached]);
    assert!(model.finished());
}

#[test]
fn quitting_while_attaching_lets_go_as_soon_as_the_attach_lands() {
    let session = support::session();
    let (model, commands) = run(
        Model::default(),
        [
            Action::Attach(4242),
            Action::Quit,
            Action::Attached(support::target(&session)),
        ],
    );
    assert_eq!(commands, [Command::Attach(4242), Command::Detach]);
    assert_eq!(model.phase, Phase::Detaching);
}

#[test]
fn quitting_while_detached_is_immediate() {
    let (model, commands) = run(Model::default(), [Action::Quit]);
    assert!(commands.is_empty());
    assert!(model.finished());
}

/// Idle over a frozen capture in which thread 259 called a function twice,
/// the first time calling it again inside.
fn frozen() -> Model {
    let mut session = acquisition::testing::session_with(
        vec![
            Scripted::Enter(0, 259, 1_100),
            Scripted::Enter(0, 259, 1_200),
            Scripted::Exit(0, 259, 1_300),
            Scripted::Exit(0, 259, 1_400),
            Scripted::Enter(0, 259, 1_500),
            Scripted::Exit(0, 259, 1_600),
        ],
        0,
    );
    session
        .instrument(&acquisition::FunctionSpec::Address(BASE + 0x20))
        .expect("instrument");
    let id = session.start_capture().expect("start");
    let snapshot = session.poll().expect("poll");
    let (model, _) = run(
        idle(),
        [
            Action::ToggleRecording,
            Action::RecordingStarted(id),
            Action::CaptureAdvanced(snapshot),
            Action::ToggleRecording,
            Action::CaptureFrozen(session.freeze().expect("freeze")),
        ],
    );
    assert_eq!(model.phase, Phase::Idle);
    model
}

fn call(depth: usize, index: usize) -> acquisition::CallRef {
    acquisition::CallRef {
        thread: acquisition::ThreadId(259),
        depth,
        index,
    }
}

fn select(call: acquisition::CallRef) -> Action {
    Action::SelectCall {
        call: Some(call),
        viewport: None,
    }
}

#[test]
fn a_call_in_the_frozen_capture_can_be_selected_and_cleared() {
    let (model, commands) = run(frozen(), [select(call(1, 0))]);
    assert_eq!(model.selected, Some(call(1, 0)));
    assert!(commands.is_empty());

    let (model, _) = run(
        model,
        [Action::SelectCall {
            call: None,
            viewport: None,
        }],
    );
    assert_eq!(model.selected, None);
}

#[test]
fn a_call_the_capture_does_not_hold_is_not_selected() {
    let (model, _) = run(frozen(), [select(call(0, 1))]);
    for missing in [
        call(0, 2),
        call(2, 0),
        acquisition::CallRef {
            thread: acquisition::ThreadId(1),
            ..call(0, 0)
        },
    ] {
        let (after, _) = run(model.clone(), [select(missing)]);
        assert_eq!(
            after.selected,
            Some(call(0, 1)),
            "{missing:?} kept what was"
        );
    }
}

#[test]
fn no_call_is_selected_while_recording() {
    let mut session = support::session();
    let id = session.start_capture().expect("start");
    let (model, _) = run(
        idle(),
        [
            Action::ToggleRecording,
            Action::RecordingStarted(id),
            Action::CaptureAdvanced(session.poll().expect("poll")),
            select(call(0, 0)),
        ],
    );
    assert_eq!(model.selected, None);
}

#[test]
fn a_new_recording_forgets_the_selected_call() {
    let selected = run(frozen(), [select(call(0, 0))]).0;
    let (model, _) = run(
        selected,
        [
            Action::ToggleRecording,
            Action::RecordingStarted(acquisition::CaptureId(999)),
        ],
    );
    assert_eq!(model.selected, None);
    assert_eq!(model.call_stack, None);
}

// ── The call stack ───────────────────────────────────────────────────────────

/// Idle over a frozen capture in which thread 259 called a function three
/// times: twice from one stack of two callers, once from a stack that never
/// arrived.
fn stacked() -> Model {
    let enter = |timestamp, stack| Scripted::EnterFrom {
        probe: 0,
        thread: 259,
        timestamp,
        stack,
    };
    let mut session = acquisition::testing::session_with(
        vec![
            Scripted::Stack {
                id: 1,
                parent: 0,
                thread: 259,
                frames: vec![BASE + 0x210, BASE + 0x310],
            },
            enter(1_100, 1),
            Scripted::Exit(0, 259, 1_200),
            enter(1_300, 2),
            Scripted::Exit(0, 259, 1_400),
            enter(1_500, 1),
            Scripted::Exit(0, 259, 1_600),
        ],
        0,
    );
    session
        .instrument(&acquisition::FunctionSpec::Address(BASE + 0x20))
        .expect("instrument");
    let id = session.start_capture().expect("start");
    let (model, _) = run(
        idle(),
        [
            Action::ToggleRecording,
            Action::RecordingStarted(id),
            Action::ToggleRecording,
            Action::CaptureFrozen(session.freeze().expect("freeze")),
        ],
    );
    model
}

fn frame(stack: usize, frame: usize) -> FrameRef {
    FrameRef { stack, frame }
}

fn pick(at: FrameRef) -> Action {
    Action::SelectFrame {
        frame: Some(at),
        extend: false,
    }
}

fn extend_to(at: FrameRef) -> Action {
    Action::SelectFrame {
        frame: Some(at),
        extend: true,
    }
}

#[test]
fn selecting_a_call_shows_how_its_function_was_reached() {
    assert_eq!(stacked().call_stack, None, "no call is selected");
    let (model, _) = run(stacked(), [select(call(0, 0))]);
    let stack = model.call_stack.clone().expect("a call is selected");
    assert_eq!(stack.selected, None);
    assert_eq!(stack.ways.len(), 2);

    let way = &stack.ways[0];
    assert_eq!((way.calls, way.this_call), (2, true));
    let frames = way.frames.as_ref().expect("captured");
    let names: Vec<&str> = frames.iter().map(|f| &*f.name).collect();
    // The scripted module has no symbols, so a frame is named by where
    // it is, and where its function starts is not known: it cannot be
    // instrumented.
    assert_eq!(names, ["fake+0x20f", "fake+0x30f"]);
    assert_eq!(frames[0].address, None);

    let way = &stack.ways[1];
    assert_eq!((way.calls, way.this_call), (1, false));
    assert_eq!(way.frames, None, "never arrived");

    let (model, _) = run(stacked(), [select(call(0, 1))]);
    let stack = model.call_stack.clone().expect("a call is selected");
    assert!(!stack.ways[0].this_call);
    assert!(stack.ways[1].this_call);
}

#[test]
fn only_a_frame_the_stack_lists_can_be_selected() {
    let (model, commands) = run(stacked(), [select(call(0, 0)), pick(frame(0, 1))]);
    assert!(commands.is_empty());
    assert_eq!(
        model.call_stack.as_ref().unwrap().selected,
        Some(frame(0, 1))
    );

    for missing in [frame(0, 2), frame(1, 0), frame(2, 0)] {
        let (after, _) = run(model.clone(), [pick(missing)]);
        assert_eq!(
            after.call_stack.clone().unwrap().selected,
            Some(frame(0, 1)),
            "{missing:?} kept what was"
        );
    }

    let (model, _) = run(
        model,
        [Action::SelectFrame {
            frame: None,
            extend: false,
        }],
    );
    assert_eq!(model.call_stack.clone().unwrap().selected, None);

    let (model, _) = run(stacked(), [pick(frame(0, 0))]);
    assert_eq!(model.call_stack, None, "with no call there is no frame");
}

#[test]
fn extending_the_frame_selection_anchors_a_range_where_it_was() {
    let (model, _) = run(
        stacked(),
        [
            select(call(0, 0)),
            pick(frame(0, 0)),
            extend_to(frame(0, 1)),
        ],
    );
    let stack = model.call_stack.clone().unwrap();
    assert_eq!(stack.anchor, Some(frame(0, 0)));
    assert_eq!(stack.selected, Some(frame(0, 1)));
    assert_eq!(stack.range(), Some(0..=1));

    let (back, _) = run(model.clone(), [extend_to(frame(0, 0))]);
    let back = back.call_stack.clone().unwrap();
    assert_eq!(back.anchor, Some(frame(0, 0)), "the anchor stays put");
    assert_eq!(back.range(), Some(0..=0));

    let (missing, _) = run(model.clone(), [extend_to(frame(1, 0))]);
    assert_eq!(missing.call_stack, model.call_stack, "nothing changes");

    let (same, _) = run(model.clone(), [select(call(0, 0))]);
    assert_eq!(same.call_stack, model.call_stack, "the same call keeps it");

    let (plain, _) = run(model.clone(), [pick(frame(0, 0))]);
    assert_eq!(
        plain.call_stack.clone().unwrap().anchor,
        None,
        "a plain move drops it"
    );

    let (none, _) = run(
        model,
        [Action::SelectFrame {
            frame: None,
            extend: true,
        }],
    );
    let none = none.call_stack.clone().unwrap();
    assert_eq!((none.selected, none.anchor), (None, None));
}

#[test]
fn an_extending_first_move_selects_one_frame() {
    let (model, _) = run(stacked(), [select(call(0, 0)), extend_to(frame(0, 1))]);
    let stack = model.call_stack.clone().unwrap();
    assert_eq!(stack.anchor, None, "there was nowhere to anchor it");
    assert_eq!(stack.range(), None);
}

#[test]
fn the_frame_is_kept_for_the_same_call_and_dropped_for_another() {
    let (model, _) = run(stacked(), [select(call(0, 0)), pick(frame(0, 1))]);
    let (same, _) = run(model.clone(), [select(call(0, 0))]);
    assert_eq!(same.call_stack.clone().unwrap().selected, Some(frame(0, 1)));

    let (other, _) = run(model.clone(), [select(call(0, 2))]);
    assert_eq!(other.call_stack.clone().unwrap().selected, None);

    let (missing, _) = run(model.clone(), [select(call(0, 9))]);
    assert_eq!(missing.call_stack, model.call_stack, "nothing changes");

    let (none, _) = run(
        model,
        [Action::SelectCall {
            call: None,
            viewport: None,
        }],
    );
    assert_eq!(none.call_stack, None);
}

#[test]
fn the_tab_shown_is_the_last_of_the_two_to_have_the_focus() {
    assert_eq!(Model::default().tab, Tab::Symbols);
    let (model, _) = run(idle(), [Action::Focus(Pane::CallStack)]);
    assert_eq!((model.focus, model.tab), (Pane::CallStack, Tab::CallStack));
    let (model, _) = run(model, [Action::Focus(Pane::Timeline)]);
    assert_eq!((model.focus, model.tab), (Pane::Timeline, Tab::CallStack));
    let (model, _) = run(model, [Action::Focus(Pane::Browser)]);
    assert_eq!((model.focus, model.tab), (Pane::Browser, Tab::Symbols));

    let (model, _) = run(
        idle(),
        [Action::Focus(Pane::CallStack), Action::EditFilter(true)],
    );
    assert_eq!((model.focus, model.tab), (Pane::Browser, Tab::Symbols));
}

#[test]
fn the_browser_has_the_focus_until_it_is_moved() {
    assert_eq!(Model::default().focus, Pane::Browser);
    let (model, commands) = run(idle(), [Action::Focus(Pane::Timeline)]);
    assert_eq!(model.focus, Pane::Timeline);
    assert!(commands.is_empty());
}

#[test]
fn typing_a_filter_takes_the_focus_and_losing_it_stops_the_typing() {
    let (model, _) = run(
        idle(),
        [Action::Focus(Pane::Timeline), Action::EditFilter(true)],
    );
    assert_eq!((model.focus, model.browser.editing), (Pane::Browser, true));

    let (model, _) = run(model, [Action::Focus(Pane::Timeline)]);
    assert_eq!(
        (model.focus, model.browser.editing),
        (Pane::Timeline, false)
    );
}

// ── The viewport ─────────────────────────────────────────────────────────────

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

#[test]
fn a_recording_follows_the_newest_time_and_a_freeze_shows_the_whole_capture() {
    let (_session, snapshot) = support::recording();
    let (model, _) = run(
        idle(),
        [
            Action::ToggleRecording,
            Action::RecordingStarted(snapshot.id()),
        ],
    );
    assert_eq!(
        model.viewport,
        Viewport::Follow {
            per_column: viewport::DEFAULT
        }
    );
    assert_eq!(frozen().viewport, Viewport::Fit);
}

#[test]
fn a_viewport_is_kept_on_the_grid_and_on_a_zoom_step() {
    let (model, commands) = run(
        frozen(),
        [Action::SetViewport(Viewport::At {
            start: ms(47),
            per_column: ms(9),
        })],
    );
    assert_eq!(
        model.viewport,
        Viewport::At {
            start: ms(40),
            per_column: ms(10)
        }
    );
    assert!(commands.is_empty());

    let (model, _) = run(
        model,
        [Action::SetViewport(Viewport::Follow { per_column: ms(3) })],
    );
    assert_eq!(model.viewport, Viewport::Follow { per_column: ms(2) });
}

#[test]
fn without_a_capture_there_is_no_viewport_to_set() {
    let (model, _) = run(idle(), [Action::SetViewport(Viewport::Fit)]);
    assert_eq!(model.viewport, Model::default().viewport);
    let (model, _) = run(
        idle(),
        [Action::SetViewport(Viewport::Follow { per_column: ms(1) })],
    );
    assert_eq!(model.viewport, Viewport::Fit, "unchanged");
}

#[test]
fn selecting_a_call_with_a_viewport_moves_there_only_if_the_call_is_taken() {
    let there = Viewport::At {
        start: ms(20),
        per_column: ms(1),
    };
    let (model, _) = run(
        frozen(),
        [Action::SelectCall {
            call: Some(call(0, 1)),
            viewport: Some(there),
        }],
    );
    assert_eq!((model.selected, model.viewport), (Some(call(0, 1)), there));

    let (refused, _) = run(
        frozen(),
        [Action::SelectCall {
            call: Some(call(0, 9)),
            viewport: Some(there),
        }],
    );
    assert_eq!(
        (refused.selected, refused.viewport),
        (None, Viewport::Fit),
        "no such call, so nowhere to go"
    );
}

#[test]
fn a_session_ending_keeps_the_capture_and_lets_a_waiting_quit_finish() {
    let (mut session, snapshot) = support::recording();
    let (model, _) = run(
        idle(),
        [
            Action::ToggleRecording,
            Action::RecordingStarted(snapshot.id()),
            Action::Quit,
        ],
    );
    assert_eq!(model.phase, Phase::Detaching);
    assert!(!model.finished());

    let frozen = session.freeze_drained();
    let (model, commands) = run(
        model,
        [Action::SessionEnded {
            message: "the target process (pid 4242) has exited".into(),
            capture: Some(frozen.clone()),
            why: app::Ended::Exited,
        }],
    );
    assert_eq!(commands, []);
    assert_eq!(
        (model.phase, model.target.is_none()),
        (Phase::Detached, true)
    );
    assert_eq!(model.capture, Some(frozen));
    assert!(model.finished());
    assert_eq!(
        model.notice.clone().map(|n| n.severity),
        Some(Severity::Error)
    );
}

// ── The symbol browser and the instrumented set ──────────────────────────────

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

/// The function at `address` in [`functions`].
fn at(address: u64) -> Function {
    Function {
        module: "demo".into(),
        offset: address,
    }
}

/// Idle, with the functions read.
fn browsing() -> Model {
    run(idle(), [Action::FunctionsLoaded(Ok(functions()))]).0
}

#[test]
fn attaching_reads_the_functions_and_selects_the_first() {
    let session = support::session();
    let (model, commands) = run(
        Model::default(),
        [
            Action::Attach(4242),
            Action::Attached(support::target(&session)),
        ],
    );
    assert_eq!(commands, [Command::Attach(4242), Command::LoadFunctions]);
    assert_eq!(model.functions, Functions::Loading);

    let list = functions();
    let (model, commands) = run(model, [Action::FunctionsLoaded(Ok(list.clone()))]);
    assert!(commands.is_empty());
    assert_eq!(model.functions, Functions::Loaded(list));
    // Sorted by name: render_frame, update_nodes, update_scene.
    assert_eq!(model.browser.selected, Some(0x10));
}

#[test]
fn a_failed_read_says_why_in_the_browser() {
    let (model, _) = run(idle(), [Action::FunctionsLoaded(Err("stripped".into()))]);
    assert_eq!(model.functions, Functions::Failed("stripped".into()));
    assert_eq!(model.browser.selected, None);
}

#[test]
fn a_read_landing_after_a_detach_is_ignored() {
    let (model, _) = run(
        idle(),
        [
            Action::Detach,
            Action::Detached,
            Action::FunctionsLoaded(Ok(functions())),
        ],
    );
    assert_eq!(model.functions, Functions::NotLoaded);
}

/// The answer a scan would give to `command`, which must be a filter's.
fn answer(command: &Command, complete: bool) -> Action {
    let Command::Filter {
        scan: ticket,
        functions,
        filter,
        within,
    } = command
    else {
        panic!("not a filter: {command:?}");
    };
    let on = |_: &[u32]| ControlFlow::Continue(());
    Action::Filtered {
        scan: *ticket,
        filter: Arc::clone(filter),
        shown: scan(functions, filter, within, on).expect("nothing stops the scan"),
        complete,
    }
}

/// Set the filter and let its scan answer, as the store would.
fn filtered(model: Model, filter: &str) -> Model {
    let (model, commands) = run(model, [Action::SetFilter(filter.into())]);
    let answers: Vec<Action> = commands.iter().map(|c| answer(c, true)).collect();
    run(model, answers).0
}

/// The names listed, in order.
fn listed(model: &Model) -> Vec<&str> {
    let functions = model.functions.loaded().expect("functions");
    let shown = &model.browser.shown;
    (0..shown.len(functions.len()))
        .filter_map(|row| shown.entry(row, functions.len()))
        .map(|entry| &*functions.entries()[entry].name)
        .collect()
}

#[test]
fn a_filter_asks_for_a_scan_and_lists_the_old_rows_until_it_answers() {
    let model = browsing();
    assert_eq!(model.browser.shown, Shown::All);
    assert!(!model.browser.pending());

    let (model, commands) = run(model, [Action::SetFilter("update".into())]);
    let expected = Command::Filter {
        scan: model.browser.scan,
        functions: model.functions.loaded().unwrap().clone(),
        filter: "update".into(),
        within: Shown::All,
    };
    assert_eq!(commands, [expected]);
    assert_eq!(&*model.browser.filter, "update", "the text is in at once");
    assert!(model.browser.pending());
    assert_eq!(listed(&model).len(), 3, "still everything");

    let (model, commands) = run(model, [answer(&commands[0], true)]);
    assert!(commands.is_empty());
    assert!(!model.browser.pending());
    assert_eq!(listed(&model), ["update_nodes", "update_scene"]);
}

#[test]
fn a_longer_filter_searches_only_what_the_last_one_showed() {
    let model = filtered(browsing(), "update");
    let shown = model.browser.shown.clone();

    let (narrowed, commands) = run(model.clone(), [Action::SetFilter("update_n".into())]);
    let [Command::Filter { within, .. }] = &commands[..] else {
        panic!("one scan: {commands:?}");
    };
    assert_eq!(within, &shown, "the last answer, by identity");
    let (narrowed, _) = run(narrowed, [answer(&commands[0], true)]);
    assert_eq!(listed(&narrowed), ["update_nodes"]);

    // A shorter or different filter can show what the last one hid.
    for wider in ["upd", "render"] {
        let (_, commands) = run(model.clone(), [Action::SetFilter(wider.into())]);
        let [Command::Filter { within, .. }] = &commands[..] else {
            panic!("one scan: {commands:?}");
        };
        assert_eq!(within, &Shown::All, "{wider}");
    }
}

#[test]
fn clearing_the_filter_lists_everything_without_a_scan() {
    let model = filtered(browsing(), "update");
    let (model, commands) = run(model, [Action::SetFilter("".into())]);
    assert!(commands.is_empty());
    assert_eq!(model.browser.shown, Shown::All);
    assert!(!model.browser.pending());
}

#[test]
fn the_first_matches_are_listed_and_the_filter_stays_pending_for_the_rest() {
    let (model, commands) = run(browsing(), [Action::SetFilter("update".into())]);
    let (model, _) = run(model, [answer(&commands[0], false)]);
    assert_eq!(listed(&model).len(), 2);
    assert!(model.browser.partial);
    assert!(model.browser.pending());

    // First matches are not everything the filter shows, so the next
    // filter cannot be searched for among them.
    let (_, next) = run(model.clone(), [Action::SetFilter("update_n".into())]);
    let [Command::Filter { within, .. }] = &next[..] else {
        panic!("one scan: {next:?}");
    };
    assert_eq!(within, &Shown::All);

    let (model, _) = run(model, [answer(&commands[0], true)]);
    assert!(!model.browser.pending());
    assert!(!model.browser.partial);
}

#[test]
fn an_answer_nobody_is_waiting_for_is_dropped() {
    // Overtaken by another keypress.
    let (model, first) = run(browsing(), [Action::SetFilter("r".into())]);
    let (model, _) = run(model, [Action::SetFilter("update".into())]);
    let (model, _) = run(model, [answer(&first[0], true)]);
    assert!(model.browser.pending(), "still waiting for `update`");
    assert_eq!(listed(&model).len(), 3);

    // Overtaken by a filter that needs no scan: one cleared, or one gone
    // back to what the list already shows.
    let shown = filtered(browsing(), "update");
    for back in ["", "update"] {
        let (model, commands) = run(shown.clone(), [Action::SetFilter("update_n".into())]);
        let (model, none) = run(model, [Action::SetFilter(back.into())]);
        assert!(none.is_empty(), "{back:?}");
        let (model, _) = run(model, [answer(&commands[0], true)]);
        assert!(!model.browser.pending(), "{back:?}");
        assert_eq!(&*model.browser.shown_for, back);
    }

    // About a list we no longer have.
    let (model, commands) = run(browsing(), [Action::SetFilter("update".into())]);
    let (model, _) = run(
        model,
        [Action::Detach, Action::Detached, answer(&commands[0], true)],
    );
    assert_eq!(model.browser.shown, Shown::All);
    assert_eq!(model.functions, Functions::NotLoaded);
}

#[test]
fn a_filter_kept_from_before_is_scanned_for_when_the_functions_arrive() {
    let (model, commands) = run(idle(), [Action::SetFilter("update".into())]);
    assert!(commands.is_empty(), "nothing to scan yet");
    assert!(!model.browser.pending());

    let (model, commands) = run(model, [Action::FunctionsLoaded(Ok(functions()))]);
    assert!(model.browser.pending());
    let (model, _) = run(model, [answer(&commands[0], true)]);
    assert_eq!(listed(&model), ["update_nodes", "update_scene"]);
    assert_eq!(model.browser.selected, Some(0x30), "the first one listed");
}

#[test]
fn the_filter_keeps_a_visible_selection_and_moves_a_hidden_one() {
    let (model, _) = run(
        browsing(),
        [Action::SelectFunction {
            address: 0x20,
            extend: false,
        }],
    );
    let model = filtered(model, "update");
    assert_eq!(model.browser.selected, Some(0x20), "still shown, so kept");

    let model = filtered(model, "NODES");
    assert_eq!(model.browser.selected, Some(0x30), "case is ignored");

    let model = filtered(model, "nothing");
    assert_eq!(model.browser.selected, None);
    assert_eq!(&*model.browser.filter, "nothing");
}

#[test]
fn first_matches_do_not_move_a_selection_the_filter_shows() {
    let (model, _) = run(
        browsing(),
        [Action::SelectFunction {
            address: 0x20,
            extend: false,
        }],
    );
    let (model, commands) = run(model, [Action::SetFilter("update".into())]);
    assert_eq!(commands.len(), 1);
    // Only update_nodes so far; update_scene, the selection, is to come.
    let first = Action::Filtered {
        scan: model.browser.scan,
        filter: "update".into(),
        shown: Shown::from(vec![1]),
        complete: false,
    };
    let (model, _) = run(model, [first]);
    assert_eq!(model.browser.selected, Some(0x20));
}

#[test]
fn editing_the_filter_is_a_flag_in_the_model() {
    let (model, _) = run(browsing(), [Action::EditFilter(true)]);
    assert!(model.browser.editing);
    let (model, _) = run(model, [Action::EditFilter(false)]);
    assert!(!model.browser.editing);
}

#[test]
fn instrumenting_is_pending_until_the_target_answers() {
    let (model, commands) = run(browsing(), [Action::Instrument(0x20)]);
    assert_eq!(commands, [Command::Instrument(vec![at(0x20)])]);
    assert_eq!(model.instrumented.get(&at(0x20)), Some(&Probe::Adding));

    // Asking again while it is on its way in does not ask twice.
    let (model, commands) = run(model, [Action::Instrument(0x20)]);
    assert!(commands.is_empty());

    let (model, _) = run(
        model,
        [Action::Instrumented {
            function: at(0x20),
            placed: Placed::On {
                probe: ProbeId(3),
                address: 0x20,
            },
        }],
    );
    assert_eq!(
        model.instrumented.get(&at(0x20)),
        Some(&Probe::On(ProbeId(3)))
    );

    let (model, commands) = run(model, [Action::Uninstrument(0x20)]);
    assert_eq!(
        commands,
        [Command::Uninstrument(vec![(at(0x20), ProbeId(3))])]
    );
    assert_eq!(
        model.instrumented.get(&at(0x20)),
        Some(&Probe::Removing(ProbeId(3)))
    );

    let (model, _) = run(model, [Action::Uninstrumented { function: at(0x20) }]);
    assert!(model.instrumented.is_empty());
}

#[test]
fn an_address_no_list_shows_is_refused() {
    let (model, commands) = run(browsing(), [Action::Instrument(0x99)]);
    assert!(commands.is_empty());
    assert!(model.instrumented.is_empty());
    assert_eq!(
        model.notice.clone().map(|n| n.severity),
        Some(Severity::Warning)
    );
}

#[test]
fn a_probe_waiting_for_its_module_is_in_the_set_and_comes_out() {
    let (model, _) = run(
        browsing(),
        [
            Action::Instrument(0x20),
            Action::Instrumented {
                function: at(0x20),
                placed: Placed::Waiting(ProbeId(4)),
            },
        ],
    );
    assert_eq!(
        model.instrumented.get(&at(0x20)),
        Some(&Probe::Waiting(ProbeId(4)))
    );

    let (model, commands) = run(model, [Action::Uninstrument(0x20)]);
    assert_eq!(
        commands,
        [Command::Uninstrument(vec![(at(0x20), ProbeId(4))])]
    );
    assert_eq!(
        model.instrumented.get(&at(0x20)),
        Some(&Probe::Removing(ProbeId(4)))
    );
}

#[test]
fn a_frame_of_the_call_stack_is_instrumented_by_its_function() {
    let main = Function {
        module: "fake".into(),
        offset: 0x300,
    };
    let frame = app::callstack::Frame {
        name: "main".into(),
        address: Some(BASE + 0x300),
        function: Some(main.clone()),
    };
    let model = Model::new(ModelInner {
        call_stack: Some(app::CallStack {
            function: "c".into(),
            ways: [app::callstack::Way {
                calls: 1,
                this_call: true,
                frames: Some([frame].into()),
            }]
            .into(),
            selected: None,
            anchor: None,
        }),
        ..ModelInner::clone(&idle())
    });
    let (_, commands) = run(model, [Action::Instrument(BASE + 0x300)]);
    assert_eq!(commands, [Command::Instrument(vec![main])]);
}

#[test]
fn the_set_serialises_by_module_and_offset() {
    let (model, _) = run(
        browsing(),
        [
            Action::Instrument(0x20),
            Action::Instrumented {
                function: at(0x20),
                placed: Placed::On {
                    probe: ProbeId(3),
                    address: 0x20,
                },
            },
        ],
    );
    let json = serde_json::to_value(&model).expect("serialise");
    assert_eq!(
        json["instrumented"],
        serde_json::json!({ "demo+0x20": { "On": 3 } })
    );
}

#[test]
fn a_failed_probe_says_why_and_leaves_the_set_as_it_was() {
    let (model, _) = run(
        browsing(),
        [
            Action::Instrument(0x20),
            Action::InstrumentFailed {
                function: at(0x20),
                message: "no".into(),
            },
        ],
    );
    assert!(model.instrumented.is_empty());
    assert_eq!(
        model.notice.clone().map(|n| n.severity),
        Some(Severity::Error)
    );

    let (model, _) = run(
        browsing(),
        [
            Action::Instrument(0x20),
            Action::Instrumented {
                function: at(0x20),
                placed: Placed::On {
                    probe: ProbeId(1),
                    address: 0x20,
                },
            },
            Action::Uninstrument(0x20),
            Action::UninstrumentFailed {
                function: at(0x20),
                probe: ProbeId(1),
                message: "no".into(),
            },
        ],
    );
    assert_eq!(
        model.instrumented.get(&at(0x20)),
        Some(&Probe::On(ProbeId(1)))
    );
}

#[test]
fn uninstrumenting_what_is_not_on_asks_for_nothing() {
    let (_, commands) = run(browsing(), [Action::Uninstrument(0x20)]);
    assert!(commands.is_empty());
}

#[test]
fn instrumenting_needs_a_target() {
    let (model, commands) = run(Model::default(), [Action::Instrument(0x20)]);
    assert!(commands.is_empty());
    assert!(model.instrumented.is_empty());
    assert_eq!(
        model.notice.clone().map(|n| n.severity),
        Some(Severity::Warning)
    );
}

#[test]
fn instrumenting_while_recording_is_allowed() {
    let (_session, snapshot) = support::recording();
    let (_, commands) = run(
        browsing(),
        [
            Action::ToggleRecording,
            Action::RecordingStarted(snapshot.id()),
            Action::Instrument(0x20),
        ],
    );
    assert_eq!(
        commands,
        [
            Command::Start,
            Command::Poll,
            Command::Instrument(vec![at(0x20)])
        ]
    );
}

#[test]
fn losing_the_target_forgets_its_functions_and_probes_but_not_the_filter() {
    let (model, _) = run(
        browsing(),
        [
            Action::SetFilter("update".into()),
            Action::Instrument(0x20),
            Action::Instrumented {
                function: at(0x20),
                placed: Placed::On {
                    probe: ProbeId(1),
                    address: 0x20,
                },
            },
            Action::SessionEnded {
                message: "gone".into(),
                capture: None,
                why: app::Ended::Exited,
            },
        ],
    );
    assert_eq!(model.functions, Functions::NotLoaded);
    assert!(model.instrumented.is_empty());
    assert_eq!(model.browser.selected, None);
    assert_eq!(&*model.browser.filter, "update");
    assert_eq!(model.browser.shown, Shown::All);
    assert!(!model.browser.pending(), "nothing is being scanned");
}

#[test]
fn extending_the_selection_anchors_a_range_where_it_was() {
    let select = |address, extend| Action::SelectFunction { address, extend };
    let (model, _) = run(browsing(), [select(0x10, false), select(0x30, true)]);
    assert_eq!(model.browser.anchor, Some(0x10));
    assert_eq!(model.browser.selected, Some(0x30));

    // Extending again keeps where the range began.
    let (model, _) = run(model, [select(0x20, true)]);
    assert_eq!(model.browser.anchor, Some(0x10));

    // A move that does not extend drops the range.
    let (dropped, _) = run(model.clone(), [select(0x30, false)]);
    assert_eq!(dropped.browser.anchor, None);

    // So does a new filter, which changes the rows the range is taken from.
    let (filtered, _) = run(model.clone(), [Action::SetFilter("update".into())]);
    assert_eq!(filtered.browser.anchor, None);

    // And so does losing the target.
    let (gone, _) = run(model, [Action::Detach, Action::Detached]);
    assert_eq!(gone.browser.anchor, None);
}

#[test]
fn a_batch_is_one_command_for_what_is_not_already_on_its_way() {
    let (model, _) = run(browsing(), [Action::Instrument(0x20)]);
    let (model, commands) = run(
        model,
        [Action::InstrumentAll([0x10, 0x20, 0x30, 0x10].into())],
    );
    assert_eq!(
        commands,
        [Command::Instrument(vec![at(0x10), at(0x30)])],
        "0x20 is on its way in, and 0x10 is named twice"
    );
    for address in [0x10, 0x20, 0x30] {
        assert_eq!(
            model.instrumented.get(&at(address)),
            Some(&Probe::Adding),
            "{address:#x}"
        );
    }

    // One of the batch fails: only it is rolled back.
    let (model, _) = run(
        model,
        [
            Action::Instrumented {
                function: at(0x10),
                placed: Placed::On {
                    probe: ProbeId(1),
                    address: 0x10,
                },
            },
            Action::InstrumentFailed {
                function: at(0x30),
                message: "no".into(),
            },
            Action::Instrumented {
                function: at(0x20),
                placed: Placed::On {
                    probe: ProbeId(2),
                    address: 0x20,
                },
            },
        ],
    );
    assert_eq!(
        model.instrumented.get(&at(0x10)),
        Some(&Probe::On(ProbeId(1)))
    );
    assert_eq!(model.instrumented.get(&at(0x30)), None);
    assert_eq!(
        model.notice.as_ref().map(|n| n.severity),
        Some(Severity::Error)
    );

    let (model, commands) = run(model, [Action::UninstrumentAll([0x10, 0x20, 0x30].into())]);
    assert_eq!(
        commands,
        [Command::Uninstrument(vec![
            (at(0x10), ProbeId(1)),
            (at(0x20), ProbeId(2))
        ])],
        "0x30 is not instrumented"
    );
    assert_eq!(
        model.instrumented.get(&at(0x10)),
        Some(&Probe::Removing(ProbeId(1)))
    );
    assert_eq!(
        model.instrumented.get(&at(0x20)),
        Some(&Probe::Removing(ProbeId(2)))
    );
}

#[test]
fn a_batch_with_nothing_to_change_asks_for_nothing() {
    let (_, commands) = run(browsing(), [Action::InstrumentAll([].into())]);
    assert!(commands.is_empty());
    let (_, commands) = run(browsing(), [Action::UninstrumentAll([0x10, 0x20].into())]);
    assert!(commands.is_empty());
    let (model, commands) = run(Model::default(), [Action::InstrumentAll([0x10].into())]);
    assert!(commands.is_empty());
    assert_eq!(
        model.notice.clone().map(|n| n.severity),
        Some(Severity::Warning)
    );
}

// ── Listing only the instrumented set ────────────────────────────────────────

/// `browsing`, with these functions instrumented and on the target.
fn instrumented(addresses: &[u64]) -> Model {
    let (model, _) = run(browsing(), [Action::InstrumentAll(addresses.into())]);
    let landed = addresses.iter().map(|&address| Action::Instrumented {
        function: at(address),
        placed: Placed::On {
            probe: ProbeId(address as u32),
            address,
        },
    });
    run(model, landed).0
}

/// Turn listing only the instrumented set on or off.
fn only_instrumented(model: Model, on: bool) -> (Model, Vec<Command>) {
    run(model, [Action::FilterInstrumented(on)])
}

#[test]
fn only_the_instrumented_set_is_listed_at_once() {
    let (model, commands) = only_instrumented(instrumented(&[0x20, 0x10]), true);
    assert_eq!(commands, [], "no scan");
    assert!(model.browser.only_instrumented);
    assert!(!model.browser.pending());
    assert_eq!(listed(&model), ["render_frame", "update_scene"]);

    let (model, commands) = only_instrumented(model, false);
    assert_eq!(commands, []);
    assert!(!model.browser.pending());
    assert_eq!(listed(&model).len(), 3);
}

#[test]
fn nothing_instrumented_lists_nothing() {
    let (model, _) = only_instrumented(browsing(), true);
    assert_eq!(listed(&model), [] as [&str; 0]);
    assert_eq!(model.browser.selected, None);
}

#[test]
fn it_combines_with_the_text_filter_either_way_round() {
    let (model, _) = only_instrumented(instrumented(&[0x10, 0x20]), true);
    let (model, commands) = run(model, [Action::SetFilter("update".into())]);
    assert_eq!(commands, [], "still no scan");
    assert_eq!(listed(&model), ["update_scene"]);
    assert_eq!(model.browser.selected, Some(0x20));

    let model = filtered(instrumented(&[0x10, 0x20]), "update");
    let (model, commands) = only_instrumented(model, true);
    assert_eq!(commands, []);
    assert_eq!(listed(&model), ["update_scene"]);
}

#[test]
fn turning_it_off_scans_the_whole_list_for_the_text() {
    let model = filtered(instrumented(&[0x20]), "update");
    let (model, _) = only_instrumented(model, true);
    let (model, commands) = only_instrumented(model, false);
    let [Command::Filter { filter, within, .. }] = commands.as_slice() else {
        panic!("one scan: {commands:?}");
    };
    assert_eq!(&**filter, "update");
    assert_eq!(*within, Shown::All, "the instrumented rows hold too few");
    assert!(model.browser.pending());
    assert_eq!(listed(&model), ["update_scene"], "until the scan answers");

    let (model, _) = run(model, [answer(&commands[0], true)]);
    assert_eq!(listed(&model), ["update_nodes", "update_scene"]);
}

#[test]
fn a_scan_overtaken_by_it_is_dropped() {
    let (model, commands) = run(instrumented(&[0x20]), [Action::SetFilter("update".into())]);
    let (model, _) = only_instrumented(model, true);
    let (model, _) = run(model, [answer(&commands[0], true)]);
    assert_eq!(listed(&model), ["update_scene"]);
}

#[test]
fn the_list_follows_the_instrumented_set() {
    let (model, _) = only_instrumented(instrumented(&[0x10]), true);
    let (model, _) = run(model, [Action::Instrument(0x30)]);
    assert_eq!(
        listed(&model),
        ["render_frame", "update_nodes"],
        "listed as it is asked for"
    );

    let (model, _) = run(
        model,
        [Action::InstrumentFailed {
            function: at(0x30),
            message: "no".into(),
        }],
    );
    assert_eq!(listed(&model), ["render_frame"]);
}

#[test]
fn an_uninstrumented_function_leaves_and_the_selection_takes_the_next_row() {
    let (model, _) = only_instrumented(instrumented(&[0x10, 0x20, 0x30]), true);
    let (model, _) = run(
        model,
        [Action::SelectFunction {
            address: 0x30,
            extend: false,
        }],
    );

    let (model, _) = run(model, [Action::Uninstrument(0x30)]);
    assert_eq!(listed(&model).len(), 3, "listed while it is on its way out");
    assert_eq!(model.browser.selected, Some(0x30));

    let (model, _) = run(model, [Action::Uninstrumented { function: at(0x30) }]);
    assert_eq!(listed(&model), ["render_frame", "update_scene"]);
    assert_eq!(
        model.browser.selected,
        Some(0x20),
        "update_scene took update_nodes' row"
    );

    let (model, _) = run(
        model,
        [
            Action::Uninstrument(0x20),
            Action::Uninstrumented { function: at(0x20) },
        ],
    );
    assert_eq!(
        model.browser.selected,
        Some(0x10),
        "from the last row, the one above"
    );

    let (model, _) = run(
        model,
        [
            Action::Uninstrument(0x10),
            Action::Uninstrumented { function: at(0x10) },
        ],
    );
    assert_eq!(model.browser.selected, None);
}

#[test]
fn a_range_whose_anchor_leaves_is_dropped() {
    let (model, _) = only_instrumented(instrumented(&[0x10, 0x20, 0x30]), true);
    let (model, _) = run(
        model,
        [
            Action::SelectFunction {
                address: 0x10,
                extend: false,
            },
            Action::SelectFunction {
                address: 0x30,
                extend: true,
            },
        ],
    );
    assert_eq!(model.browser.anchor, Some(0x10));
    let (model, _) = run(
        model,
        [
            Action::Uninstrument(0x10),
            Action::Uninstrumented { function: at(0x10) },
        ],
    );
    assert_eq!(model.browser.anchor, None);
    assert_eq!(model.browser.selected, Some(0x30));
}

#[test]
fn listing_only_the_instrumented_set_outlives_the_target() {
    let (model, _) = only_instrumented(instrumented(&[0x10]), true);
    let (model, _) = run(model, [Action::Detach, Action::Detached]);
    assert!(model.browser.only_instrumented);
    assert!(!model.browser.pending());

    let session = support::session();
    let (model, commands) = run(
        model,
        [
            Action::Attach(session.pid()),
            Action::Attached(support::target(&session)),
            Action::FunctionsLoaded(Ok(functions())),
        ],
    );
    for command in &commands {
        assert!(
            !matches!(command, Command::Filter { .. }),
            "no filter: {command:?}"
        );
    }
    assert!(!model.browser.pending());
    assert_eq!(listed(&model), [] as [&str; 0], "the probes went with it");
}

// ── The launch config, and choosing functions with no process ────────────────

fn launch(program: &str) -> Action {
    Action::SetLaunch(app::launch::spec(
        program,
        &["--calls", "10"],
        None,
        &[] as &[&str],
    ))
}

/// Detached, with `/bin/demo` set to launch and its functions read.
fn choosing() -> Model {
    let (model, _) = run(
        Model::default(),
        [
            launch("/bin/demo"),
            Action::ProgramRead {
                program: "/bin/demo".into(),
                result: Ok(functions()),
            },
        ],
    );
    assert!(model.functions.loaded().is_some());
    model
}

#[test]
fn a_new_program_to_launch_is_read_from_disk() {
    let (model, commands) = run(Model::default(), [launch("/bin/demo")]);
    assert_eq!(commands, [Command::ReadProgram("/bin/demo".into())]);
    assert_eq!(model.functions, Functions::Loading);
    assert_eq!(&*model.launch.program, "/bin/demo");
    assert_eq!(model.launch.args.len(), 2);

    // The same program again, with other arguments, reads nothing.
    let (model, commands) = run(choosing(), [launch("/bin/demo")]);
    assert!(commands.is_empty());
    assert!(model.functions.loaded().is_some());
}

#[test]
fn a_read_of_a_program_no_longer_set_is_dropped() {
    let (model, _) = run(
        Model::default(),
        [
            launch("/bin/old"),
            launch("/bin/new"),
            Action::ProgramRead {
                program: "/bin/old".into(),
                result: Ok(functions()),
            },
        ],
    );
    assert_eq!(
        model.functions,
        Functions::Loading,
        "still reading /bin/new"
    );
}

#[test]
fn a_bad_launch_config_says_why_and_changes_nothing() {
    let bad = Action::SetLaunch(app::launch::spec(
        "/bin/demo",
        &[] as &[&str],
        None,
        &["NOEQUALS"],
    ));
    let (model, commands) = run(Model::default(), [bad]);
    assert!(commands.is_empty());
    assert_eq!(model.launch, acquisition::LaunchSpec::default());
    assert_eq!(
        model.notice.clone().map(|n| n.severity),
        Some(Severity::Warning)
    );
}

#[test]
fn the_launch_config_is_not_changed_under_an_attached_process() {
    let (model, commands) = run(browsing(), [launch("/bin/demo")]);
    assert!(commands.is_empty());
    assert!(model.launch.program.is_empty());
    assert_eq!(
        model.notice.clone().map(|n| n.severity),
        Some(Severity::Warning)
    );
}

#[test]
fn with_no_process_a_function_is_chosen_and_comes_out_at_once() {
    let (model, commands) = run(choosing(), [Action::InstrumentAll([0x10, 0x20].into())]);
    assert!(commands.is_empty(), "there is no process to put a probe on");
    assert_eq!(model.instrumented.get(&at(0x10)), Some(&Probe::Chosen));
    assert_eq!(model.instrumented.get(&at(0x20)), Some(&Probe::Chosen));
    assert!(model.notice.is_none());

    let (model, commands) = run(model, [Action::Uninstrument(0x10)]);
    assert!(commands.is_empty());
    assert_eq!(model.instrumented.get(&at(0x10)), None);
    assert_eq!(model.instrumented.size(), 1);
}

#[test]
fn a_new_program_empties_the_set_chosen_in_the_last() {
    let (model, _) = run(choosing(), [Action::Instrument(0x10), launch("/bin/other")]);
    assert!(model.instrumented.is_empty());
}

#[test]
fn attaching_drops_functions_chosen_for_the_program_to_launch() {
    let (model, _) = run(choosing(), [Action::Instrument(0x10), Action::Attach(4242)]);
    assert!(model.instrumented.is_empty());
}

// ── Launching a program, running it to its exit, and killing it ──────────────

/// What a launch reports: a launched target, a capture recording, and where
/// each function went.
fn launched(placed: &[(Function, Result<Placed, &str>)]) -> Action {
    let mut session = support::session();
    let capture = session.start_capture().expect("start capture");
    Action::Launched(app::Launched {
        target: app::Target {
            pid: 777,
            backend: session.backend_info().clone(),
            kind: app::TargetKind::Launched,
        },
        capture,
        placed: placed
            .iter()
            .map(|(f, r)| (f.clone(), r.map_err(Arc::from)))
            .collect(),
    })
}

fn on(probe: u32) -> Result<Placed, &'static str> {
    Ok(Placed::On {
        probe: ProbeId(probe),
        address: 0x1_0000_0000 + u64::from(probe),
    })
}

/// `choosing`, with 0x10 chosen, launched and running.
fn running() -> Model {
    let (model, commands) = run(
        choosing(),
        [
            Action::Instrument(0x10),
            Action::Launch,
            launched(&[(at(0x10), on(1))]),
        ],
    );
    assert_eq!(commands.last(), Some(&Command::Poll));
    assert!(model.phase.is_recording());
    model
}

#[test]
fn launching_places_the_chosen_set_and_records_from_the_start() {
    let (model, commands) = run(choosing(), [Action::Instrument(0x10), Action::Launch]);
    assert_eq!(
        commands,
        [Command::Launch {
            spec: model.launch.clone(),
            functions: vec![at(0x10)],
        }]
    );
    assert_eq!(model.phase, Phase::Launching);
    assert_eq!(model.instrumented.get(&at(0x10)), Some(&Probe::Adding));

    let (model, commands) = run(model, [launched(&[(at(0x10), on(1))])]);
    assert_eq!(commands, [Command::Poll]);
    assert!(model.phase.is_recording());
    assert!(model.launched());
    assert_eq!(
        model.instrumented.get(&at(0x10)),
        Some(&Probe::On(ProbeId(1)))
    );
}

#[test]
fn space_with_a_program_and_no_process_runs_it() {
    let (model, commands) = run(
        choosing(),
        [Action::Instrument(0x10), Action::ToggleRecording],
    );
    assert_eq!(
        commands,
        [Command::Launch {
            spec: model.launch.clone(),
            functions: vec![at(0x10)],
        }]
    );
    assert_eq!(model.phase, Phase::Launching);
}

#[test]
fn a_launch_says_which_functions_could_not_be_placed_and_places_the_rest() {
    let (model, _) = run(
        choosing(),
        [
            Action::InstrumentAll([0x10, 0x20, 0x30].into()),
            Action::Launch,
            launched(&[
                (at(0x10), on(1)),
                (at(0x20), Ok(Placed::Waiting(ProbeId(2)))),
                (at(0x30), Err("no such module")),
            ]),
        ],
    );
    assert_eq!(
        model.instrumented.get(&at(0x10)),
        Some(&Probe::On(ProbeId(1)))
    );
    assert_eq!(
        model.instrumented.get(&at(0x20)),
        Some(&Probe::Waiting(ProbeId(2)))
    );
    assert_eq!(model.instrumented.get(&at(0x30)), None);
    let notice = model.notice.clone().expect("says why");
    assert_eq!(notice.severity, Severity::Warning);
    assert!(
        notice.message.contains("no such module"),
        "{}",
        notice.message
    );
}

#[test]
fn a_launch_needs_a_program_and_nothing_attached() {
    let (model, commands) = run(Model::default(), [Action::Launch]);
    assert!(commands.is_empty());
    assert_eq!(
        model.notice.clone().map(|n| n.severity),
        Some(Severity::Warning)
    );

    let (model, commands) = run(browsing(), [Action::Launch]);
    assert!(commands.is_empty());
    assert_eq!(model.phase, Phase::Idle);
}

#[test]
fn a_launch_that_fails_says_why_and_keeps_the_set_chosen() {
    let (model, _) = run(
        choosing(),
        [
            Action::Instrument(0x10),
            Action::Launch,
            Action::AcquisitionFailed {
                op: Op::Launch,
                message: "no such file".into(),
            },
        ],
    );
    assert_eq!(model.phase, Phase::Detached);
    assert_eq!(model.instrumented.get(&at(0x10)), Some(&Probe::Chosen));
    assert_eq!(
        model.notice.clone().map(|n| n.severity),
        Some(Severity::Error)
    );
}

#[test]
fn a_launched_program_that_exits_leaves_its_capture_and_its_set_and_no_error() {
    let frozen = support::session().freeze_drained();
    let (model, commands) = run(
        running(),
        [Action::SessionEnded {
            message: "the target process (pid 777) has exited".into(),
            capture: Some(frozen.clone()),
            why: app::Ended::Exited,
        }],
    );
    assert!(commands.is_empty());
    assert_eq!(model.phase, Phase::Exited { pid: 777 });
    assert_eq!(model.notice, None, "a run ending is no error");
    assert_eq!(model.target, None);
    assert_eq!(model.capture, Some(frozen));
    assert_eq!(model.instrumented.get(&at(0x10)), Some(&Probe::Chosen));
    assert!(
        model.functions.loaded().is_some(),
        "to choose for the next run"
    );
}

#[test]
fn a_launched_program_that_stops_answering_is_an_error() {
    let (model, _) = run(
        running(),
        [Action::SessionEnded {
            message: "stopped answering".into(),
            capture: None,
            why: app::Ended::Unresponsive,
        }],
    );
    assert_eq!(model.phase, Phase::Detached);
    assert_eq!(
        model.notice.clone().map(|n| n.severity),
        Some(Severity::Error)
    );
    assert_eq!(model.instrumented.get(&at(0x10)), Some(&Probe::Chosen));
}

#[test]
fn an_exited_program_runs_again_with_the_same_set() {
    let (model, _) = run(running(), [Action::Kill, Action::Killed(None)]);
    assert_eq!(model.phase, Phase::Exited { pid: 777 });

    // `space`, as `Launch` does.
    for again in [Action::ToggleRecording, Action::Launch] {
        let (model, commands) = run(model.clone(), [again]);
        assert_eq!(
            commands,
            [Command::Launch {
                spec: model.launch.clone(),
                functions: vec![at(0x10)],
            }]
        );
        assert_eq!(model.phase, Phase::Launching);
    }
}

#[test]
fn a_launched_program_is_killed_with_what_it_recorded_kept() {
    let (model, commands) = run(running(), [Action::Kill]);
    assert_eq!(commands, [Command::Kill]);
    assert_eq!(model.phase, Phase::Killing);

    let frozen = support::session().freeze_drained();
    let (model, _) = run(model, [Action::Killed(Some(frozen.clone()))]);
    assert_eq!(model.phase, Phase::Exited { pid: 777 });
    assert_eq!(model.capture, Some(frozen));
}

#[test]
fn an_attached_process_is_not_flambes_to_kill() {
    let (model, commands) = run(browsing(), [Action::Kill]);
    assert!(commands.is_empty());
    assert_eq!(model.phase, Phase::Idle);
    assert_eq!(
        model.notice.clone().map(|n| n.severity),
        Some(Severity::Warning)
    );
}

#[test]
fn detaching_or_quitting_kills_a_launched_program() {
    let (model, commands) = run(running(), [Action::Detach]);
    assert_eq!(commands, [Command::Kill]);
    assert_eq!(model.phase, Phase::Killing);

    let (model, commands) = run(running(), [Action::Quit]);
    assert_eq!(commands, [Command::Kill]);
    let (model, _) = run(model, [Action::Killed(None)]);
    assert!(model.finished());
}

#[test]
fn a_quit_while_launching_kills_the_program_once_it_is_up() {
    let (model, _) = run(choosing(), [Action::Launch, Action::Quit]);
    assert_eq!(model.phase, Phase::Launching);
    assert!(!model.finished());
    let (model, commands) = run(model, [launched(&[])]);
    assert_eq!(commands, [Command::Kill]);
    assert_eq!(model.phase, Phase::Killing);
}

#[test]
fn a_waiting_probe_placed_as_its_library_loads_is_on() {
    let (model, _) = run(
        choosing(),
        [
            Action::InstrumentAll([0x10, 0x20].into()),
            Action::Launch,
            launched(&[
                (at(0x10), Ok(Placed::Waiting(ProbeId(1)))),
                (at(0x20), Ok(Placed::Waiting(ProbeId(2)))),
            ]),
            Action::ProbesPlaced([(ProbeId(2), 0x1_0000_2000)].into()),
        ],
    );
    assert_eq!(
        model.instrumented.get(&at(0x10)),
        Some(&Probe::Waiting(ProbeId(1)))
    );
    assert_eq!(
        model.instrumented.get(&at(0x20)),
        Some(&Probe::On(ProbeId(2)))
    );
}

// ── The launch panel ─────────────────────────────────────────────────────────

use app::launch::LaunchField;

#[test]
fn editing_a_field_starts_from_its_text_and_brings_the_panel_forward() {
    let (model, _) = run(choosing(), [Action::EditLaunch(LaunchField::Args)]);
    assert_eq!(model.launch_panel.field, LaunchField::Args);
    assert_eq!(model.launch_panel.draft.as_deref(), Some("--calls 10"));
    assert_eq!((model.focus, model.tab), (Pane::Launch, Tab::Launch));
}

#[test]
fn a_kept_edit_sets_the_field_and_a_dropped_one_does_not() {
    let (model, commands) = run(
        choosing(),
        [
            Action::EditLaunch(LaunchField::Args),
            Action::SetLaunchDraft("'two words' -v".into()),
            Action::FinishLaunchEdit { keep: true },
        ],
    );
    assert!(commands.is_empty(), "the same program is not read again");
    let args: Vec<&str> = model.launch.args.iter().map(|a| &**a).collect();
    assert_eq!(args, ["two words", "-v"]);
    assert_eq!(model.launch_panel.draft, None);

    let (model, _) = run(
        model,
        [
            Action::EditLaunch(LaunchField::Cwd),
            Action::SetLaunchDraft("/tmp".into()),
            Action::FinishLaunchEdit { keep: false },
        ],
    );
    assert_eq!(model.launch.cwd, None);
    assert_eq!(model.launch_panel.draft, None);
}

#[test]
fn a_new_program_typed_in_is_read_from_disk() {
    let (model, commands) = run(
        choosing(),
        [
            Action::EditLaunch(LaunchField::Program),
            Action::SetLaunchDraft("/bin/other".into()),
            Action::FinishLaunchEdit { keep: true },
        ],
    );
    assert_eq!(commands, [Command::ReadProgram("/bin/other".into())]);
    assert_eq!(&*model.launch.program, "/bin/other");
}

#[test]
fn text_no_field_can_take_stays_to_be_put_right() {
    let (model, _) = run(
        choosing(),
        [
            Action::EditLaunch(LaunchField::Env),
            Action::SetLaunchDraft("NOEQUALS".into()),
            Action::FinishLaunchEdit { keep: true },
        ],
    );
    assert_eq!(model.launch_panel.draft.as_deref(), Some("NOEQUALS"));
    assert!(model.launch.env.is_empty());
    assert_eq!(
        model.notice.clone().map(|n| n.severity),
        Some(Severity::Warning)
    );
}

#[test]
fn leaving_the_panel_drops_what_was_being_typed() {
    let (model, _) = run(
        choosing(),
        [
            Action::EditLaunch(LaunchField::Args),
            Action::Focus(Pane::Browser),
        ],
    );
    assert_eq!(model.launch_panel.draft, None);
}

#[test]
fn the_launch_config_is_not_edited_under_an_attached_process() {
    let (model, _) = run(browsing(), [Action::EditLaunch(LaunchField::Args)]);
    assert_eq!(model.launch_panel.draft, None);
    assert_eq!(
        model.notice.clone().map(|n| n.severity),
        Some(Severity::Warning)
    );
}

#[test]
fn copy_asks_for_the_clipboard_and_says_what_went_on_it() {
    let (model, commands) = run(Model::default(), [Action::Copy("".into())]);
    assert!(commands.is_empty(), "nothing to copy");
    assert_eq!(model, Model::default());

    let (_, commands) = run(Model::default(), [Action::Copy("/bin/ls".into())]);
    assert_eq!(commands, [Command::Copy("/bin/ls".into())]);

    let (model, _) = run(Model::default(), [Action::Copied(Ok("/bin/ls".into()))]);
    let notice = model.notice.clone().expect("a notice");
    assert_eq!(notice.severity, Severity::Info);
    assert_eq!(&*notice.message, "Copied /bin/ls");

    let long = "é".repeat(100);
    let (model, _) = run(Model::default(), [Action::Copied(Ok(long.into()))]);
    let message = model.notice.clone().expect("a notice").message;
    assert_eq!(
        &*message,
        format!("Copied {}…", "é".repeat(60)),
        "cut short"
    );

    let (model, _) = run(
        Model::default(),
        [Action::Copied(Err("pbcopy did not start".into()))],
    );
    let notice = model.notice.clone().expect("a notice");
    assert_eq!(notice.severity, Severity::Error);
    assert_eq!(&*notice.message, "Could not copy: pbcopy did not start");
}

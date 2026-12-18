//! The session's ingest path, driven by a scripted backend.
//!
//! Address resolution, interning, placeholder frames, the probe-to-function
//! mapping and the drop accounting, all checked against
//! [`support::fake_backend`] rather than a live process — the demonstration
//! that the `Backend` boundary is real.

use std::time::Duration;

use flambe_acquisition as acquisition;
use flambe_core as core;

use acquisition::Session;
use acquisition::backend::{Backend, FunctionSpec};
use core::backend::ProbeId;
use core::{Capture, EventKind, ProbeCost, ThreadId, Window, capture::function_stats};

mod support;

use support::fake_backend::{
    BASE, FakeBackend, PID, Scripted, UNMAPPED, launched_with, session_with,
};

#[test]
fn instrumentation_events_become_a_capture_with_real_statistics() {
    let mut session = session_with(
        vec![
            Scripted::Enter(0, 259, 1_000),
            Scripted::Enter(0, 7171, 1_500),
            Scripted::Exit(0, 259, 3_000),
            Scripted::Exit(0, 7171, 5_500),
        ],
        0,
    );
    let probe = session
        .instrument(&FunctionSpec::Address(BASE + 0x1000))
        .expect("instrument");
    assert_eq!(probe.probe, ProbeId(0));

    session.start_capture().expect("start");
    let capture = session.freeze().expect("freeze");

    let counts = capture.counts();
    assert_eq!(counts.function_enters, 2);
    assert_eq!(counts.function_exits, 2);
    assert_eq!(capture.threads().count(), 2);

    let stats = function_stats(&capture, &Window::all());
    assert_eq!(stats.size(), 1);
    let (_, s) = stats.iter().next().unwrap();
    assert_eq!(s.calls, 2, "one call on each thread");
    assert_eq!(s.min, 2_000);
    assert_eq!(s.max, 4_000);
    assert_eq!(s.unclosed, 0);
}

#[test]
fn a_frame_in_no_module_is_named_rather_than_dropped() {
    let mut session = session_with(
        vec![Scripted::Sample {
            thread: 259,
            timestamp: 1_000,
            // leaf first: two real frames with an unmappable one between them
            frames: vec![BASE + 0x20, UNMAPPED, BASE + 0x80],
        }],
        0,
    );
    session.start_capture().expect("start");
    let capture = session.freeze().expect("freeze");

    let stack = capture
        .events()
        .find_map(|e| match e.kind {
            EventKind::Sample(s) => Some(s),
            _ => None,
        })
        .expect("a sample");
    let frames: Vec<&str> = capture
        .stack_frames(stack)
        .map(|f| capture.function_name(f))
        .collect();
    assert_eq!(
        frames.len(),
        3,
        "the bad frame must not be spliced out, joining unrelated frames: {frames:?}"
    );
    assert_eq!(frames[1], "<unmapped>");
    // The module is known even though the names are not, so the frame is still
    // worth something.
    assert_eq!(frames[0], "fake+0x20");
    assert_eq!(session.stats().unmapped_frames, 1);
    assert_eq!(
        session.stats().trampoline_frames,
        0,
        "nothing is instrumented, so this is not a trampoline"
    );
}

#[test]
fn stacks_sharing_a_prefix_share_their_interned_nodes() {
    let mut session = session_with(
        vec![
            Scripted::Sample {
                thread: 259,
                timestamp: 1_000,
                frames: vec![BASE + 0x20, BASE + 0x40, BASE + 0x60],
            },
            Scripted::Sample {
                thread: 259,
                timestamp: 2_000,
                frames: vec![BASE + 0x30, BASE + 0x40, BASE + 0x60],
            },
        ],
        0,
    );
    session.start_capture().expect("start");
    let capture = session.freeze().expect("freeze");

    // Three distinct functions in the shared prefix and the two leaves.
    assert_eq!(capture.tables().functions.len(), 4);
    // main <- 0x40 <- {0x20, 0x30}: four nodes, not six.
    assert_eq!(
        capture.tables().stacks.len(),
        4,
        "the shared prefix should be interned once"
    );
}

#[test]
fn an_event_for_an_unknown_probe_is_counted_not_attributed() {
    let mut session = session_with(vec![Scripted::Enter(7, 259, 1_000)], 0);
    session.start_capture().expect("start");
    let capture = session.freeze().expect("freeze");

    assert_eq!(capture.counts().function_enters, 0, "nothing was invented");
    assert_eq!(session.stats().orphan_probe_events, 1);
}

#[test]
fn dropped_events_reach_the_capture_so_it_can_say_it_is_incomplete() {
    let mut session = session_with(vec![Scripted::Enter(0, 259, 1_000)], 12);
    session
        .instrument(&FunctionSpec::Address(BASE + 0x1000))
        .expect("instrument");
    session.start_capture().expect("start");
    let capture = session.freeze().expect("freeze");
    assert_eq!(capture.dropped(), 12);
}

#[test]
fn polling_publishes_a_growing_capture_and_freezing_ends_it() {
    let mut session = session_with(vec![], 0);
    session.start_capture().expect("start");
    let first = session.poll().expect("poll");
    let second = session.poll().expect("poll");
    assert_eq!(first.id(), second.id(), "one capture, many snapshots");
    assert_ne!(first, second, "each snapshot is a new value");
    assert!(!second.is_frozen());

    let frozen = session.freeze().expect("freeze");
    assert!(frozen.is_frozen());
    assert!(!session.is_recording());
}

#[test]
fn the_capture_carries_the_backends_probe_cost_rather_than_a_constant() {
    let mut session = session_with(vec![], 0);
    session.start_capture().expect("start");
    let capture = session.freeze().expect("freeze");
    let cost = capture.meta().probe_cost;
    assert_eq!(cost, ProbeCost::FRIDA_CMODULE);
    // The number the UI would warn from, derived here and not assumed.
    let budget = cost.sustainable_calls_per_second(0.01).unwrap();
    assert!((budget - 59_000.0).abs() < 1_000.0, "{budget}");
    assert_eq!(&*capture.meta().backend, "fake");
    assert_eq!(capture.meta().pid, 4242);
}

#[test]
fn a_new_capture_starts_clean_but_keeps_the_instrumented_set() {
    let mut session = session_with(vec![Scripted::Enter(0, 259, 1_000)], 0);
    session
        .instrument(&FunctionSpec::Address(BASE + 0x1000))
        .expect("instrument");
    session.start_capture().expect("start");
    let first = session.freeze().expect("freeze");
    assert_eq!(first.counts().function_enters, 1);

    // Recording is a window, not a session: the probes survive.
    assert_eq!(session.instrumented().len(), 1);
    session.start_capture().expect("start again");
    let second = session.freeze().expect("freeze");
    assert_ne!(first.id(), second.id());
    assert_eq!(
        second.counts().function_enters,
        0,
        "no carry-over of events"
    );
    assert_eq!(
        second.meta().instrumented.len(),
        1,
        "the new capture still records what is instrumented"
    );
}

#[test]
fn thread_names_reach_every_capture_of_the_session() {
    let backend = FakeBackend::new(
        vec![
            Scripted::ThreadName {
                thread: 259,
                name: "main".into(),
            },
            Scripted::Enter(0, 259, 1_000),
        ],
        0,
    );
    let script = backend.script();
    let mut session = Session::with_backend(PID, Box::new(backend)).expect("session");
    session
        .instrument(&FunctionSpec::Address(BASE + 0x1000))
        .expect("instrument");
    let name = |capture: &Capture, id: u32| {
        capture
            .thread(ThreadId(id))
            .and_then(|t| t.name)
            .and_then(|s| capture.string(s))
            .map(str::to_string)
    };

    session.start_capture().expect("start");
    let first = session.freeze().expect("freeze");
    assert_eq!(name(&first, 259).as_deref(), Some("main"));

    // The backend reports a name once, so the second capture hears
    // nothing more about thread 259's.
    script.lock().unwrap().push(Scripted::Enter(0, 259, 2_000));
    session.start_capture().expect("start again");
    let second = session.freeze().expect("freeze");
    assert_eq!(name(&second, 259).as_deref(), Some("main"));
}

#[test]
fn poll_interval_requests_are_reported_as_unsupported_by_a_backend_without_it() {
    // The default trait method exists so a caller can tell "this backend cannot
    // poll" from "polling failed".
    let mut backend = FakeBackend::new(vec![], 0);
    let err = backend
        .set_poll_interval(Duration::from_millis(1))
        .expect_err("the fake does not implement it");
    assert!(err.to_string().contains("not supported"), "{err}");
}

#[test]
fn a_capture_serialises_as_its_summary_not_its_events() {
    // 50,000 samples: as events, megabytes of JSON.
    let script = (0..50_000)
        .map(|i| Scripted::Sample {
            thread: 259,
            timestamp: 1_000 + i * 1_000,
            frames: vec![BASE + 0x10, BASE + 0x20],
        })
        .collect();
    let mut session = session_with(script, 0);
    let id = session.start_capture().unwrap();
    let capture = session.poll().unwrap();

    let json = serde_json::to_value(&*capture).unwrap();
    assert_eq!(json["id"], id.0);
    assert_eq!(json["counts"]["samples"], 50_000);
    assert_eq!(json["threads"], 1);
    assert_eq!(
        json["thread_names"],
        serde_json::json!({}),
        "it named itself nothing"
    );
    assert_eq!(json["frozen"], false);
    assert!(json.to_string().len() < 1024, "{json}");
}

#[test]
fn a_launched_session_resumes_once() {
    let mut session = launched_with(vec![Scripted::TargetExits], 0);
    session.resume().unwrap();
    assert!(session.resume().is_err(), "it runs already");
    assert!(session.alive().unwrap_err().ends_session(), "it has exited");
}

#[test]
fn a_capture_knows_how_each_function_was_reached() {
    let enter = |timestamp, stack| Scripted::EnterFrom {
        probe: 0,
        thread: 259,
        timestamp,
        stack,
    };
    let script = vec![
        // Stack 1 is two callers, out to the thread's entry. Stack 2 is one
        // more, nested in a call made from stack 1. Stack 3 never arrives.
        Scripted::Stack {
            id: 1,
            parent: 0,
            thread: 259,
            frames: vec![BASE + 0x210, BASE + 0x310],
        },
        Scripted::Stack {
            id: 2,
            parent: 1,
            thread: 259,
            frames: vec![BASE + 0x410],
        },
        enter(1_000, 1),
        Scripted::Exit(0, 259, 1_100),
        enter(2_000, 1),
        Scripted::Exit(0, 259, 2_100),
        enter(3_000, 2),
        Scripted::Exit(0, 259, 3_100),
        enter(4_000, 3),
        Scripted::Exit(0, 259, 4_100),
    ];
    let mut session = session_with(script, 0);
    session
        .instrument(&FunctionSpec::Address(BASE + 0x100))
        .unwrap();
    session.start_capture().unwrap();
    let capture = session.freeze().unwrap();

    let func = capture.meta().instrumented[0];
    let callers: Vec<_> = capture
        .callers(func)
        .iter()
        .map(|caller| {
            let frames = caller.stack.map(|stack| {
                capture
                    .stack_frames(stack)
                    .map(|f| capture.function_name(f))
                    .collect::<Vec<_>>()
            });
            (frames, caller.calls)
        })
        .collect();
    // The module has no symbols, so a frame is named by where it is:
    // a byte before its return address, which is inside the call.
    assert_eq!(
        callers,
        [
            (Some(vec!["fake+0x20f", "fake+0x30f"]), 2),
            (Some(vec!["fake+0x40f", "fake+0x20f", "fake+0x30f"]), 1),
            (None, 1),
        ]
    );
}

#[test]
fn a_calls_stack_is_every_way_its_function_was_reached() {
    let enter = |timestamp, stack| Scripted::EnterFrom {
        probe: 0,
        thread: 259,
        timestamp,
        stack,
    };
    let script = vec![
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
        // Stack 2 never arrives.
        enter(3_000, 2),
        Scripted::Exit(0, 259, 3_100),
    ];
    let mut session = session_with(script, 0);
    session
        .instrument(&FunctionSpec::Address(BASE + 0x100))
        .unwrap();
    session.start_capture().unwrap();
    let capture = session.freeze().unwrap();

    let last = core::CallRef {
        thread: ThreadId(259),
        depth: 0,
        index: 2,
    };
    let stack = core::callstack::CallStack::build(&capture, last).unwrap();
    assert_eq!(stack.ways.len(), 2);
    let names: Vec<_> = stack.ways[0]
        .frames
        .as_ref()
        .unwrap()
        .iter()
        .map(|f| &*f.name)
        .collect();
    assert_eq!(names, ["fake+0x20f", "fake+0x30f"]);
    assert_eq!(stack.ways[0].calls, 2);
    assert!(!stack.ways[0].this_call);
    assert_eq!(stack.ways[1].frames, None, "not captured");
    assert!(
        stack.ways[1].this_call,
        "the selected call's stack never arrived"
    );
}

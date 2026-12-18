//! `flambe_core::testing` writes captures for crates that cannot run a
//! session, the TUI's tests among them. These hold its captures to what a
//! session over the scripted backend makes of the same script, so a fixture
//! cannot drift from a real capture unnoticed.

use flambe_acquisition as acquisition;
use flambe_core as core;

use acquisition::FunctionSpec;
use acquisition::testing::Scripted as Raw;
use core::testing::Scripted;
use core::{Capture, RunState};

/// A script that touches everything the core fixtures write: two threads,
/// a name, states, nested calls, and calls made from a stack nested in another,
/// one that arrives and one that does not.
fn script() -> Vec<Scripted> {
    let enter_from = |probe, timestamp, stack| Scripted::EnterFrom {
        probe,
        thread: 259,
        timestamp,
        stack,
    };
    vec![
        Scripted::ThreadName {
            thread: 259,
            name: "main".into(),
        },
        Scripted::ThreadState {
            thread: 259,
            timestamp: 0,
            state: RunState::Running,
        },
        Scripted::Stack {
            id: 1,
            parent: 0,
            thread: 259,
            frames: vec![core::testing::BASE + 0x210, core::testing::BASE + 0x310],
        },
        Scripted::Stack {
            id: 2,
            parent: 1,
            thread: 259,
            frames: vec![core::testing::BASE + 0x410, 0x9_9999_0000],
        },
        enter_from(0, 100, 1),
        enter_from(1, 200, 2),
        Scripted::Exit(1, 259, 300),
        Scripted::Exit(0, 259, 400),
        enter_from(1, 500, 3),
        Scripted::Exit(1, 259, 600),
        Scripted::Enter(1, 515, 150),
        Scripted::Exit(1, 515, 250),
        Scripted::ThreadState {
            thread: 259,
            timestamp: 700,
            state: RunState::Waiting,
        },
    ]
}

/// The same item, as the scripted backend takes it.
fn raw(item: &Scripted) -> Raw {
    match item.clone() {
        Scripted::Enter(probe, thread, at) => Raw::Enter(probe, thread, at),
        Scripted::Exit(probe, thread, at) => Raw::Exit(probe, thread, at),
        Scripted::EnterFrom {
            probe,
            thread,
            timestamp,
            stack,
        } => Raw::EnterFrom {
            probe,
            thread,
            timestamp,
            stack,
        },
        Scripted::Stack {
            id,
            parent,
            thread,
            frames,
        } => Raw::Stack {
            id,
            parent,
            thread,
            frames,
        },
        Scripted::ThreadState {
            thread,
            timestamp,
            state,
        } => Raw::ThreadState {
            thread,
            timestamp,
            state,
        },
        Scripted::ThreadName { thread, name } => Raw::ThreadName { thread, name },
    }
}

/// What a session over the scripted backend records of `script`, with the
/// functions at `offsets` instrumented.
fn session_capture(offsets: &[u64], script: &[Scripted], frozen: bool) -> std::sync::Arc<Capture> {
    let mut session = acquisition::testing::session_with(script.iter().map(raw).collect(), 0);
    for &offset in offsets {
        session
            .instrument(&FunctionSpec::Address(acquisition::testing::BASE + offset))
            .unwrap();
    }
    session.start_capture().unwrap();
    if frozen {
        session.freeze().unwrap()
    } else {
        session.poll().unwrap()
    }
}

/// What a view reads of a capture, by name rather than by id: each call, and
/// how each instrumented function was reached.
#[derive(Debug, PartialEq)]
struct Read {
    threads: Vec<(u32, Option<String>)>,
    calls: Vec<(u32, String, u64, u64)>,
    callers: Vec<(String, Option<Vec<String>>, u64)>,
    states: usize,
}

fn read(capture: &Capture) -> Read {
    let name = |func| capture.function_name(func).to_string();
    let threads = capture
        .threads()
        .map(|t| {
            (
                t.id.0,
                t.name.and_then(|n| capture.string(n)).map(str::to_string),
            )
        })
        .collect();
    let calls = capture
        .calls()
        .threads()
        .flat_map(|(thread, calls)| {
            calls
                .rows()
                .flat_map(|row| row.iter())
                .map(move |slot| (thread.0, name(slot.func), slot.start, slot.end))
                .collect::<Vec<_>>()
        })
        .collect();
    let callers = capture
        .meta()
        .instrumented
        .iter()
        .flat_map(|&func| {
            capture.callers(func).iter().map(move |caller| {
                let frames = caller
                    .stack
                    .map(|stack| capture.stack_frames(stack).map(name).collect());
                (name(func), frames, caller.calls)
            })
        })
        .collect();
    Read {
        threads,
        calls,
        callers,
        states: capture.counts().thread_switches as usize,
    }
}

#[test]
fn a_frozen_fixture_reads_as_a_sessions_capture_of_its_script() {
    let fixture = core::testing::capture(&[0x20, 0x40], &script(), 0, true);
    let session = session_capture(&[0x20, 0x40], &script(), true);
    assert_eq!(read(&fixture), read(&session));
    assert!(fixture.is_frozen());
}

#[test]
fn a_recording_fixture_reads_as_a_sessions_capture_of_its_script() {
    let fixture = core::testing::capture(&[0x20, 0x40], &script(), 0, false);
    let session = session_capture(&[0x20, 0x40], &script(), false);
    assert_eq!(read(&fixture), read(&session));
    assert!(!fixture.is_frozen());
}

#[test]
fn the_fixtures_backend_is_the_scripted_backends() {
    let session = acquisition::testing::session_with(vec![], 0);
    assert_eq!(session.backend_info(), &core::testing::backend_info());
    assert_eq!(core::testing::BASE, acquisition::testing::BASE);
    assert_eq!(core::testing::PID, acquisition::testing::PID);
}

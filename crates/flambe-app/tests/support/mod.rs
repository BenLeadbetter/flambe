//! Shared test scaffolding: real captures and sessions over the scripted backend.
#![allow(dead_code)]

use std::sync::Arc;

use flambe_app::Target;

/// Three polled thread states on one thread: enough for a capture to have a
/// span and a thread, and a count a test can check exactly.
pub fn three_states() -> Vec<flambe_aquisition::testing::Scripted> {
    (0..3)
        .map(|i| flambe_aquisition::testing::Scripted::ThreadState {
            thread: 259,
            timestamp: 1_000 + i * 1_000,
            state: flambe_aquisition::RunState::Running,
        })
        .collect()
}

pub fn session() -> flambe_aquisition::Session {
    flambe_aquisition::testing::session_with(three_states(), 0)
}

pub fn target(session: &flambe_aquisition::Session) -> Target {
    Target {
        pid: session.pid(),
        backend: session.backend_info().clone(),
    }
}

/// A recording session, plus the snapshot from its first poll.
pub fn recording() -> (flambe_aquisition::Session, Arc<flambe_aquisition::Capture>) {
    let mut session = session();
    session.start_capture().expect("start");
    let snapshot = session.poll().expect("poll");
    (session, snapshot)
}

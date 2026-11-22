//! Shared test scaffolding: real captures and sessions over the scripted backend.
#![allow(dead_code)]

use std::sync::Arc;

use flambe_app as app;
use flambe_aquisition as aquisition;

use app::Target;

/// Three polled thread states on one thread: enough for a capture to have a
/// span and a thread, and a count a test can check exactly.
pub fn three_states() -> Vec<aquisition::testing::Scripted> {
    (0..3)
        .map(|i| aquisition::testing::Scripted::ThreadState {
            thread: 259,
            timestamp: 1_000 + i * 1_000,
            state: aquisition::RunState::Running,
        })
        .collect()
}

pub fn session() -> aquisition::Session {
    aquisition::testing::session_with(three_states(), 0)
}

pub fn target(session: &aquisition::Session) -> Target {
    Target {
        pid: session.pid(),
        backend: session.backend_info().clone(),
    }
}

/// A recording session, plus the snapshot from its first poll.
pub fn recording() -> (aquisition::Session, Arc<aquisition::Capture>) {
    let mut session = session();
    session.start_capture().expect("start");
    let snapshot = session.poll().expect("poll");
    (session, snapshot)
}

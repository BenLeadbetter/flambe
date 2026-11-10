//! Shared test scaffolding: real captures and sessions over the scripted backend.
#![allow(dead_code)]

use std::sync::Arc;

use flambe_app::Target;
use flambe_aquisition::testing::{BASE, Scripted, session_with};
use flambe_aquisition::{Capture, Session};

/// Three samples on one thread: enough for a capture to have a span and a
/// thread, and a count a test can check exactly.
pub fn three_samples() -> Vec<Scripted> {
    (0..3)
        .map(|i| Scripted::Sample {
            thread: 259,
            timestamp: 1_000 + i * 1_000,
            frames: vec![BASE + 0x10, BASE + 0x20],
        })
        .collect()
}

pub fn session() -> Session {
    session_with(three_samples(), 0)
}

pub fn target(session: &Session) -> Target {
    Target {
        pid: session.pid(),
        backend: session.backend_info().clone(),
    }
}

/// A recording session, plus the snapshot from its first poll.
pub fn recording() -> (Session, Arc<Capture>) {
    let mut session = session();
    session.start_capture().expect("start");
    let snapshot = session.poll().expect("poll");
    (session, snapshot)
}

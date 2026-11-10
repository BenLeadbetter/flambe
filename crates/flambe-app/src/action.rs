//! Everything that can happen to the model.
//!
//! Two kinds of action share this enum. Some come from the user (a keypress
//! mapped by the TUI); the rest are acquisition reporting back from an
//! [`Effect`](uniflow::Effect). Both go through the same reducer: there is no
//! second path into the model.
//!
//! **Actions carry captures, never events.** [`Action::CaptureAdvanced`] holds an
//! `Arc<Capture>` and arrives at UI rate. An action that carried a single event
//! would put the reducer on the event path, which it cannot keep up with.

use std::sync::Arc;

use flambe_aquisition::{Capture, CaptureId, Window};

use crate::model::Target;

/// Which acquisition operation failed, so the reducer knows which phase to
/// fall back to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Attach,
    Start,
    Poll,
    Freeze,
}

#[derive(Debug, Clone)]
pub enum Action {
    // From the user.
    Attach(u32),
    Detach,
    /// `space`: start recording when idle, freeze when recording.
    ToggleRecording,
    SetWindow(Window),
    Quit,

    // From acquisition.
    Attached(Target),
    Detached,
    RecordingStarted(CaptureId),
    CaptureAdvanced(Arc<Capture>),
    CaptureFrozen(Arc<Capture>),
    AcquisitionFailed {
        op: Op,
        message: Arc<str>,
    },
}

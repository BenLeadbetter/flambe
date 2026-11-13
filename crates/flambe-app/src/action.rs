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

use flambe_aquisition::{Capture, CaptureId, FunctionList, ProbeId, Window};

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
    /// Move the thread lanes' cursor `by` columns, in lanes `columns` wide.
    ///
    /// The width travels with the action because "one column" is a span of
    /// time only once you know how many columns the capture is laid across,
    /// and that is the terminal's business. The model stores the resulting
    /// time, so a later resize changes nothing.
    ///
    /// With `extend`, the cursor drags a time selection from where it was;
    /// without, any selection is dropped.
    MoveCursor {
        by: i32,
        columns: u16,
        extend: bool,
    },
    /// Drop the time selection: the window goes back to the whole capture.
    ClearSelection,
    /// The symbol browser's filter. See [`crate::browser::visible`].
    SetFilter(Arc<str>),
    EditFilter(bool),
    /// Select a function in the symbol browser, by address.
    SelectFunction(u64),
    /// Add the function at this address to the instrumented set.
    Instrument(u64),
    /// Remove the function at this address from the instrumented set.
    Uninstrument(u64),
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
    /// The main executable's functions were read, or could not be.
    FunctionsLoaded(Result<FunctionList, Arc<str>>),
    Instrumented {
        address: u64,
        probe: ProbeId,
    },
    InstrumentFailed {
        address: u64,
        message: Arc<str>,
    },
    Uninstrumented {
        address: u64,
    },
    UninstrumentFailed {
        address: u64,
        probe: ProbeId,
        message: Arc<str>,
    },
    /// The target exited or stopped answering, and acquisition has let go of
    /// it. Carries the capture that was recording, frozen with what was
    /// drained before the end.
    SessionEnded {
        message: Arc<str>,
        capture: Option<Arc<Capture>>,
    },
}

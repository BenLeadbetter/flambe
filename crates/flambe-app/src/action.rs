//! Everything that can happen to the model.
//!
//! Two kinds of action share this enum. Some come from the user (a keypress
//! mapped by a UI); the rest are acquisition reporting back from an
//! [`Effect`](uniflow::Effect). Both go through the same reducer: there is no
//! second path into the model.
//!
//! **Actions carry captures, never events.** [`Action::CaptureAdvanced`] holds an
//! `Arc<Capture>` and arrives at UI rate. An action that carried a single event
//! would put the reducer on the event path, which it cannot keep up with.

use std::sync::Arc;

use flambe_core as core;

use crate::acquisition::{Ended, Launched, Placed};
use core::{
    browser::Shown,
    callstack::FrameRef,
    launch::LaunchField,
    model::{Function, Target},
    viewport::Viewport,
};

/// Which acquisition operation failed, so the reducer knows which phase to
/// fall back to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Attach,
    Launch,
    Start,
    Poll,
    Freeze,
    Kill,
}

/// Compares as cheaply as the model does: a capture by identity, never by its
/// events. So a test can say which action it expects.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    // From the user.
    Attach(u32),
    Detach,
    /// `space`: start recording when idle, freeze when recording.
    ToggleRecording,
    /// Select a call in the flame chart, or with `None` select none. Only a
    /// call in the frozen capture on screen can be selected. A `viewport` is
    /// where to move the timeline to show it, and is taken only with it.
    SelectCall {
        call: Option<core::CallRef>,
        viewport: Option<Viewport>,
    },
    /// Select a frame in the call-stack tab, or with `None` select none. Only
    /// a frame of [`Model::call_stack`](flambe_core::ModelInner::call_stack). With
    /// `extend`, the selection is a range from where it was to here: see
    /// [`CallStack::anchor`](flambe_core::callstack::CallStack::anchor).
    SelectFrame {
        frame: Option<FrameRef>,
        extend: bool,
    },
    /// What the timeline shows. See [`Viewport`].
    SetViewport(Viewport),
    /// The symbol browser's filter. See [`crate::browser::visible`]. The
    /// functions it shows arrive later, as [`Action::Filtered`].
    SetFilter(Arc<str>),
    /// List only the functions in the instrumented set, or all of them. It
    /// combines with the text filter, and needs no scan.
    FilterInstrumented(bool),
    /// Select a function in the symbol browser, by address. With `extend`,
    /// the selection is a range from where it was to here: see
    /// [`Browser::anchor`](flambe_core::browser::Browser::anchor).
    SelectFunction {
        address: u64,
        extend: bool,
    },
    /// Add the function at this address to the instrumented set.
    Instrument(u64),
    /// Remove the function at this address from the instrumented set.
    Uninstrument(u64),
    /// Add the functions at these addresses to the instrumented set, as one
    /// batch.
    InstrumentAll(Arc<[u64]>),
    /// Remove the functions at these addresses from the instrumented set, as
    /// one batch.
    UninstrumentAll(Arc<[u64]>),
    Quit,

    // From acquisition.
    Attached(Target),
    Detached,
    RecordingStarted(core::CaptureId),
    CaptureAdvanced(Arc<core::Capture>),
    CaptureFrozen(Arc<core::Capture>),
    AcquisitionFailed {
        op: Op,
        message: Arc<str>,
    },
    /// The main executable's functions were read, or could not be.
    FunctionsLoaded(Result<core::FunctionList, Arc<str>>),
    /// A new launch config, or why what was given is not one.
    SetLaunch(Result<core::LaunchSpec, Arc<str>>),
    /// The functions of `program`, the launch config's, were read from disk
    /// with no process, or could not be.
    ProgramRead {
        program: Arc<str>,
        result: Result<core::FunctionList, Arc<str>>,
    },
    /// Scan `scan` found the functions `filter` shows: all of them, or with
    /// `complete` false the first of them, with the rest to follow.
    Filtered {
        scan: u64,
        filter: Arc<str>,
        shown: Shown,
        complete: bool,
    },
    Instrumented {
        function: Function,
        placed: Placed,
    },
    InstrumentFailed {
        function: Function,
        message: Arc<str>,
    },
    Uninstrumented {
        function: Function,
    },
    UninstrumentFailed {
        function: Function,
        probe: core::ProbeId,
        message: Arc<str>,
    },
    /// The target exited or stopped answering, and acquisition has let go of
    /// it. Carries the capture that was recording, frozen with what was
    /// drained before the end.
    SessionEnded {
        message: Arc<str>,
        capture: Option<Arc<core::Capture>>,
        why: Ended,
    },
    /// Set one field of the launch config from `text`, as typed: see
    /// [`launch::with_field`](crate::launch::with_field).
    SetLaunchField {
        field: LaunchField,
        text: Arc<str>,
    },
    /// Run the launch config's program, with the instrumented set on it from
    /// its first instruction, recording until it ends.
    Launch,
    /// End the program Flambé launched, keeping what it recorded.
    Kill,
    /// The program was launched: suspended, the set placed, a capture
    /// started, then let run.
    Launched(Launched),
    /// The launched program was killed, with what it recorded if a capture
    /// was recording.
    Killed(Option<Arc<core::Capture>>),
    /// Probes that were waiting for their module went on as it loaded, at
    /// these addresses.
    ProbesPlaced(Arc<[(core::ProbeId, u64)]>),
    /// Put this text on the system clipboard.
    Copy(Arc<str>),
    /// The text went on the clipboard, or why it did not.
    Copied(Result<Arc<str>, Arc<str>>),
}

//! Flambé's state model: the values the other crates share.
//!
//! Flambé is a [uniflow](https://docs.rs/uniflow) store. Everything the store
//! holds, and every intent that can be sent into it, is defined here, as plain
//! old data, [`rpds`] persistent structures and `Arc`-wrapped shared data. The
//! crates around it talk to each other only through these types:
//!
//! * `flambe-acquisition` is the services that get a capture out of a live
//!   process (the `Backend` trait, `Session`, symbol reading). It builds the
//!   [`Capture`]s defined here.
//! * `flambe-app` is the reducer and its effects: the logic that turns
//!   [`Intent`]s and acquisition's results into a new [`Model`].
//! * `flambe-tui` draws props made of these values and sends [`Intent`]s, or
//!   intents of its own for the state only it keeps (focus, text being typed).
//!   It knows neither of the other two: its reducer wraps whatever reducer it
//!   is given over [`Model`], and the binary composes the two.
//!
//! # What belongs here
//!
//! Values, and the pure read-side queries on them: a capture's
//! [`CallIndex`], [`Lanes::build`], [`FlameChart::build`] and
//! [`CallStack::build`](callstack::CallStack::build) are here because a view or
//! the reducer runs them over a stored capture. Anything that does its
//! work through a service, an effect or a scan of the target lives in the
//! crate that owns that service.
//!
//! # Value semantics
//!
//! The model is cloned to be read, compared with `PartialEq` to decide whether
//! a `Reader` fires, and passed between tokio worker threads. So every type here
//! is cheap to clone, cheap to compare and `Send + Sync`:
//!
//! * event-rate types ([`Event`], [`ThreadId`], [`FuncId`], [`ProbeCost`], …)
//!   are `Copy` plain old data;
//! * collections inside a capture ([`Tables`](capture::Tables), the chunk list,
//!   the thread map, the instrumented set) are persistent, so publishing a
//!   capture shares structure instead of copying it;
//! * strings are `Arc<str>`, never `String`;
//! * a [`Capture`] compares by identity, not by content, so watching one does
//!   not deep-compare millions of rows.
//!
//! `tests/value_semantics.rs` enforces this rather than trusting it: cloning a
//! [`Capture`] is asserted to perform **zero** allocations, measured through a
//! wrapping global allocator.
//!
//! # Fixtures
//!
//! With the `testing` feature, `testing` writes captures from a script with
//! the [`Recorder`], as a session over `flambe-acquisition`'s scripted backend
//! would, for crates that test against captures but cannot run a session.

pub mod backend;
pub mod browser;
pub mod callers;
pub mod callindex;
pub mod calls;
pub mod callstack;
pub mod capture;
pub mod clock;
pub mod cost;
pub mod event;
pub mod flame;
pub mod functions;
pub mod intent;
pub mod intern;
pub mod lanes;
pub mod launch;
pub mod model;
pub mod navigate;
pub mod states;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod thread;
pub mod viewport;
pub mod window;

pub use backend::{BackendInfo, Capabilities, LaunchSpec, ProbeId, SchedulingFidelity};
pub use callers::{Caller, Callers, StackRef};
pub use callindex::{CallIndex, CallRow, Slot, ThreadCalls};
pub use calls::{
    Call, CallMatch, Interval, Intervals, Open, Unclosed, UnclosedReason, calls, intervals,
};
pub use capture::{Capture, CaptureId, CaptureMeta, FunctionStats, Recorder, function_stats};
pub use clock::{DurationNanos, Nanos};
pub use cost::{CostVerdict, ProbeCost, verdict};
pub use event::{CoreId, Event, EventKind, EventLog, RunState};
pub use flame::{Band, FlameChart, Row, Span};
pub use functions::{FunctionEntry, FunctionList};
pub use intent::Intent;
pub use intern::{FuncId, Function, StackId, Symbol};
pub use lanes::{Bucket, Lane, Lanes, TimeScale};
// NOTE: not `model::Function`, which would clash with `intern::Function`: a
// function by its place in its module is `model::Function`.
pub use model::{Functions, Model, ModelInner, Notice, Phase, Probe, Severity, Target, TargetKind};
pub use navigate::{CallRef, Grid, Step};
pub use states::{State, StateIndex, StateRow};
pub use thread::{ThreadId, ThreadIdSpace, ThreadNormaliser};
pub use window::Window;

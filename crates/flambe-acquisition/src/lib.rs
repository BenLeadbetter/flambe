//! Flambé's acquisition layer.
//!
//! This crate is everything below the application: the [`Backend`] trait and its
//! implementations, the capture and event model, and symbolication. Nothing
//! above it knows whether an event came from Frida, DTrace or the sampler.
//!
//! # The one rule
//!
//! > Sampling and instrumentation are two kinds of evidence about the *same*
//! > timeline, not two different products.
//!
//! A [`Sample`](flambe_core::EventKind::Sample) and a
//! [`FunctionEnter`](flambe_core::EventKind::FunctionEnter) are two variants of one
//! [`EventKind`](flambe_core::EventKind) in one [`Capture`](flambe_core::Capture),
//! correlated by timestamp and thread. Making that true costs something, and the
//! cost is paid here rather than passed upward: every backend normalises its
//! clock to `CLOCK_UPTIME_RAW` nanoseconds and its thread identity to the Mach
//! thread port before an event leaves it. M0 measured that the two backends we
//! have disagree on both.
//!
//! # The rate boundary
//!
//! Instrumentation events arrive millions per second; the application's reducer
//! runs at UI rate. So per-event data lives here and nowhere else:
//!
//! * events accumulate in a [`Recorder`](flambe_core::Recorder), interned, with no
//!   allocation per event;
//! * a capture crosses into the application as one `Arc<Capture>`, published by
//!   [`Session::poll`](session::Session::poll) tens of times a second;
//! * [`Capture`](flambe_core::Capture) compares by identity, not by content, so
//!   watching one does not deep-compare millions of rows.
//!
//! Which code runs on which thread, at which rate, and what it is therefore
//! allowed to do is written down in `docs/acquisition-threading.md`. The short
//! version: the only realtime code in the project is the compiled-C probe body
//! inside the target, and everything in this crate is a batch loop at UI rate
//! with one owner per stage.
//!
//! # Value semantics
//!
//! Flambé's application model is a uniflow store: it is cloned to be read,
//! compared with `PartialEq` to decide whether a `Reader` fires, and passed
//! between tokio worker threads. So every type in this crate that can end up in
//! that model is built to be a **value** — plain old data, [`rpds`] persistent
//! structures, and `Arc`-wrapped shared data, and nothing else:
//!
//! * event-rate types ([`Event`](flambe_core::Event), [`ThreadId`](flambe_core::ThreadId),
//!   [`FuncId`](flambe_core::FuncId), [`ProbeCost`](flambe_core::ProbeCost), …)
//!   are `Copy` plain old data;
//! * collections inside a capture ([`Tables`](flambe_core::capture::Tables), the chunk list,
//!   the thread map, the instrumented set) are persistent, so publishing a
//!   capture shares structure instead of copying it;
//! * strings that reach the model are `Arc<str>`, never `String`;
//! * anything genuinely stateful or impure — [`Session`],
//!   [`SymbolIndex`], a [`Backend`] — is a *service*, not a
//!   value. It is reached from the application through an `Effect` and uniflow's
//!   `Deps`, and never stored in the model.
//!
//! `flambe-core`'s `tests/value_semantics.rs` enforces this rather than trusting
//! it: cloning a [`Capture`](flambe_core::Capture) is asserted to perform **zero** allocations,
//! measured through a wrapping global allocator. Adding a `String` or a `Vec`
//! field anywhere inside a capture fails that test.
//!
//! Errors and commands are the exception and may hold `String`: an
//! [`AcquisitionError`] is transient, not state.
//!
//! # Getting started
//!
//! ```no_run
//! use flambe_acquisition::{FunctionSpec, Session};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let mut session = Session::attach(48172)?;
//! session.instrument(&FunctionSpec::Name("renderFrame".into()))?;
//! session.start_capture()?;
//! // ... at UI rate: `session.poll()?` ...
//! let capture = session.freeze()?;
//! println!("{} events across {} threads", capture.len(), capture.threads().count());
//! # Ok(())
//! # }
//! ```

pub mod backend;
mod backends;
pub mod calltree;
pub mod clock;
pub mod gecko;
#[cfg(target_os = "macos")]
pub mod process;
pub mod session;
mod shared;
pub mod symbols;
#[cfg(feature = "testing")]
pub mod testing;

pub use backend::{
    AcquisitionError, Backend, DrainReport, EventSink, FunctionSpec, InstrumentedFunction,
    RawEvent, Result,
};
pub use calltree::{CallTree, CallTreeNode, NodeId, RenderOptions, render};
pub use clock::ClockOffset;
pub use gecko::{ExportReport, GeckoError, ImportReport};
pub use session::{IngestStats, Placement, Session};
pub use symbols::{Module, ModuleMap, ResolvedFrame, SymbolError, SymbolIndex, read_functions};

/// Frida-specific entry points that do not fit behind [`Backend`].
///
/// Kept in one place and clearly labelled: everything else in Flambé is supposed
/// to be able to forget which backend it has.
#[cfg(target_os = "macos")]
pub mod frida {
    pub use crate::backends::frida::{
        AttachOptions, DEFAULT_POLL_INTERVAL, FridaBackend, StackWalk, Transport,
        helper_process_count,
    };
}

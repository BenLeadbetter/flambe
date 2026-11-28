//! Flambé's application model.
//!
//! A [uniflow](https://docs.rs/uniflow) store: a keypress becomes an
//! [`Action`], a pure reducer turns `(Model, Action)` into a new [`Model`], and
//! anything impure is an `Effect` that reaches its services through [`Deps`].
//! There is no other way into the model.
//!
//! This crate knows nothing about terminals. Everything here is tested without
//! one, and without a live process: `tests/store.rs` drives a real
//! `Session` over a scripted backend.
//!
//! # The rate boundary
//!
//! The reducer runs at UI rate and never sees a single event. While recording,
//! one effect loops: drain the target, dispatch the snapshot as
//! [`Action::CaptureAdvanced`], sleep out the rest of [`POLL_INTERVAL`]. The
//! drain cadence and the reducer cadence are the same loop.

pub mod acquisition;
pub mod action;
pub mod browser;
pub mod callstack;
pub mod deps;
pub mod intent;
pub mod launch;
pub mod model;
pub mod reducer;
pub mod viewport;

pub use acquisition::{Acquisition, Connector, Ended, Failure, Launched, Launcher, Placed, Polled};
pub use action::{Action, Op};
pub use browser::Browser;
pub use callstack::{CallStack, FrameRef};
pub use deps::{Clipboard, Deps, FunctionSource};
pub use intent::Intent;
pub use model::{
    Function, Functions, Model, ModelInner, Notice, Pane, Phase, Probe, Severity, Tab, Target,
    TargetKind,
};
pub use reducer::{Command, POLL_INTERVAL, reduce, reducer};

/// The store type the binary and the TUI share.
pub type Store = uniflow::Store<Model, Action, Deps>;

/// Room in the dispatch channel.
///
/// NOTE: uniflow drops an action silently when this is full (debug builds
/// assert instead). A burst of keypresses plus the poll loop is nowhere near
/// it, but the default of 128 leaves less margin than an action this cheap
/// deserves.
pub const DISPATCH_CAPACITY: usize = 1024;

/// Build the store. Needs a uniflow executor to have been initialised.
pub fn store(deps: Deps) -> Store {
    uniflow::Store::new_with_deps_and_capacity(Model::default(), reducer, deps, DISPATCH_CAPACITY)
}

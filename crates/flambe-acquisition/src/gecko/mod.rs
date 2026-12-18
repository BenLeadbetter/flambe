//! Reading and writing Firefox Profiler *processed* profiles.
//!
//! Two things at once: interoperability, and an escape hatch. Flambé's TUI is
//! built for the fast investigation loop; the Firefox Profiler is built for the
//! big polished visualisation. Being able to hand a capture over — and to take
//! one back — means neither has to grow into the other.
//!
//! ```text
//! record → flambe capture → TUI
//!                        └→ "Open in Firefox Profiler"
//! ```
//!
//! [`schema`] holds the format, [`export`] turns a [`Capture`](flambe_core::Capture)
//! into one, and [`import`] turns one back. The version targeted, and why, is in
//! [`schema`]'s docs.
//!
//! # What a Gecko profile can and cannot carry
//!
//! This is the crate's answer to the question M2 exists to settle, and the
//! distinction it turns on is **who is reading the file**.
//!
//! *For any consumer*, the processed format carries the sampled half of a
//! capture exactly: threads, stacks, functions, modules and sample times all
//! have a home, and Flambé's prefix-tree stack table is already the shape of
//! Gecko's `stackTable`. The exact half rides as **markers** — one interval
//! marker per matched call, on the right thread, at the right times — which is
//! faithful enough that the profiler's marker chart shows real instrumentation
//! intervals overlaid on the sampled timeline.
//!
//! What standard Gecko has nowhere to put:
//!
//! - **the link between a call and the sample stack it sits inside.** A marker
//!   and a sample are separate rows; the fact that this `renderFrame` marker
//!   contains those forty samples is something Flambé knows and the file does
//!   not say.
//! - **`RunState`.** A thread being runnable-but-not-scheduled is compressed
//!   into `threadCPUDelta`, which is a number of nanoseconds on CPU, not a
//!   state. `Waiting` and `Uninterruptible` become the same zero.
//! - **the instrumented set and the probe cost.** Which functions were being
//!   traced, and what each boundary cost, are properties of the recording, and
//!   `meta` has no field for them.
//! - **dropped events.** A capture that lost events must say so; a Gecko
//!   profile has no way to.
//!
//! *For Flambé*, all four survive, because the writer also fills in a private
//! `meta.flambe` object (see [`schema::FlambeMeta`]). The profiler ignores
//! `meta` keys it does not know, so such a file is still an ordinary Gecko
//! profile to everyone else and a complete capture to us.
//!
//! That is a real distinction and not a way of claiming both: a Flambé profile
//! opened in the Firefox Profiler *is* missing those four things, and the
//! round trip is lossless only between our own reader and writer.

pub mod export;
pub mod import;
pub mod schema;

pub use export::{ExportReport, export, to_json, write_json};
pub use import::{ImportReport, import, read_json};
pub use schema::{GECKO_PROFILE_VERSION, PROCESSED_PROFILE_VERSION, Profile};

/// Something went wrong reading or writing a profile.
///
/// Transient, not state, so `String` is the right choice here — see the crate
/// docs.
#[derive(Debug, thiserror::Error)]
pub enum GeckoError {
    #[error(
        "this is processed-profile version {found}, and Flambé reads version {expected}; \
         re-export it from a profiler that writes {expected}"
    )]
    UnsupportedVersion { found: u32, expected: u32 },
    #[error("the profile is not consistent: {0}")]
    Malformed(String),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, GeckoError>;

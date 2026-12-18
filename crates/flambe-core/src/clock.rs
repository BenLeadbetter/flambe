//! The one clock every event in a capture is placed on.
//!
//! Reading it, and putting a backend's own clock onto it, is acquisition's job:
//! see `flambe_acquisition::clock`.

/// Nanoseconds on the canonical clock: `CLOCK_UPTIME_RAW`, absolute (that is,
/// since boot, not since the capture started).
///
/// Absolute rather than capture-relative so that two captures taken from the
/// same process are directly comparable without carrying their epochs around.
/// The values are large — ~4 x 10^14 ns on a five-day uptime — but a `u64`
/// holds ~584 years of nanoseconds, so there is no headroom problem.
pub type Nanos = u64;

/// A duration on the canonical clock.
pub type DurationNanos = u64;

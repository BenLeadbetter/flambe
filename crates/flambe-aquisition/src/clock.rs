//! The one clock every event in a capture is placed on.
//!
//! Flambé's load-bearing rule is that samples and instrumentation events are two
//! kinds of evidence about *one* timeline. That only holds if every backend
//! reports time in the same units from the same origin, and M0 measured that the
//! two backends we already have do not: Frida reports `CLOCK_UPTIME_RAW`
//! nanoseconds, DTrace reports its own origin ~4.6 days away from it. See
//! `docs/spike-instrumentation.md`.
//!
//! So the canonical clock is fixed here, and a backend on a different origin
//! converts with a [`ClockOffset`] before its events leave the backend boundary.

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

/// `CLOCK_UPTIME_RAW`, from `<time.h>`. Monotonic, nanosecond, and *not*
/// advanced while the machine is asleep — which is what we want, since a
/// profile should not contain a four-hour gap because the lid was shut.
#[cfg(target_os = "macos")]
pub const CLOCK_UPTIME_RAW: u32 = 8;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn clock_gettime_nsec_np(clock_id: u32) -> u64;
}

/// Read the canonical clock.
///
/// This is the same call the Frida probe body makes inside the target, so a
/// timestamp taken here and one taken there are directly comparable with no
/// conversion — which is the entire reason for choosing this clock.
#[cfg(target_os = "macos")]
pub fn now() -> Nanos {
    // SAFETY: `clock_gettime_nsec_np` is a libSystem call with no preconditions
    // beyond a valid clock id, and `CLOCK_UPTIME_RAW` is one.
    unsafe { clock_gettime_nsec_np(CLOCK_UPTIME_RAW) }
}

#[cfg(not(target_os = "macos"))]
pub fn now() -> Nanos {
    // Not a supported platform for acquisition; the model and formats still
    // build and test so that a future backend has somewhere to land.
    use std::time::{SystemTime, UNIX_EPOCH};

    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

/// Wall-clock time now, in nanoseconds since the Unix epoch.
///
/// Not the capture clock and never used as one: it is not monotonic, so
/// ordering two events by it would be wrong. Its only job is to record *when* a
/// capture happened, alongside the [`Nanos`] that say in what order things
/// happened within it. `None` if the system clock is somehow before the epoch.
pub fn wall_clock_now() -> Option<u64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_nanos() as u64)
}

/// The constant correction that puts one backend's raw timestamps onto the
/// canonical clock.
///
/// M0 measured DTrace's origin as a constant offset from `CLOCK_UPTIME_RAW`,
/// stable to 0.047 ppm over 22 seconds — so a single additive offset is
/// sufficient and no rate correction is needed. A backend that is already on
/// the canonical clock uses [`ClockOffset::NONE`], which is a no-op rather than
/// a special case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ClockOffset {
    /// `canonical - raw`. Added to every raw timestamp the backend reports.
    delta: i64,
}

impl ClockOffset {
    /// For a backend already reporting `CLOCK_UPTIME_RAW` — Frida, and the
    /// sampler that rides in the same agent.
    pub const NONE: ClockOffset = ClockOffset { delta: 0 };

    /// Calibrate from one paired reading: the canonical clock and the backend's
    /// raw clock observed at as close to the same instant as we can manage.
    pub fn calibrate(canonical: Nanos, raw: u64) -> ClockOffset {
        ClockOffset {
            delta: canonical as i64 - raw as i64,
        }
    }

    /// The correction in nanoseconds, for logging and diagnostics.
    pub fn delta(self) -> i64 {
        self.delta
    }

    /// Whether this offset actually corrects anything.
    pub fn is_identity(self) -> bool {
        self.delta == 0
    }

    /// Put a raw backend timestamp on the canonical clock.
    ///
    /// Saturating rather than wrapping: a miscalibrated backend should produce
    /// a timestamp clamped to the start of time, which is visibly wrong in the
    /// UI, rather than one that has wrapped to the far future and silently
    /// reorders the timeline.
    pub fn to_canonical(self, raw: u64) -> Nanos {
        if self.delta >= 0 {
            raw.saturating_add(self.delta as u64)
        } else {
            raw.saturating_sub(self.delta.unsigned_abs())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_offset_changes_nothing() {
        assert!(ClockOffset::NONE.is_identity());
        assert_eq!(ClockOffset::NONE.to_canonical(1_234_567), 1_234_567);
    }

    #[test]
    fn calibration_recovers_the_measured_dtrace_offset() {
        // The numbers are M0's, from docs/spike-instrumentation.md: DTrace's
        // clock ran 397924193306758 ns behind CLOCK_UPTIME_RAW.
        let canonical: Nanos = 3_337_787_876_375 + 397_924_193_306_758;
        let raw: u64 = 3_337_787_876_375;
        let offset = ClockOffset::calibrate(canonical, raw);
        assert_eq!(offset.delta(), 397_924_193_306_758);
        assert_eq!(offset.to_canonical(raw), canonical);
        // And it is a *constant* offset, so a later event converts too.
        assert_eq!(offset.to_canonical(raw + 1_000_000), canonical + 1_000_000);
    }

    #[test]
    fn negative_offsets_convert_and_saturate() {
        let offset = ClockOffset::calibrate(100, 1_000);
        assert_eq!(offset.delta(), -900);
        assert_eq!(offset.to_canonical(1_000), 100);
        assert_eq!(offset.to_canonical(10), 0, "clamps rather than wrapping");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_clock_is_monotonic_and_plausible() {
        let a = now();
        let b = now();
        assert!(b >= a);
        // A machine that has been up for less than a second is not one this is
        // running on; a machine up for 100 years is a bad clock id.
        assert!(a > 1_000_000_000, "uptime clock looks unset: {a}");
        assert!(a < 100 * 365 * 24 * 3_600 * 1_000_000_000, "not an uptime");
    }
}

//! What instrumentation costs, and when it starts to lie.
//!
//! M0's second finding was that the question "how many functions can we
//! instrument before the target is distorted?" is the wrong one. Ten cold
//! functions are free; one function called at 1 MHz ruins the profile on its
//! own. The budget is a **call rate per function**, and the exchange rate
//! between rate and overhead is a property of the *backend*: a DTrace probe
//! costs 7.6x a compiled Frida probe.
//!
//! So the cost travels with the backend and with the capture, and the UI gets
//! the figure from there rather than assuming a constant. Warning the user
//! before the profile starts lying is a requirement that falls out of M0, not
//! an M4 nicety.

/// Where a [`ProbeCost`] figure came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CostSource {
    /// Measured on this machine, this session.
    Measured,
    /// The backend's published figure from the M0 spike. Honest, but from a
    /// different run and possibly a different machine.
    SpikeBaseline,
    /// We do not know.
    Unknown,
}

/// The cost of one instrumented boundary — one entry *or* one return.
///
/// A call across an instrumented function crosses two boundaries, so the cost
/// of a call is twice this.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProbeCost {
    nanos_per_boundary: f64,
    source: CostSource,
}

impl ProbeCost {
    /// No figure available. Any budget computed from it is `None` rather than
    /// a made-up number.
    pub const UNKNOWN: ProbeCost = ProbeCost {
        nanos_per_boundary: 0.0,
        source: CostSource::Unknown,
    };

    /// Frida with a compiled-C (`CModule`) probe body: 84 ns at `-O2`, 92 ns at
    /// `-O0`. M0 took the `-O2` figure as the headline.
    pub const FRIDA_CMODULE: ProbeCost = ProbeCost {
        nanos_per_boundary: 84.0,
        source: CostSource::SpikeBaseline,
    };

    /// Frida with a JavaScript callback that timestamps and records. Kept here
    /// because it is the trap: 20x the compiled probe for strictly less work.
    /// Flambé does not use this path.
    pub const FRIDA_JS_CALLBACK: ProbeCost = ProbeCost {
        nanos_per_boundary: 1904.0,
        source: CostSource::SpikeBaseline,
    };

    /// DTrace's `pid` provider, under `sudo`.
    pub const DTRACE_PID: ProbeCost = ProbeCost {
        nanos_per_boundary: 648.0,
        source: CostSource::SpikeBaseline,
    };

    pub fn measured(nanos_per_boundary: f64) -> ProbeCost {
        ProbeCost {
            nanos_per_boundary,
            source: CostSource::Measured,
        }
    }

    pub fn source(&self) -> CostSource {
        self.source
    }

    pub fn is_known(&self) -> bool {
        self.source != CostSource::Unknown
    }

    pub fn nanos_per_boundary(&self) -> Option<f64> {
        self.is_known().then_some(self.nanos_per_boundary)
    }

    /// Cost added to one complete call: entry plus return.
    pub fn nanos_per_call(&self) -> Option<f64> {
        self.nanos_per_boundary().map(|n| n * 2.0)
    }

    /// The call rate at which instrumenting a function adds `budget` of
    /// overhead, as a fraction (`0.01` for 1%).
    ///
    /// This is the number the UI shows next to an instrumented function, and the
    /// number that decides whether to warn.
    pub fn sustainable_calls_per_second(&self, budget: f64) -> Option<f64> {
        let per_call = self.nanos_per_call()?;
        if per_call <= 0.0 || budget <= 0.0 {
            return None;
        }
        Some(budget / (per_call * 1e-9))
    }

    /// The overhead a function actually observed at `calls_per_second` is adding,
    /// as a fraction of wall time on that thread.
    pub fn overhead_at(&self, calls_per_second: f64) -> Option<f64> {
        let per_call = self.nanos_per_call()?;
        Some(calls_per_second * per_call * 1e-9)
    }
}

/// How much distortion a given instrumented function is causing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CostVerdict {
    /// Below the warning threshold.
    Negligible,
    /// Measurable but not yet misleading.
    Noticeable,
    /// The profile is being distorted enough to mislead.
    Distorting,
    /// No cost figure for this backend.
    Unknown,
}

/// The thresholds Flambé warns at, as fractions of wall time.
pub const NOTICEABLE: f64 = 0.01;
pub const DISTORTING: f64 = 0.10;

/// Judge one instrumented function from its observed call rate.
pub fn verdict(cost: ProbeCost, calls_per_second: f64) -> CostVerdict {
    match cost.overhead_at(calls_per_second) {
        None => CostVerdict::Unknown,
        Some(o) if o >= DISTORTING => CostVerdict::Distorting,
        Some(o) if o >= NOTICEABLE => CostVerdict::Noticeable,
        Some(_) => CostVerdict::Negligible,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The budgets M0 published, recomputed from the per-boundary costs. If this
    /// test fails, either the constants or docs/spike-instrumentation.md is wrong.
    #[test]
    fn the_published_call_rate_budgets_come_back_out() {
        let cases = [
            (ProbeCost::FRIDA_CMODULE, 59_000.0),
            (ProbeCost::DTRACE_PID, 7_700.0),
            (ProbeCost::FRIDA_JS_CALLBACK, 2_600.0),
        ];
        for (cost, expected) in cases {
            let got = cost.sustainable_calls_per_second(NOTICEABLE).unwrap();
            let error = (got - expected).abs() / expected;
            assert!(
                error < 0.02,
                "{cost:?}: got {got:.0} calls/s, spike published {expected:.0}"
            );
        }
    }

    #[test]
    fn dtrace_costs_about_eight_times_a_compiled_frida_probe() {
        let ratio = ProbeCost::DTRACE_PID.nanos_per_boundary().unwrap()
            / ProbeCost::FRIDA_CMODULE.nanos_per_boundary().unwrap();
        assert!((ratio - 7.7).abs() < 0.2, "ratio was {ratio}");
    }

    #[test]
    fn an_unknown_cost_produces_no_number_rather_than_a_wrong_one() {
        assert_eq!(ProbeCost::UNKNOWN.nanos_per_boundary(), None);
        assert_eq!(ProbeCost::UNKNOWN.sustainable_calls_per_second(0.01), None);
        assert_eq!(
            verdict(ProbeCost::UNKNOWN, 1_000_000.0),
            CostVerdict::Unknown
        );
    }

    #[test]
    fn the_one_megahertz_function_is_reported_as_ruinous() {
        // M0's example: ten cold functions are free, one hot one is not.
        assert_eq!(
            verdict(ProbeCost::FRIDA_CMODULE, 10.0),
            CostVerdict::Negligible
        );
        assert_eq!(
            verdict(ProbeCost::FRIDA_CMODULE, 1_000_000.0),
            CostVerdict::Distorting
        );
        let overhead = ProbeCost::FRIDA_CMODULE.overhead_at(1_000_000.0).unwrap();
        assert!(overhead > 0.16, "1 MHz should cost >16%, got {overhead}");
    }

    #[test]
    fn the_warning_threshold_is_where_the_budget_says_it_is() {
        let cost = ProbeCost::FRIDA_CMODULE;
        let rate = cost.sustainable_calls_per_second(NOTICEABLE).unwrap();
        assert_eq!(verdict(cost, rate * 0.99), CostVerdict::Negligible);
        assert_eq!(verdict(cost, rate * 1.01), CostVerdict::Noticeable);
    }

    #[test]
    fn a_measured_cost_says_so() {
        let c = ProbeCost::measured(91.5);
        assert_eq!(c.source(), CostSource::Measured);
        assert_eq!(c.nanos_per_call(), Some(183.0));
    }
}

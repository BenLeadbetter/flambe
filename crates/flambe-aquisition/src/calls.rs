//! Matching instrumentation events into calls.
//!
//! A [`FunctionEnter`](crate::event::EventKind::FunctionEnter) and its
//! [`FunctionExit`](crate::event::EventKind::FunctionExit) are two events;
//! a [`Call`] is the interval between them. Three things need that interval —
//! per-function statistics, the call tree's exact overlay, and the Gecko
//! exporter's markers — so the matching lives here once rather than three times.
//!
//! # Matching is per thread
//!
//! A single global stack would pair one thread's entry with another thread's
//! return and report interleaved calls as deep recursion, which is exactly the
//! kind of plausible nonsense a profiler must not produce. Each thread gets its
//! own open stack.
//!
//! # A capture sees half-calls, and says so
//!
//! Recording starts and stops while the target is running, so a capture
//! routinely holds a return whose entry it never saw and an entry that had not
//! returned when the capture froze. Neither is a call. They are counted as
//! [`CallMatch::unclosed`] rather than invented, dropped, or attributed to
//! whatever else happened to be open.

use std::collections::BTreeMap;

use rpds::{RedBlackTreeMapSync, VectorSync};

use crate::capture::Capture;
use crate::clock::{DurationNanos, Nanos};
use crate::event::{Event, EventKind};
use crate::intern::FuncId;
use crate::thread::ThreadId;
use crate::window::Window;

/// One complete call: an entry matched with its return.
///
/// Plain old data on the event path — a busy capture holds a lot of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Call {
    pub func: FuncId,
    pub thread: ThreadId,
    pub start: Nanos,
    pub end: Nanos,
    /// How many instrumented calls were already open on this thread when this
    /// one was entered.
    ///
    /// This is nesting among *instrumented* functions only. Uninstrumented
    /// frames in between are invisible to instrumentation, so this is not the
    /// call-stack depth a sampled stack would report.
    pub depth: u16,
}

impl Call {
    pub fn duration(&self) -> DurationNanos {
        self.end.saturating_sub(self.start)
    }
}

/// A half-seen call: an entry with no return, or a return with no entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unclosed {
    pub func: FuncId,
    pub thread: ThreadId,
    /// The timestamp of the half we did see.
    pub at: Nanos,
    pub reason: UnclosedReason,
}

/// Which half of a call went missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnclosedReason {
    /// A return arrived for a function with nothing open on its thread: the
    /// capture began part-way through the call.
    NoEntry,
    /// The capture froze with the call still open.
    NeverReturned,
    /// A return closed a call *below* this one on the stack, so this entry can
    /// never be matched. The target may have `longjmp`'d or thrown, or the
    /// probe may have been removed mid-call.
    Abandoned,
}

/// Every call a window's instrumentation events describe, and every half-call
/// they do not.
#[derive(Debug, Clone, Default)]
pub struct CallMatch {
    /// Complete calls, ordered by start time.
    pub calls: VectorSync<Call>,
    /// Half-seen calls, ordered by the timestamp of the half we saw.
    pub unclosed: VectorSync<Unclosed>,
}

impl CallMatch {
    /// Half-seen calls per function, which is the form
    /// [`FunctionStats`](crate::capture::FunctionStats) reports.
    pub fn unclosed_by_function(&self) -> RedBlackTreeMapSync<FuncId, u64> {
        let mut counts: BTreeMap<FuncId, u64> = BTreeMap::new();
        for u in self.unclosed.iter() {
            *counts.entry(u.func).or_default() += 1;
        }
        counts.into_iter().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.calls.is_empty() && self.unclosed.is_empty()
    }
}

/// Match the instrumentation events a window selects into calls.
///
/// Cost is one sort of the window's instrumentation events plus a linear pass;
/// sampled events are skipped without being copied.
pub fn calls(capture: &Capture, window: &Window) -> CallMatch {
    // The working collections are locals, so they are the fast `std` ones; only
    // the value that leaves is persistent.
    let mut ordered: Vec<Event> = window
        .events(capture)
        .filter(|e| {
            matches!(
                e.kind,
                EventKind::FunctionEnter(_) | EventKind::FunctionExit(_)
            )
        })
        .collect();
    // Stable, so that an entry and an exit stamped in the same nanosecond keep
    // their arrival order — which is the only thing that keeps the nesting
    // readable when a call takes less time than the clock can resolve.
    ordered.sort_by_key(|e| e.timestamp);

    let mut open: BTreeMap<ThreadId, Vec<(FuncId, Nanos)>> = BTreeMap::new();
    let mut calls: Vec<Call> = Vec::new();
    let mut unclosed: Vec<Unclosed> = Vec::new();

    for event in ordered {
        match event.kind {
            EventKind::FunctionEnter(func) => {
                open.entry(event.thread)
                    .or_default()
                    .push((func, event.timestamp));
            }
            EventKind::FunctionExit(func) => {
                let stack = open.entry(event.thread).or_default();
                // The innermost open call of this function is the one that is
                // returning, so recursion pairs correctly.
                match stack.iter().rposition(|(open_func, _)| *open_func == func) {
                    Some(position) => {
                        let (_, entered) = stack.remove(position);
                        // Anything that was above it can never be matched now.
                        for (abandoned, at) in stack.split_off(position) {
                            unclosed.push(Unclosed {
                                func: abandoned,
                                thread: event.thread,
                                at,
                                reason: UnclosedReason::Abandoned,
                            });
                        }
                        calls.push(Call {
                            func,
                            thread: event.thread,
                            start: entered,
                            end: event.timestamp,
                            depth: position.min(u16::MAX as usize) as u16,
                        });
                    }
                    None => unclosed.push(Unclosed {
                        func,
                        thread: event.thread,
                        at: event.timestamp,
                        reason: UnclosedReason::NoEntry,
                    }),
                }
            }
            _ => {}
        }
    }

    for (thread, stack) in open {
        for (func, at) in stack {
            unclosed.push(Unclosed {
                func,
                thread,
                at,
                reason: UnclosedReason::NeverReturned,
            });
        }
    }

    // Calls are produced in return order; publish them in call order, which is
    // what a timeline wants and what makes the output deterministic.
    calls.sort_by_key(|c| (c.start, c.thread, c.depth));
    unclosed.sort_by_key(|u| (u.at, u.thread));

    CallMatch {
        calls: calls.into_iter().collect(),
        unclosed: unclosed.into_iter().collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{CaptureMeta, Recorder};
    use crate::cost::ProbeCost;
    use crate::event::Event;
    use crate::intern::Function;
    use std::sync::Arc;

    fn recorder() -> Recorder {
        Recorder::new(CaptureMeta {
            pid: 1234,
            backend: Arc::from("test"),
            started_at: 0,
            frozen_at: None,
            wall_clock_unix_nanos: None,
            probe_cost: ProbeCost::UNKNOWN,
            instrumented: VectorSync::new_sync(),
        })
    }

    fn func(r: &mut Recorder, name: &str, offset: u64) -> FuncId {
        let tables = r.tables_mut();
        let module = tables.strings.intern("target");
        let name = tables.strings.intern(name);
        tables.functions.intern(Function {
            name,
            raw_name: None,
            module,
            address: Some(0x1000 + offset),
            module_offset: Some(offset),
        })
    }

    fn at(t: Nanos, thread: u32, kind: EventKind) -> Event {
        Event {
            timestamp: t,
            thread: ThreadId(thread),
            cpu: None,
            kind,
        }
    }

    #[test]
    fn nesting_becomes_depth() {
        let mut r = recorder();
        let a = func(&mut r, "A", 0x10);
        let b = func(&mut r, "B", 0x20);
        r.push(at(100, 1, EventKind::FunctionEnter(a)));
        r.push(at(150, 1, EventKind::FunctionEnter(b)));
        r.push(at(200, 1, EventKind::FunctionExit(b)));
        r.push(at(300, 1, EventKind::FunctionExit(a)));
        let capture = r.freeze(400);

        let m = calls(&capture, &Window::all());
        let found: Vec<_> = m.calls.iter().map(|c| (c.func, c.depth)).collect();
        assert_eq!(
            found,
            vec![(a, 0), (b, 1)],
            "ordered by start, not by return"
        );
        assert!(m.unclosed.is_empty());
    }

    #[test]
    fn a_window_excludes_the_calls_outside_it() {
        let mut r = recorder();
        let a = func(&mut r, "A", 0x10);
        r.push(at(100, 1, EventKind::FunctionEnter(a)));
        r.push(at(200, 1, EventKind::FunctionExit(a)));
        r.push(at(5_000, 1, EventKind::FunctionEnter(a)));
        r.push(at(5_100, 1, EventKind::FunctionExit(a)));
        let capture = r.freeze(6_000);

        let m = calls(&capture, &Window::all().between(0, 1_000));
        assert_eq!(m.calls.len(), 1);
        assert_eq!(m.calls.get(0).unwrap().start, 100);
        // The second call is outside the window, not half-seen inside it.
        assert!(m.unclosed.is_empty());
    }

    #[test]
    fn an_abandoned_entry_is_reported_with_its_reason() {
        let mut r = recorder();
        let a = func(&mut r, "A", 0x10);
        let b = func(&mut r, "B", 0x20);
        // B is entered inside A, then A returns without B ever doing so.
        r.push(at(100, 1, EventKind::FunctionEnter(a)));
        r.push(at(150, 1, EventKind::FunctionEnter(b)));
        r.push(at(300, 1, EventKind::FunctionExit(a)));
        let capture = r.freeze(400);

        let m = calls(&capture, &Window::all());
        assert_eq!(m.calls.len(), 1);
        assert_eq!(m.calls.get(0).unwrap().func, a);
        assert_eq!(m.unclosed.len(), 1);
        let u = m.unclosed.get(0).unwrap();
        assert_eq!(u.func, b);
        assert_eq!(u.reason, UnclosedReason::Abandoned);
    }

    #[test]
    fn the_two_halves_a_capture_misses_are_named_differently() {
        let mut r = recorder();
        let a = func(&mut r, "A", 0x10);
        r.push(at(100, 1, EventKind::FunctionExit(a)));
        r.push(at(200, 1, EventKind::FunctionEnter(a)));
        let capture = r.freeze(300);

        let m = calls(&capture, &Window::all());
        assert!(m.calls.is_empty());
        let reasons: Vec<_> = m.unclosed.iter().map(|u| u.reason).collect();
        assert_eq!(
            reasons,
            vec![UnclosedReason::NoEntry, UnclosedReason::NeverReturned]
        );
        assert_eq!(m.unclosed_by_function()[&a], 2);
    }
}

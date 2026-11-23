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

use rpds::VectorSync;

use flambe_flat as flat;

use flat::FlatMap;

use crate::{
    capture::{Capture, CaptureId},
    clock::{DurationNanos, Nanos},
    event::{Event, EventKind},
    intern::FuncId,
    thread::ThreadId,
    window::Window,
};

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
    pub fn unclosed_by_function(&self) -> rpds::RedBlackTreeMapSync<FuncId, u64> {
        let mut counts: FlatMap<FuncId, u64> = FlatMap::default();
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
    let mut pairing = Pairing::default();
    for event in instrumentation(capture, window) {
        match event.kind {
            EventKind::FunctionEnter(func) => pairing.enter(event.thread, func, event.timestamp),
            EventKind::FunctionExit(func) => pairing.exit(event.thread, func, event.timestamp),
            _ => {}
        }
    }
    pairing.finish()
}

/// Entries and returns being paired into calls, a thread's open calls at a
/// time.
#[derive(Default)]
struct Pairing {
    open: FlatMap<ThreadId, Vec<(FuncId, Nanos)>>,
    calls: Vec<Call>,
    unclosed: Vec<Unclosed>,
}

impl Pairing {
    fn enter(&mut self, thread: ThreadId, func: FuncId, at: Nanos) {
        self.open.entry(thread).or_default().push((func, at));
    }

    /// Close the innermost open call of `func`, which is the one returning, so
    /// recursion pairs correctly. Anything above it can never be matched now.
    fn exit(&mut self, thread: ThreadId, func: FuncId, at: Nanos) {
        let stack = self.open.entry(thread).or_default();
        let Some(position) = stack.iter().rposition(|(open, _)| *open == func) else {
            self.unclosed.push(Unclosed {
                func,
                thread,
                at,
                reason: UnclosedReason::NoEntry,
            });
            return;
        };
        let (_, entered) = stack.remove(position);
        for (abandoned, at) in stack.split_off(position) {
            self.unclosed.push(Unclosed {
                func: abandoned,
                thread,
                at,
                reason: UnclosedReason::Abandoned,
            });
        }
        self.calls.push(Call {
            func,
            thread,
            start: entered,
            end: at,
            depth: position.min(u16::MAX as usize) as u16,
        });
    }

    /// The calls, in call order, and everything left open as never returning.
    fn finish(mut self) -> CallMatch {
        for (thread, stack) in self.open {
            for (func, at) in stack {
                self.unclosed.push(Unclosed {
                    func,
                    thread,
                    at,
                    reason: UnclosedReason::NeverReturned,
                });
            }
        }
        // Calls are produced in return order; publish them in call order, which
        // is what a timeline wants and what makes the output deterministic.
        self.calls.sort_by_key(|c| (c.start, c.thread, c.depth));
        self.unclosed.sort_by_key(|u| (u.at, u.thread));
        CallMatch {
            calls: self.calls.into_iter().collect(),
            unclosed: self.unclosed.into_iter().collect(),
        }
    }
}

/// The instrumentation events a window selects, in time order.
fn instrumentation(capture: &Capture, window: &Window) -> Vec<Event> {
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
    ordered
}

/// Which ends of an [`Interval`] the capture did not see.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Open {
    /// The call was already running when the window began.
    pub left: bool,
    /// The call had not returned when the window ended, or never will (see
    /// [`UnclosedReason::Abandoned`]).
    pub right: bool,
}

/// A call as a span of time on its thread, including the half-seen ones.
///
/// Where [`Call`] is only a call seen whole, an interval is anything a
/// timeline should draw. A missing end is taken from the window's edge (or,
/// for an abandoned call, from the return that abandoned it) and flagged in
/// [`Interval::open`], so it is never drawn as a complete call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interval {
    pub func: FuncId,
    pub thread: ThreadId,
    pub start: Nanos,
    pub end: Nanos,
    /// Nesting among instrumented calls, as [`Call::depth`].
    pub depth: u16,
    pub open: Open,
}

impl Interval {
    /// As drawn: up to the window's edge where an end is open.
    pub fn duration(&self) -> DurationNanos {
        self.end.saturating_sub(self.start)
    }
}

/// Every instrumented call a window holds, half-seen ones included, as
/// [`intervals`] builds them.
///
/// Compares by provenance, `(capture id, generation, window)`, as
/// [`CallTree`](crate::calltree::CallTree) does: it is held where uniflow
/// compares it on every model change, and a derived `PartialEq` would walk
/// every call.
#[derive(Debug, Clone)]
pub struct Intervals {
    /// Ordered by start time.
    intervals: VectorSync<Interval>,
    /// The threads that have intervals, in the window's thread order.
    threads: VectorSync<ThreadId>,
    provenance: Provenance,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Provenance {
    capture: CaptureId,
    generation: u64,
    window: Window,
}

/// Identity comparison, on purpose. See [`Intervals`].
impl PartialEq for Intervals {
    fn eq(&self, other: &Self) -> bool {
        self.provenance == other.provenance
    }
}

impl Eq for Intervals {}

impl Intervals {
    pub fn iter(&self) -> impl Iterator<Item = &Interval> {
        self.intervals.iter()
    }

    pub fn len(&self) -> usize {
        self.intervals.len()
    }

    pub fn is_empty(&self) -> bool {
        self.intervals.is_empty()
    }

    /// The threads that have intervals, in the window's thread order.
    pub fn threads(&self) -> impl Iterator<Item = ThreadId> + '_ {
        self.threads.iter().copied()
    }
}

/// Match the instrumentation events a window selects into intervals, keeping
/// the half-seen calls that [`calls`] reports only as [`Unclosed`].
///
/// - **A return with no entry** was a call already running when the window
///   began. It starts at the window's start, open on the left, and the calls
///   it made sit one level deeper, as they did on the stack. (To know that,
///   each thread's returns are matched once to find these calls, which then
///   seed that thread's stack for the second pass.)
/// - **An entry that never returned** ends at the window's end, open on the
///   right.
/// - **An abandoned entry** ends at the return that abandoned it, open on the
///   right.
///
/// ```
/// # use std::sync::Arc;
/// # use rpds::VectorSync;
/// # use flambe_acquisition::{CaptureMeta, Event, EventKind, Function, ProbeCost, Recorder, RunState, ThreadId};
/// use flambe_acquisition::{Open, Window, intervals};
///
/// # let mut r = Recorder::new(CaptureMeta {
/// #     pid: 1, backend: Arc::from("test"), started_at: 0, frozen_at: None,
/// #     wall_clock_unix_nanos: None, probe_cost: ProbeCost::UNKNOWN,
/// #     instrumented: VectorSync::new_sync(),
/// # });
/// # let mut func = |name: &str, offset: u64| {
/// #     let t = r.tables_mut();
/// #     let (module, name) = (t.strings.intern("target"), t.strings.intern(name));
/// #     t.functions.intern(Function {
/// #         name, raw_name: None, module, address: Some(offset), module_offset: Some(offset),
/// #     })
/// # };
/// # let (a, b, c) = (func("A", 0x10), func("B", 0x20), func("C", 0x30));
/// # let at = |timestamp, kind| Event { timestamp, thread: ThreadId(1), cpu: None, kind };
/// // The window opens inside A. B runs inside it, then A returns, then C is
/// // entered and is still running when the window closes at 500.
/// r.push(at(100, EventKind::FunctionEnter(b)));
/// r.push(at(200, EventKind::FunctionExit(b)));
/// r.push(at(300, EventKind::FunctionExit(a)));
/// r.push(at(400, EventKind::FunctionEnter(c)));
/// r.push(at(500, EventKind::ThreadSwitch { state: RunState::Running }));
/// let capture = r.freeze(500);
///
/// let found: Vec<_> = intervals(&capture, &Window::all())
///     .iter()
///     .map(|i| (i.func, i.start, i.end, i.depth, i.open))
///     .collect();
/// let shut = Open::default();
/// let left = Open { left: true, right: false };
/// let right = Open { left: false, right: true };
/// assert_eq!(found, [
///     (a, 100, 300, 0, left),  // from the window's start, with B inside it
///     (b, 100, 200, 1, shut),
///     (c, 400, 500, 0, right), // to the window's end
/// ]);
/// ```
pub fn intervals(capture: &Capture, window: &Window) -> Intervals {
    let provenance = Provenance {
        capture: capture.id(),
        generation: capture.generation(),
        window: window.clone(),
    };
    let Some((from, to)) = window.resolved_range(capture) else {
        return Intervals {
            intervals: VectorSync::new_sync(),
            threads: VectorSync::new_sync(),
            provenance,
        };
    };
    let ordered = instrumentation(capture, window);
    let open = open_at_start(&ordered, from);
    let mut found = paired_intervals(ordered, open, to);
    found.sort_by_key(|i| (i.start, i.thread, i.depth));
    let threads = window
        .threads(capture)
        .filter(|t| found.iter().any(|i| i.thread == *t))
        .collect();
    Intervals {
        intervals: found.into_iter().collect(),
        threads,
        provenance,
    }
}

/// A call open on a thread's stack while intervals are paired.
struct Frame {
    func: FuncId,
    start: Nanos,
    /// Entered before the window began, so the interval starts at its edge.
    left: bool,
}

/// The first pass: each thread's stack as the window opens, bottom first, every
/// frame starting at `from`.
///
/// A return that matches nothing on its thread's stack was entered before the
/// window began. Those returns come innermost first, so reversed they are the
/// bottom of the stack at the window's start.
fn open_at_start(ordered: &[Event], from: Nanos) -> FlatMap<ThreadId, Vec<Frame>> {
    let mut seeds: FlatMap<ThreadId, Vec<FuncId>> = FlatMap::default();
    let mut open: FlatMap<ThreadId, Vec<FuncId>> = FlatMap::default();
    for event in ordered {
        match event.kind {
            EventKind::FunctionEnter(func) => open.entry(event.thread).or_default().push(func),
            EventKind::FunctionExit(func) => {
                let stack = open.entry(event.thread).or_default();
                match stack.iter().rposition(|f| *f == func) {
                    Some(position) => stack.truncate(position),
                    // The seed sits below everything open, so its return
                    // abandons all of it, as the second pass does.
                    None => {
                        stack.clear();
                        seeds.entry(event.thread).or_default().push(func);
                    }
                }
            }
            _ => {}
        }
    }
    seeds
        .into_iter()
        .map(|(thread, funcs)| {
            let stack = funcs
                .into_iter()
                .rev()
                .map(|func| Frame {
                    func,
                    start: from,
                    left: true,
                })
                .collect();
            (thread, stack)
        })
        .collect()
}

/// The second pass: pair `ordered` into intervals on top of the stacks `open`
/// at the window's start, and close what is still open at `to`.
fn paired_intervals(
    ordered: Vec<Event>,
    mut open: FlatMap<ThreadId, Vec<Frame>>,
    to: Nanos,
) -> Vec<Interval> {
    let mut found: Vec<Interval> = Vec::new();
    let depth = |position: usize| position.min(u16::MAX as usize) as u16;
    for event in ordered {
        match event.kind {
            EventKind::FunctionEnter(func) => open.entry(event.thread).or_default().push(Frame {
                func,
                start: event.timestamp,
                left: false,
            }),
            EventKind::FunctionExit(func) => {
                let stack = open.entry(event.thread).or_default();
                // Every return matches now, since the first pass seeded the
                // ones that had no entry. A miss would mean the two passes
                // disagree, so it is skipped rather than invented.
                let Some(position) = stack.iter().rposition(|f| f.func == func) else {
                    continue;
                };
                for (above, frame) in stack.drain(position..).enumerate() {
                    found.push(Interval {
                        func: frame.func,
                        thread: event.thread,
                        start: frame.start,
                        end: event.timestamp,
                        depth: depth(position + above),
                        open: Open {
                            left: frame.left,
                            right: above > 0,
                        },
                    });
                }
            }
            _ => {}
        }
    }
    for (thread, stack) in open {
        for (position, frame) in stack.into_iter().enumerate() {
            found.push(Interval {
                func: frame.func,
                thread,
                start: frame.start,
                end: to,
                depth: depth(position),
                open: Open {
                    left: frame.left,
                    right: true,
                },
            });
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        capture::{CaptureMeta, Recorder},
        cost::ProbeCost,
        event::Event,
        intern::Function,
    };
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

    fn spans(m: &Intervals) -> Vec<(FuncId, u32, Nanos, Nanos, u16, bool, bool)> {
        m.iter()
            .map(|i| {
                (
                    i.func,
                    i.thread.0,
                    i.start,
                    i.end,
                    i.depth,
                    i.open.left,
                    i.open.right,
                )
            })
            .collect()
    }

    #[test]
    fn an_abandoned_interval_ends_where_its_caller_returned() {
        let mut r = recorder();
        let a = func(&mut r, "A", 0x10);
        let b = func(&mut r, "B", 0x20);
        r.push(at(100, 1, EventKind::FunctionEnter(a)));
        r.push(at(150, 1, EventKind::FunctionEnter(b)));
        r.push(at(300, 1, EventKind::FunctionExit(a)));
        let capture = r.freeze(400);

        assert_eq!(
            spans(&intervals(&capture, &Window::all())),
            vec![
                (a, 1, 100, 300, 0, false, false),
                (b, 1, 150, 300, 1, false, true),
            ]
        );
    }

    #[test]
    fn each_thread_is_seeded_and_matched_on_its_own() {
        let mut r = recorder();
        let a = func(&mut r, "A", 0x10);
        let b = func(&mut r, "B", 0x20);
        // Thread 1 is inside A when the window opens; thread 2 is not.
        r.push(at(100, 2, EventKind::FunctionEnter(b)));
        r.push(at(150, 1, EventKind::FunctionEnter(b)));
        r.push(at(200, 1, EventKind::FunctionExit(b)));
        r.push(at(250, 2, EventKind::FunctionExit(b)));
        r.push(at(300, 1, EventKind::FunctionExit(a)));
        let capture = r.freeze(400);

        let found = intervals(&capture, &Window::all());
        assert_eq!(
            spans(&found),
            vec![
                (a, 1, 100, 300, 0, true, false),
                (b, 2, 100, 250, 0, false, false),
                (b, 1, 150, 200, 1, false, false),
            ]
        );
        assert_eq!(found.threads().count(), 2);
    }

    #[test]
    fn a_return_with_no_entry_abandons_what_is_open_and_later_returns_still_count() {
        let mut r = recorder();
        let a = func(&mut r, "A", 0x10);
        let b = func(&mut r, "B", 0x20);
        // B is entered, then A returns with no entry: A was below B, so B is
        // abandoned there. B's own return later is a call already running
        // when the window began, not a return to drop.
        r.push(at(100, 1, EventKind::FunctionEnter(b)));
        r.push(at(200, 1, EventKind::FunctionExit(a)));
        r.push(at(300, 1, EventKind::FunctionExit(b)));
        let capture = r.freeze(400);

        assert_eq!(
            spans(&intervals(&capture, &Window::all())),
            vec![
                (b, 1, 100, 300, 0, true, false),
                (a, 1, 100, 200, 1, true, false),
                (b, 1, 100, 200, 2, false, true),
            ]
        );
    }

    #[test]
    fn recursion_open_at_the_start_seeds_both_frames() {
        let mut r = recorder();
        let a = func(&mut r, "A", 0x10);
        r.push(at(100, 1, EventKind::FunctionExit(a)));
        r.push(at(200, 1, EventKind::FunctionExit(a)));
        let capture = r.freeze(300);

        assert_eq!(
            spans(&intervals(&capture, &Window::all())),
            vec![
                (a, 1, 100, 200, 0, true, false),
                (a, 1, 100, 100, 1, true, false),
            ]
        );
    }

    #[test]
    fn a_window_cuts_calls_at_its_edges() {
        let mut r = recorder();
        let a = func(&mut r, "A", 0x10);
        r.push(at(100, 1, EventKind::FunctionEnter(a)));
        r.push(at(900, 1, EventKind::FunctionExit(a)));
        let capture = r.freeze(1_000);

        let found = intervals(&capture, &Window::all().between(200, 800));
        assert!(found.is_empty(), "neither half is inside the window");
        let found = intervals(&capture, &Window::all().between(50, 800));
        assert_eq!(spans(&found), vec![(a, 1, 100, 800, 0, false, true)]);
    }

    #[test]
    fn intervals_compare_by_what_they_were_built_from() {
        let mut r = recorder();
        let a = func(&mut r, "A", 0x10);
        r.push(at(100, 1, EventKind::FunctionEnter(a)));
        let first = r.snapshot();
        r.push(at(200, 1, EventKind::FunctionExit(a)));
        let second = r.snapshot();

        let all = Window::all();
        assert_eq!(intervals(&first, &all), intervals(&first, &all));
        assert_ne!(intervals(&first, &all), intervals(&second, &all));
        assert_ne!(
            intervals(&second, &all),
            intervals(&second, &all.clone().between(0, 150))
        );
    }
}

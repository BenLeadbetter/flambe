//! Moving from one instrumented call to the next, the way the flame chart
//! lays them out: along a row, up to the caller, down to a callee, and across
//! the bands of threads.
//!
//! A [`CallRef`] names a call by its place in a [`CallIndex`]: a thread, a
//! depth and a position in that row. Positions are stable in a frozen
//! capture, which is the only one a call can be selected in.

use serde::Serialize;

use crate::callindex::{CallIndex, CallRow, Slot};
use crate::clock::Nanos;
use crate::thread::ThreadId;

/// One call in a capture's [`CallIndex`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct CallRef {
    pub thread: ThreadId,
    /// Depth of nesting, outermost `0`, as the flame chart's rows count it.
    pub depth: usize,
    /// Position in the row, in time order.
    pub index: usize,
}

/// Which way to move from a call, as it is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The call before, on the same row.
    Left,
    /// The call after, on the same row.
    Right,
    /// The caller. From a band's outermost row, the band above.
    Up,
    /// The first callee. With none, the band below.
    Down,
}

impl CallIndex {
    /// The call `at` names, if it is in this index.
    pub fn call(&self, at: CallRef) -> Option<&Slot> {
        self.thread(at.thread)?.rows().nth(at.depth)?.get(at.index)
    }

    /// The call one `step` from `from`, with `threads` the bands' order, top
    /// to bottom. `None` when there is nowhere to go that way.
    ///
    /// With no call to start from, or one this index does not hold, any step
    /// selects the first call of the first band.
    ///
    /// Crossing into another band lands on the call nearest in time:
    /// going up, on the deepest call running at that instant, and going
    /// down, on the outermost.
    ///
    /// ```
    /// # use std::sync::Arc;
    /// # use rpds::VectorSync;
    /// # use flambe_aquisition::{CaptureMeta, Event, EventKind, Function, ProbeCost, Recorder};
    /// use flambe_aquisition::{CallRef, Step, ThreadId};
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
    /// # let on = |thread, timestamp, kind| Event { timestamp, thread: ThreadId(thread), cpu: None, kind };
    /// // Thread 1: A calls B, then A runs again and calls nothing.
    /// // Thread 2: C, while B runs.
    /// for (thread, at, kind) in [
    ///     (1, 100, EventKind::FunctionEnter(a)),
    ///     (1, 200, EventKind::FunctionEnter(b)),
    ///     (2, 250, EventKind::FunctionEnter(c)),
    ///     (1, 300, EventKind::FunctionExit(b)),
    ///     (2, 350, EventKind::FunctionExit(c)),
    ///     (1, 400, EventKind::FunctionExit(a)),
    ///     (1, 500, EventKind::FunctionEnter(a)),
    ///     (1, 600, EventKind::FunctionExit(a)),
    /// ] {
    ///     r.push(on(thread, at, kind));
    /// }
    /// let capture = r.freeze(1000);
    /// let calls = capture.calls();
    /// let bands = [ThreadId(1), ThreadId(2)];
    /// let at = |thread, depth, index| CallRef { thread: ThreadId(thread), depth, index };
    /// let step = |from, step| calls.step(&bands, from, step);
    ///
    /// // Nothing selected: any step starts at the first call of the first band.
    /// assert_eq!(step(None, Step::Right), Some(at(1, 0, 0)));
    /// // So does one from a call this capture does not hold.
    /// assert_eq!(step(Some(at(9, 0, 0)), Step::Up), Some(at(1, 0, 0)));
    /// // Along the row, and no further than its ends.
    /// assert_eq!(step(Some(at(1, 0, 0)), Step::Right), Some(at(1, 0, 1)));
    /// assert_eq!(step(Some(at(1, 0, 1)), Step::Right), None);
    /// assert_eq!(step(Some(at(1, 0, 0)), Step::Left), None);
    /// // Down to the callee B, and back up to its caller.
    /// assert_eq!(step(Some(at(1, 0, 0)), Step::Down), Some(at(1, 1, 0)));
    /// assert_eq!(step(Some(at(1, 1, 0)), Step::Up), Some(at(1, 0, 0)));
    /// // B calls nothing, so down is the next band: C, which ran at the time.
    /// assert_eq!(step(Some(at(1, 1, 0)), Step::Down), Some(at(2, 0, 0)));
    /// // Up from C lands on the deepest call running when C began: B.
    /// assert_eq!(step(Some(at(2, 0, 0)), Step::Up), Some(at(1, 1, 0)));
    /// // Nothing above the first band or below the last.
    /// assert_eq!(step(Some(at(1, 0, 0)), Step::Up), None);
    /// assert_eq!(step(Some(at(2, 0, 0)), Step::Down), None);
    /// ```
    pub fn step(&self, threads: &[ThreadId], from: Option<CallRef>, step: Step) -> Option<CallRef> {
        let Some((from, slot)) = from.and_then(|at| Some((at, *self.call(at)?))) else {
            return threads.iter().find_map(|&thread| self.outermost(thread, 0));
        };
        let row = |depth| self.thread(from.thread)?.rows().nth(depth);
        let at = |depth, index| CallRef {
            thread: from.thread,
            depth,
            index,
        };
        let band = threads.iter().position(|&t| t == from.thread);
        match step {
            Step::Left => from.index.checked_sub(1).map(|index| at(from.depth, index)),
            Step::Right => {
                let index = from.index + 1;
                (index < row(from.depth)?.len()).then(|| at(from.depth, index))
            }
            Step::Up => match from.depth.checked_sub(1) {
                Some(depth) => nearest(row(depth)?, slot.start).map(|index| at(depth, index)),
                None => {
                    let above = threads.get(band?.checked_sub(1)?)?;
                    self.deepest(*above, slot.start)
                }
            },
            Step::Down => {
                let callee = row(from.depth + 1).and_then(|row| {
                    let index = row.search(0, |s| s.start < slot.start);
                    let first = row.get(index)?;
                    (first.start <= slot.end).then(|| at(from.depth + 1, index))
                });
                callee.or_else(|| {
                    threads[band? + 1..]
                        .iter()
                        .find_map(|&below| self.outermost(below, slot.start))
                })
            }
        }
    }

    /// The outermost call on `thread` nearest to `time`.
    fn outermost(&self, thread: ThreadId, time: Nanos) -> Option<CallRef> {
        let (depth, index) = self
            .thread(thread)?
            .rows()
            .enumerate()
            .find_map(|(depth, row)| Some((depth, nearest(row, time)?)))?;
        Some(CallRef {
            thread,
            depth,
            index,
        })
    }

    /// The deepest call on `thread` running at `time`, or the outermost call
    /// nearest to it if none is.
    fn deepest(&self, thread: ThreadId, time: Nanos) -> Option<CallRef> {
        let rows: Vec<&CallRow> = self.thread(thread)?.rows().collect();
        let running = rows.iter().enumerate().rev().find_map(|(depth, row)| {
            let index = row.search(0, |s| s.end < time);
            (row.get(index)?.start <= time).then_some(CallRef {
                thread,
                depth,
                index,
            })
        });
        running.or_else(|| self.outermost(thread, time))
    }
}

/// The call on `row` running at `time`, or else the one closest to it.
fn nearest(row: &CallRow, time: Nanos) -> Option<usize> {
    // NOTE: calls on a row do not overlap, so they are ordered by end too:
    // the first that ends at or after `time` is running then, or after it.
    let after = row.search(0, |s| s.end < time);
    let later = row
        .get(after)
        .map(|s| (after, s.start.saturating_sub(time)));
    let earlier = after
        .checked_sub(1)
        .and_then(|i| Some((i, time.saturating_sub(row.get(i)?.end))));
    match (earlier, later) {
        (Some((i, gap)), Some((_, later))) if gap < later => Some(i),
        (_, Some((i, _))) | (Some((i, _)), None) => Some(i),
        (None, None) => None,
    }
}

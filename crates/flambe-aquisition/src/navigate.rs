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

/// Columns of time, as the flame chart lays them out: column `k` covers
/// `[origin + k·width, origin + (k + 1)·width)`. A step along a row moves to
/// another column, so at a coarse zoom it skips the calls that share one.
///
/// The grid runs on past what is on screen, so a step off the edge of the
/// view still has a column to go to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Grid {
    pub origin: Nanos,
    pub width: Nanos,
}

impl Grid {
    /// A column per call: a step along a row moves exactly one call.
    pub const EXACT: Grid = Grid {
        origin: 0,
        width: 1,
    };

    /// The first instant of the column `at` is in. An instant before the
    /// origin, such as a half-seen call's open start, is in the first column.
    pub fn floor(&self, at: Nanos) -> Nanos {
        let width = self.width.max(1);
        self.origin + at.saturating_sub(self.origin) / width * width
    }

    /// The first instant of the column after the one `at` is in.
    pub fn next(&self, at: Nanos) -> Nanos {
        self.floor(at).saturating_add(self.width.max(1))
    }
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
    /// Along a row, a step moves a column of `grid`: right, to the first call
    /// that starts in a later column; left, to the first call of the nearest
    /// earlier column that has a call starting in it. With [`Grid::EXACT`] it
    /// moves one call.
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
    /// use flambe_aquisition::{CallRef, Grid, Step, ThreadId};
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
    /// let step = |from, step| calls.step(&bands, from, step, Grid::EXACT);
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
    ///
    /// On a coarser grid, the calls that share a column are passed over:
    ///
    /// ```
    /// # use std::sync::Arc;
    /// # use rpds::VectorSync;
    /// # use flambe_aquisition::{CaptureMeta, Event, EventKind, Function, ProbeCost, Recorder};
    /// use flambe_aquisition::{CallRef, Grid, Step, ThreadId};
    ///
    /// # let mut r = Recorder::new(CaptureMeta {
    /// #     pid: 1, backend: Arc::from("test"), started_at: 0, frozen_at: None,
    /// #     wall_clock_unix_nanos: None, probe_cost: ProbeCost::UNKNOWN,
    /// #     instrumented: VectorSync::new_sync(),
    /// # });
    /// # let a = {
    /// #     let t = r.tables_mut();
    /// #     let (module, name) = (t.strings.intern("target"), t.strings.intern("A"));
    /// #     t.functions.intern(Function {
    /// #         name, raw_name: None, module, address: Some(0x10), module_offset: Some(0x10),
    /// #     })
    /// # };
    /// # let on = |timestamp, kind| Event { timestamp, thread: ThreadId(1), cpu: None, kind };
    /// // Calls of A starting at 100, 110, 120 (one column of 100 ns), then 250,
    /// // then 400 and 420: the columns from 100, 200 and 400. The one from
    /// // 300 has none.
    /// for start in [100, 110, 120, 250, 400, 420] {
    ///     r.push(on(start, EventKind::FunctionEnter(a)));
    ///     r.push(on(start + 5, EventKind::FunctionExit(a)));
    /// }
    /// let capture = r.freeze(1000);
    /// let calls = capture.calls();
    /// let grid = Grid { origin: 0, width: 100 };
    /// let at = |index| CallRef { thread: ThreadId(1), depth: 0, index };
    /// let step = |from, step| calls.step(&[ThreadId(1)], Some(at(from)), step, grid);
    ///
    /// // Right passes over the rest of the first column.
    /// assert_eq!(step(0, Step::Right), Some(at(3)));
    /// assert_eq!(step(1, Step::Right), Some(at(3)));
    /// // And over the empty column, to the first call of the next.
    /// assert_eq!(step(3, Step::Right), Some(at(4)));
    /// assert_eq!(step(4, Step::Right), None);
    /// // Left lands on the first call of the column before.
    /// assert_eq!(step(5, Step::Left), Some(at(3)));
    /// assert_eq!(step(3, Step::Left), Some(at(0)));
    /// assert_eq!(step(2, Step::Left), None);
    /// ```
    pub fn step(
        &self,
        threads: &[ThreadId],
        from: Option<CallRef>,
        step: Step,
        grid: Grid,
    ) -> Option<CallRef> {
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
        // NOTE: calls on a row can start at the same instant (a call that
        // returns at once, then the next), so one per call is not left to the
        // search over columns of a nanosecond.
        let exact = grid.width <= 1;
        match step {
            Step::Left if exact => from.index.checked_sub(1).map(|index| at(from.depth, index)),
            Step::Right if exact => {
                let index = from.index + 1;
                (index < row(from.depth)?.len()).then(|| at(from.depth, index))
            }
            Step::Left => {
                let row = row(from.depth)?;
                let column = grid.floor(slot.start);
                let before = row.search(0, |s| s.start < column).checked_sub(1)?;
                let column = grid.floor(row.get(before)?.start);
                Some(at(from.depth, row.search(0, |s| s.start < column)))
            }
            Step::Right => {
                let row = row(from.depth)?;
                let next = grid.next(slot.start);
                let index = row.search(from.index + 1, |s| s.start < next);
                (index < row.len()).then(|| at(from.depth, index))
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

    /// The call to start from when the selection is not in `view`, a range of
    /// time: the call nearest the middle of it on `from`'s row, or else the
    /// outermost call nearest it on the first band in `threads` that has one
    /// in view. When nothing is in view, the first of those that there is.
    ///
    /// ```
    /// # use std::sync::Arc;
    /// # use rpds::VectorSync;
    /// # use flambe_aquisition::{CaptureMeta, Event, EventKind, Function, ProbeCost, Recorder};
    /// use flambe_aquisition::{CallRef, ThreadId};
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
    /// # let (a, b) = (func("A", 0x10), func("B", 0x20));
    /// # let on = |timestamp, kind| Event { timestamp, thread: ThreadId(1), cpu: None, kind };
    /// // A at 0–100, 200–300 and 400–500; B inside the first A only.
    /// for (at, kind) in [
    ///     (0, EventKind::FunctionEnter(a)),
    ///     (10, EventKind::FunctionEnter(b)),
    ///     (20, EventKind::FunctionExit(b)),
    ///     (100, EventKind::FunctionExit(a)),
    ///     (200, EventKind::FunctionEnter(a)),
    ///     (300, EventKind::FunctionExit(a)),
    ///     (400, EventKind::FunctionEnter(a)),
    ///     (500, EventKind::FunctionExit(a)),
    /// ] {
    ///     r.push(on(at, kind));
    /// }
    /// let capture = r.freeze(1000);
    /// let calls = capture.calls();
    /// let bands = [ThreadId(1)];
    /// let at = |depth, index| CallRef { thread: ThreadId(1), depth, index };
    ///
    /// // Nothing selected: the outermost call in the middle of the view.
    /// assert_eq!(calls.near(&bands, None, (150, 350)), Some(at(0, 1)));
    /// // On the selected call's row when that has a call in view.
    /// assert_eq!(calls.near(&bands, Some(at(0, 0)), (350, 550)), Some(at(0, 2)));
    /// // B's row has nothing in view, so the outermost call instead.
    /// assert_eq!(calls.near(&bands, Some(at(1, 0)), (350, 550)), Some(at(0, 2)));
    /// // Nothing in view at all: still the call nearest it.
    /// assert_eq!(calls.near(&bands, Some(at(1, 0)), (600, 900)), Some(at(1, 0)));
    /// ```
    pub fn near(
        &self,
        threads: &[ThreadId],
        from: Option<CallRef>,
        (first, last): (Nanos, Nanos),
    ) -> Option<CallRef> {
        let middle = first + (last.saturating_sub(first)) / 2;
        let on_row = from.and_then(|at| {
            let row = self.thread(at.thread)?.rows().nth(at.depth)?;
            Some(CallRef {
                index: nearest(row, middle)?,
                ..at
            })
        });
        let mut candidates = on_row
            .into_iter()
            .chain(threads.iter().filter_map(|&t| self.outermost(t, middle)));
        let in_view = |at: &CallRef| {
            self.call(*at)
                .is_some_and(|s| s.start <= last && s.end >= first)
        };
        let first_one = candidates.next()?;
        if in_view(&first_one) {
            return Some(first_one);
        }
        Some(candidates.find(in_view).unwrap_or(first_one))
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

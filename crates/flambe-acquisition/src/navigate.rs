//! Moving from one instrumented call to the next, the way the flame chart
//! lays them out: along a row, up to the caller, down to a callee, and across
//! the bands of threads.
//!
//! A [`CallRef`] names a call by its place in a [`CallIndex`]: a thread, a
//! depth and a position in that row. Positions are stable in a frozen
//! capture, which is the only one a call can be selected in.

use crate::{
    callindex::{CallIndex, CallRow, Slot},
    clock::Nanos,
    thread::ThreadId,
};

/// One call in a capture's [`CallIndex`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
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
    /// Along a row, a step moves to the next thing the flame chart draws on
    /// `grid`: a call across columns, drawn by name, or a column of calls too
    /// short to cross one, where it lands on the first. A short call drawn
    /// over by a call by name is passed over for that call, as it cannot be
    /// seen. With [`Grid::EXACT`] it moves one call.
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
    /// # use flambe_acquisition::{CaptureMeta, Event, EventKind, Function, ProbeCost, Recorder};
    /// use flambe_acquisition::{CallRef, Grid, Step, ThreadId};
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
    /// // Along the row, down to the callee B, and down again into the next
    /// // band: C, which ran at the time.
    /// assert_eq!(step(Some(at(1, 0, 0)), Step::Right), Some(at(1, 0, 1)));
    /// assert_eq!(step(Some(at(1, 0, 0)), Step::Down), Some(at(1, 1, 0)));
    /// assert_eq!(step(Some(at(1, 1, 0)), Step::Down), Some(at(2, 0, 0)));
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
        // Calls on a row can start at the same instant (a call that
        // returns at once, then the next), so one per call is not left to the
        // search over columns of a nanosecond.
        let exact = grid.width <= 1;
        match step {
            Step::Left if exact => from.index.checked_sub(1).map(|index| at(from.depth, index)),
            Step::Right if exact => {
                let index = from.index + 1;
                (index < row(from.depth)?.len()).then(|| at(from.depth, index))
            }
            // NOTE: these follow `flame::lay_out` and `flame::spans`, which
            // draw a call across columns over the short calls it shares a
            // column with. A step that landed on a hidden short call would
            // pass over the call drawn there on its next step.
            Step::Left => {
                let row = row(from.depth)?;
                // The calls before this one in its first column are hidden.
                let column = grid.floor(slot.start);
                let before = row.search(0, |s| s.start < column).checked_sub(1)?;
                let prev = row.get(before)?;
                if drawn_by_name(grid, prev) {
                    return Some(at(from.depth, before));
                }
                // A column of short calls, unless the call before them ends
                // across it.
                let column = grid.floor(prev.start);
                let first = row.search(0, |s| s.start < column);
                let covering = first.checked_sub(1).filter(|&index| {
                    row.get(index)
                        .is_some_and(|s| drawn_by_name(grid, s) && grid.floor(s.end) == column)
                });
                Some(at(from.depth, covering.unwrap_or(first)))
            }
            Step::Right => {
                let row = row(from.depth)?;
                let next = grid.next(slot.end);
                let after = row.search(from.index + 1, |s| s.start < next);
                // The calls after this one in its last column are hidden, but
                // for the last, when it runs on into later columns.
                let last = after.checked_sub(1).filter(|&index| index > from.index);
                if let Some(last) =
                    last.filter(|&index| row.get(index).is_some_and(|s| drawn_by_name(grid, s)))
                {
                    return Some(at(from.depth, last));
                }
                // The call drawn in the next column with one starting in it.
                let first = row.get(after)?;
                let next = grid.next(first.start);
                let last = row.search(after, |s| s.start < next) - 1;
                let named = row.get(last).is_some_and(|s| drawn_by_name(grid, s));
                Some(at(from.depth, if named { last } else { after }))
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

/// Whether the flame chart draws `slot` by name on `grid`: it crosses from one
/// column into another, or the capture cut it. Any other call is counted into
/// its column's run of short calls.
fn drawn_by_name(grid: Grid, slot: &Slot) -> bool {
    slot.open.left || slot.open.right || grid.floor(slot.end) > grid.floor(slot.start)
}

/// The call on `row` running at `time`, or else the one closest to it.
fn nearest(row: &CallRow, time: Nanos) -> Option<usize> {
    // Calls on a row do not overlap, so they are ordered by end too:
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        capture::{Capture, CaptureMeta, Recorder},
        cost::ProbeCost,
        event::{Event, EventKind},
        intern::{FuncId, Function},
    };
    use rpds::VectorSync;
    use std::sync::Arc;

    fn recorder() -> Recorder {
        Recorder::new(CaptureMeta {
            pid: 1,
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
            address: Some(offset),
            module_offset: Some(offset),
        })
    }

    fn on(thread: u32, timestamp: Nanos, kind: EventKind) -> Event {
        Event {
            timestamp,
            thread: ThreadId(thread),
            cpu: None,
            kind,
        }
    }

    fn at(thread: u32, depth: usize, index: usize) -> CallRef {
        CallRef {
            thread: ThreadId(thread),
            depth,
            index,
        }
    }

    /// Calls of one function on thread 1, at depth 0, each `(start, end)`.
    fn row_of(calls: &[(Nanos, Nanos)]) -> Arc<Capture> {
        let mut r = recorder();
        let a = func(&mut r, "A", 0x10);
        for &(start, end) in calls {
            r.push(on(1, start, EventKind::FunctionEnter(a)));
            r.push(on(1, end, EventKind::FunctionExit(a)));
        }
        r.freeze(1000)
    }

    /// Thread 1: A calls B, then A runs again and calls nothing.
    /// Thread 2: C, while B runs.
    fn two_bands() -> Arc<Capture> {
        let mut r = recorder();
        let (a, b, c) = (
            func(&mut r, "A", 0x10),
            func(&mut r, "B", 0x20),
            func(&mut r, "C", 0x30),
        );
        for (thread, timestamp, kind) in [
            (1, 100, EventKind::FunctionEnter(a)),
            (1, 200, EventKind::FunctionEnter(b)),
            (2, 250, EventKind::FunctionEnter(c)),
            (1, 300, EventKind::FunctionExit(b)),
            (2, 350, EventKind::FunctionExit(c)),
            (1, 400, EventKind::FunctionExit(a)),
            (1, 500, EventKind::FunctionEnter(a)),
            (1, 600, EventKind::FunctionExit(a)),
        ] {
            r.push(on(thread, timestamp, kind));
        }
        r.freeze(1000)
    }

    const BANDS: [ThreadId; 2] = [ThreadId(1), ThreadId(2)];

    #[test]
    fn with_nothing_to_start_from_a_step_selects_the_first_call() {
        let capture = two_bands();
        let calls = capture.calls();
        assert_eq!(
            calls.step(&BANDS, None, Step::Right, Grid::EXACT),
            Some(at(1, 0, 0))
        );
        // Nor from a call this capture does not hold.
        assert_eq!(
            calls.step(&BANDS, Some(at(9, 0, 0)), Step::Up, Grid::EXACT),
            Some(at(1, 0, 0))
        );
    }

    #[test]
    fn a_step_goes_no_further_than_the_ends_of_a_row() {
        let capture = two_bands();
        let calls = capture.calls();
        let step = |from, step| calls.step(&BANDS, Some(from), step, Grid::EXACT);
        assert_eq!(step(at(1, 0, 1), Step::Right), None);
        assert_eq!(step(at(1, 0, 0), Step::Left), None);
    }

    #[test]
    fn up_and_down_follow_callers_and_callees_across_bands() {
        let capture = two_bands();
        let calls = capture.calls();
        let step = |from, step| calls.step(&BANDS, Some(from), step, Grid::EXACT);
        assert_eq!(step(at(1, 0, 0), Step::Down), Some(at(1, 1, 0)));
        assert_eq!(step(at(1, 1, 0), Step::Up), Some(at(1, 0, 0)));
        // B calls nothing, so down is the next band: C, which ran at the time.
        assert_eq!(step(at(1, 1, 0), Step::Down), Some(at(2, 0, 0)));
        // Up from C lands on the deepest call running when C began: B.
        assert_eq!(step(at(2, 0, 0), Step::Up), Some(at(1, 1, 0)));
        // Nothing above the first band or below the last.
        assert_eq!(step(at(1, 0, 0), Step::Up), None);
        assert_eq!(step(at(2, 0, 0), Step::Down), None);
    }

    #[test]
    fn on_a_coarse_grid_a_step_passes_over_the_calls_that_share_a_column() {
        // Columns of 100 ns: calls in the columns from 100, 200 and 400. The
        // one from 300 has none.
        let capture = row_of(&[
            (100, 105),
            (110, 115),
            (120, 125),
            (250, 255),
            (400, 405),
            (420, 425),
        ]);
        let calls = capture.calls();
        let grid = Grid {
            origin: 0,
            width: 100,
        };
        let step = |from, step| calls.step(&[ThreadId(1)], Some(at(1, 0, from)), step, grid);

        assert_eq!(step(0, Step::Right), Some(at(1, 0, 3)));
        assert_eq!(step(1, Step::Right), Some(at(1, 0, 3)));
        // Over the empty column, to the first call of the next.
        assert_eq!(step(3, Step::Right), Some(at(1, 0, 4)));
        assert_eq!(step(4, Step::Right), None);
        // Left lands on the first call of the column before.
        assert_eq!(step(5, Step::Left), Some(at(1, 0, 3)));
        assert_eq!(step(3, Step::Left), Some(at(1, 0, 0)));
        assert_eq!(step(2, Step::Left), None);
    }

    #[test]
    fn a_step_passes_over_short_calls_hidden_by_a_call_across_columns() {
        // Columns of 100 ns: a call across columns 1 and 2, then a short one
        // in column 2, under the first's end. A short one in column 3, under
        // the call across columns 3 to 5 that follows it. Then a call across
        // columns 6 and 7. Only the three calls across columns can be seen.
        let capture = row_of(&[(100, 250), (260, 270), (300, 310), (320, 550), (600, 750)]);
        let calls = capture.calls();
        let grid = Grid {
            origin: 0,
            width: 100,
        };
        let step = |from, step| calls.step(&[ThreadId(1)], Some(at(1, 0, from)), step, grid);

        assert_eq!(step(0, Step::Right), Some(at(1, 0, 3)));
        assert_eq!(step(3, Step::Right), Some(at(1, 0, 4)));
        assert_eq!(step(4, Step::Left), Some(at(1, 0, 3)));
        assert_eq!(step(3, Step::Left), Some(at(1, 0, 0)));
        // From a hidden call, to what is drawn beside it.
        assert_eq!(step(1, Step::Right), Some(at(1, 0, 3)));
        assert_eq!(step(2, Step::Left), Some(at(1, 0, 0)));
    }

    /// A at 0–100, 200–300 and 400–500; B inside the first A only.
    fn nested_once() -> Arc<Capture> {
        let mut r = recorder();
        let (a, b) = (func(&mut r, "A", 0x10), func(&mut r, "B", 0x20));
        for (timestamp, kind) in [
            (0, EventKind::FunctionEnter(a)),
            (10, EventKind::FunctionEnter(b)),
            (20, EventKind::FunctionExit(b)),
            (100, EventKind::FunctionExit(a)),
            (200, EventKind::FunctionEnter(a)),
            (300, EventKind::FunctionExit(a)),
            (400, EventKind::FunctionEnter(a)),
            (500, EventKind::FunctionExit(a)),
        ] {
            r.push(on(1, timestamp, kind));
        }
        r.freeze(1000)
    }

    #[test]
    fn near_with_nothing_selected_is_the_outermost_call_mid_view() {
        let capture = nested_once();
        let calls = capture.calls();
        assert_eq!(
            calls.near(&[ThreadId(1)], None, (150, 350)),
            Some(at(1, 0, 1))
        );
    }

    #[test]
    fn near_keeps_to_the_selected_row_when_it_has_a_call_in_view() {
        let capture = nested_once();
        let calls = capture.calls();
        let near = |from, view| calls.near(&[ThreadId(1)], Some(from), view);
        assert_eq!(near(at(1, 0, 0), (350, 550)), Some(at(1, 0, 2)));
        // B's row has nothing in view, so the outermost call instead.
        assert_eq!(near(at(1, 1, 0), (350, 550)), Some(at(1, 0, 2)));
        // Nothing in view at all: still the call nearest it.
        assert_eq!(near(at(1, 1, 0), (600, 900)), Some(at(1, 1, 0)));
    }
}

//! The flame chart: instrumented calls laid across columns of time.
//!
//! A flame *chart* draws each call where it ran, on the same [`TimeScale`] as
//! the thread [lanes](crate::lanes), so the two line up column for column. (A
//! flame *graph* merges identical stacks and sizes them by their share of the
//! total; it cannot share a time axis, so it is not this.)
//!
//! The chart has one [`Band`] per thread that made instrumented calls, and a
//! [`Row`] per depth of nesting within it. A half-seen call is drawn open at
//! the end the capture did not see.
//!
//! # Built at the view's size, not the capture's
//!
//! [`FlameChart::build`] reads the capture's [`CallIndex`], where each row of
//! calls is sorted, and binary-searches it column by column. It looks at a few
//! calls per column, not at every call, so its cost is set by the view —
//! threads × depth × columns × log(calls) — however long the capture ran.
//! Columns are summarised, not sampled: a column's count of short calls is
//! exact, and it is the difference of two positions in a row.
//!
//! [`FlameChart::from_intervals`] lays out the same chart by walking every
//! call. It is the plain definition the fast one is tested against.
//!
//! # A column always says whether something ran
//!
//! At a hundred columns over a few seconds, a column is tens of milliseconds
//! and most calls are narrower. A call shorter than two columns is counted
//! into a [`Span::Dense`] run over the columns it touched, rather than dropped:
//! drawing nothing there would claim nothing ran. Zoom is the way into one.
//!
//! # A column belongs to one call
//!
//! A call drawn as a [`Span::Call`] lasts at least two columns, so it always
//! has a column of its own, and its name has room. Two calls can still meet
//! in one column, where one returned and the next was entered; the later
//! call then starts a column on. Without both rules, a run of short calls
//! drew as brackets overwriting each other (found in the first live run).

use std::collections::BTreeMap;

use rpds::VectorSync;

use crate::callindex::{CallIndex, CallRow};
use crate::calls::{Intervals, Open};
use crate::capture::Capture;
use crate::clock::Nanos;
use crate::intern::FuncId;
use crate::lanes::TimeScale;
use crate::thread::ThreadId;
use crate::window::Window;

/// Something drawn on a row, between two columns inclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Span {
    /// One call lasting at least two columns, or cut by the window's edge.
    ///
    /// `from` may be a column after the call's start: see the module docs.
    Call {
        func: FuncId,
        from: u16,
        to: u16,
        /// The ends the capture did not see.
        open: Open,
        /// The ends the capture saw but the scale cuts off: the call runs on
        /// past the drawn range. Never set where `open` is, so it says only
        /// what the view hides.
        clipped: Open,
    },
    /// Adjacent columns holding calls shorter than two columns. `calls`
    /// counts each call once, in the run its first column is in.
    Dense { from: u16, to: u16, calls: u32 },
}

impl Span {
    pub fn columns(&self) -> (u16, u16) {
        match *self {
            Span::Call { from, to, .. } | Span::Dense { from, to, .. } => (from, to),
        }
    }
}

/// One depth of one thread's calls.
///
/// Spans are ordered by their first column. A call's first or last column may
/// also hold a dense run, so a span can overlap the one before it: draw the
/// dense runs first and the calls over them.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Row {
    pub spans: VectorSync<Span>,
}

/// One thread's calls, a row per depth, outermost first.
#[derive(Debug, Clone, PartialEq)]
pub struct Band {
    pub thread: ThreadId,
    pub rows: VectorSync<Row>,
}

/// Every thread's calls over one [`TimeScale`].
///
/// Bounded by threads × depth × columns however many calls there were, so it
/// is a small value with a real `PartialEq`, like [`Lanes`](crate::Lanes).
#[derive(Debug, Clone, PartialEq)]
pub struct FlameChart {
    scale: TimeScale,
    bands: VectorSync<Band>,
}

#[derive(Default)]
struct RowBuilder {
    calls: Vec<Span>,
    /// Calls inside a single column, by column.
    dense: BTreeMap<u16, u32>,
}

impl RowBuilder {
    /// Count a call shorter than two columns into the columns it touched.
    fn dense(&mut self, from: u16, to: u16) {
        *self.dense.entry(from).or_default() += 1;
        for column in from + 1..=to {
            self.dense.entry(column).or_default();
        }
    }
}

/// Whether a call of `duration` is drawn by name: at least two columns.
fn wide(scale: TimeScale, duration: u64) -> bool {
    let (first, last) = scale.range();
    // NOTE: the scale's range is inclusive, so it covers one more nanosecond
    // than `last - first`.
    let covered = u128::from(last - first) + 1;
    u128::from(duration) * u128::from(scale.columns()) >= 2 * covered
}

impl FlameChart {
    /// Lay the capture's calls out across `scale`, for the threads `window`
    /// selects, in the lanes' order. The window's time range is not used: the
    /// scale's range is the time drawn.
    ///
    /// Equal to [`from_intervals`](Self::from_intervals) over the whole
    /// capture, at a cost set by `scale` rather than by the capture.
    ///
    /// ```
    /// # use std::sync::Arc;
    /// # use rpds::VectorSync;
    /// # use flambe_aquisition::{CaptureMeta, Event, EventKind, Function, ProbeCost, Recorder, ThreadId};
    /// use flambe_aquisition::{FlameChart, Span, TimeScale, Window};
    ///
    /// # let mut r = Recorder::new(CaptureMeta {
    /// #     pid: 1, backend: Arc::from("test"), started_at: 0, frozen_at: None,
    /// #     wall_clock_unix_nanos: None, probe_cost: ProbeCost::UNKNOWN,
    /// #     instrumented: VectorSync::new_sync(),
    /// # });
    /// # let t = r.tables_mut();
    /// # let (module, name) = (t.strings.intern("target"), t.strings.intern("work"));
    /// # let work = t.functions.intern(Function {
    /// #     name, raw_name: None, module, address: Some(0x10), module_offset: Some(0x10),
    /// # });
    /// # let at = |timestamp, kind| Event { timestamp, thread: ThreadId(1), cpu: None, kind };
    /// // A call across columns 1 to 4 of ten, then ten thousand calls of 10 ns
    /// // in columns 6 and 7, which take a handful of searches to count.
    /// r.push(at(150_000, EventKind::FunctionEnter(work)));
    /// r.push(at(450_000, EventKind::FunctionExit(work)));
    /// for i in 0..10_000 {
    ///     r.push(at(600_000 + i * 20, EventKind::FunctionEnter(work)));
    ///     r.push(at(600_000 + i * 20 + 10, EventKind::FunctionExit(work)));
    /// }
    /// # r.push(at(0, EventKind::ThreadSwitch { state: flambe_aquisition::RunState::Running }));
    /// # r.push(at(999_999, EventKind::ThreadSwitch { state: flambe_aquisition::RunState::Running }));
    /// let capture = r.freeze(999_999);
    /// let scale = TimeScale::new((0, 999_999), 10).unwrap();
    /// let chart = FlameChart::build(&capture, &Window::all(), scale);
    ///
    /// let band = chart.bands().next().unwrap();
    /// let spans: Vec<Span> = band.rows.get(0).unwrap().spans.iter().copied().collect();
    /// assert_eq!(spans, [
    ///     Span::Call {
    ///         func: work, from: 1, to: 4, open: Default::default(), clipped: Default::default(),
    ///     },
    ///     Span::Dense { from: 6, to: 7, calls: 10_000 },
    /// ]);
    /// ```
    pub fn build(capture: &Capture, window: &Window, scale: TimeScale) -> FlameChart {
        let index: &CallIndex = capture.calls();
        let bands = window
            .threads(capture)
            .filter_map(|thread| {
                let calls = index.thread(thread)?;
                let seen = capture.span()?;
                let mut rows: Vec<Row> = calls
                    .rows()
                    .map(|row| Row {
                        spans: spans(&lay_out(row, scale, seen)),
                    })
                    .collect();
                // NOTE: a depth with no call in view leaves an empty row,
                // which keeps a row's index its depth; ones at the bottom go.
                while rows.last().is_some_and(|r| r.spans.is_empty()) {
                    rows.pop();
                }
                (!rows.is_empty()).then(|| Band {
                    thread,
                    rows: rows.into_iter().collect(),
                })
            })
            .collect();
        FlameChart { scale, bands }
    }

    /// Lay `intervals` out across `scale`, walking every one. Threads keep
    /// the order of [`Intervals::threads`], which is the lanes' order.
    ///
    /// [`build`](Self::build) is the fast way to the same chart; this is its
    /// definition.
    ///
    /// ```
    /// # use std::sync::Arc;
    /// # use rpds::VectorSync;
    /// # use flambe_aquisition::{CaptureMeta, Event, EventKind, Function, ProbeCost, Recorder, ThreadId};
    /// use flambe_aquisition::{FlameChart, Span, TimeScale, Window, intervals};
    ///
    /// # let mut r = Recorder::new(CaptureMeta {
    /// #     pid: 1, backend: Arc::from("test"), started_at: 0, frozen_at: None,
    /// #     wall_clock_unix_nanos: None, probe_cost: ProbeCost::UNKNOWN,
    /// #     instrumented: VectorSync::new_sync(),
    /// # });
    /// # let t = r.tables_mut();
    /// # let (module, name) = (t.strings.intern("target"), t.strings.intern("work"));
    /// # let work = t.functions.intern(Function {
    /// #     name, raw_name: None, module, address: Some(0x10), module_offset: Some(0x10),
    /// # });
    /// # let at = |timestamp, kind| Event { timestamp, thread: ThreadId(1), cpu: None, kind };
    /// // Over 0..=999 in ten columns of 100 ns: one call across columns 1 to
    /// // 4, then three calls too short to cross a column, in columns 6 and 7.
    /// for (enter, exit) in [(150, 450), (610, 620), (650, 660), (720, 730)] {
    ///     r.push(at(enter, EventKind::FunctionEnter(work)));
    ///     r.push(at(exit, EventKind::FunctionExit(work)));
    /// }
    /// # r.push(at(0, EventKind::ThreadSwitch { state: flambe_aquisition::RunState::Running }));
    /// # r.push(at(999, EventKind::ThreadSwitch { state: flambe_aquisition::RunState::Running }));
    /// let capture = r.freeze(999);
    /// let scale = TimeScale::new((0, 999), 10).unwrap();
    /// let chart = FlameChart::from_intervals(&intervals(&capture, &Window::all()), scale);
    ///
    /// let band = chart.bands().next().unwrap();
    /// let spans: Vec<Span> = band.rows.get(0).unwrap().spans.iter().copied().collect();
    /// assert_eq!(spans, [
    ///     Span::Call {
    ///         func: work, from: 1, to: 4, open: Default::default(), clipped: Default::default(),
    ///     },
    ///     Span::Dense { from: 6, to: 7, calls: 3 },
    /// ]);
    /// ```
    pub fn from_intervals(intervals: &Intervals, scale: TimeScale) -> FlameChart {
        let (lo, hi) = scale.range();
        let mut rows: BTreeMap<(ThreadId, u16), RowBuilder> = BTreeMap::new();
        for interval in intervals.iter() {
            if interval.end < lo || interval.start > hi {
                continue;
            }
            // NOTE: what is drawn is the part in range, so that is what must
            // be wide enough to name.
            let (start, end) = (interval.start.max(lo), interval.end.min(hi));
            let from = scale.column_of(start);
            let to = scale.column_of(end);
            let row = rows.entry((interval.thread, interval.depth)).or_default();
            let cut = interval.open.left || interval.open.right;
            if !cut && !wide(scale, end - start) {
                row.dense(from, to);
            } else {
                row.calls.push(Span::Call {
                    func: interval.func,
                    from,
                    to,
                    open: interval.open,
                    clipped: clipped(scale, interval.start, interval.end, interval.open),
                });
            }
        }

        let bands = intervals
            .threads()
            .filter_map(|thread| {
                // NOTE: a call at depth d means calls at every depth above it
                // were open, so depths come contiguous; an empty row fills any
                // gap regardless, so a row's index is always its depth.
                let mut band = VectorSync::new_sync();
                for ((_, depth), built) in rows.range((thread, 0)..=(thread, u16::MAX)) {
                    while band.len() < usize::from(*depth) {
                        band.push_back_mut(Row::default());
                    }
                    band.push_back_mut(Row {
                        spans: spans(built),
                    });
                }
                // NOTE: as `build` does, a thread with no call in range has
                // no band.
                (!band.is_empty()).then_some(Band { thread, rows: band })
            })
            .collect();
        FlameChart { scale, bands }
    }

    pub fn scale(&self) -> TimeScale {
        self.scale
    }

    pub fn bands(&self) -> impl Iterator<Item = &Band> {
        self.bands.iter()
    }

    pub fn len(&self) -> usize {
        self.bands.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bands.is_empty()
    }
}

/// The ends of a call from `start` to `end` that `scale` cuts off, leaving out
/// any the capture itself did not see.
fn clipped(scale: TimeScale, start: Nanos, end: Nanos, open: Open) -> Open {
    let (lo, hi) = scale.range();
    Open {
        left: !open.left && start < lo,
        right: !open.right && end > hi,
    }
}

/// One row of the index laid across `scale`, as
/// [`FlameChart::from_intervals`] lays out the same calls.
///
/// Calls on a row do not overlap, so after a short call ends in column `c`,
/// every later call that starts in `c` but the last also ends in `c`. Those
/// are counted in one step, from two positions in the row, and only the last
/// is looked at, since it may run on. A call with an open end is never
/// counted in bulk: it is drawn by name however short.
///
/// `seen` is the capture's span. An open end is held as the clock's extreme,
/// and is drawn only as far as the capture saw, even where the scale runs
/// past it.
fn lay_out(row: &CallRow, scale: TimeScale, seen: (Nanos, Nanos)) -> RowBuilder {
    let (lo, hi) = (scale.range().0.max(seen.0), scale.range().1.min(seen.1));
    let open = row.open();
    let n = row.len();
    let at = |i: usize| *row.get(i).expect("searched within the row");
    // A whole column of short calls can be counted in bulk only if a column
    // is itself short, which fails only on a scale finer than a nanosecond.
    // NOTE: columns differ in width by at most a nanosecond, hence the `+ 1`.
    let bulk = !wide(scale, scale.end_of(0) - scale.start_of(0) + 1);

    let mut out = RowBuilder::default();
    let mut i = row.search(0, |s| s.end < lo);
    while i < n {
        let slot = at(i);
        if slot.start > hi {
            break;
        }
        let (start, end) = (slot.start.max(lo), slot.end.min(hi));
        let (from, to) = (scale.column_of(start), scale.column_of(end));
        let cut = slot.open.left || slot.open.right;
        if cut || wide(scale, end - start) {
            out.calls.push(Span::Call {
                func: slot.func,
                from,
                to,
                open: slot.open,
                clipped: clipped(scale, slot.start, slot.end, slot.open),
            });
            i += 1;
            continue;
        }
        out.dense(from, to);
        if !bulk {
            i += 1;
            continue;
        }
        let edge = scale.end_of(to);
        let mut last = row.search(i + 1, |s| s.start <= edge);
        // NOTE: stop short of the next open call, which is drawn by name.
        let next_open = {
            let (mut a, mut b) = (0, open.len());
            while a < b {
                let mid = a + (b - a) / 2;
                if (*open.get(mid).expect("searched within the row") as usize) <= i {
                    a = mid + 1
                } else {
                    b = mid
                }
            }
            open.get(a).map_or(n, |&p| p as usize)
        };
        last = last.min(next_open + 1);
        // Positions `i + 1 .. last - 1` start and end in column `to`.
        if last > i + 2 {
            *out.dense.entry(to).or_default() += (last - 1 - (i + 1)) as u32;
            i = last - 1;
        } else {
            i += 1;
        }
    }
    out
}

/// A row's calls and its dense columns, merged into runs, ordered by first
/// column.
fn spans(row: &RowBuilder) -> VectorSync<Span> {
    let mut out: Vec<Span> = Vec::new();
    let mut calls = row.calls.clone();
    calls.sort_by_key(|s| s.columns());
    let mut taken: Option<u16> = None;
    for call in calls {
        let Span::Call {
            func,
            from,
            to,
            open,
            clipped,
        } = call
        else {
            continue;
        };
        // NOTE: a later call gives up a column it shares with the one before.
        let from = taken.map_or(from, |t| from.max(t + 1));
        if from > to {
            continue;
        }
        taken = Some(to);
        out.push(Span::Call {
            func,
            from,
            to,
            open,
            clipped,
        });
    }
    let mut run: Option<(u16, u16, u32)> = None;
    for (&column, &calls) in &row.dense {
        run = match run {
            Some((from, to, n)) if to + 1 == column => Some((from, column, n + calls)),
            Some((from, to, n)) => {
                out.push(Span::Dense { from, to, calls: n });
                Some((column, column, calls))
            }
            None => Some((column, column, calls)),
        };
    }
    if let Some((from, to, calls)) = run {
        out.push(Span::Dense { from, to, calls });
    }
    out.sort_by_key(|s| s.columns().0);
    out.into_iter().collect()
}

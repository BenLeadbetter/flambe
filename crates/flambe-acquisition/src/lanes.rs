//! Per-thread run-state lanes: the *Threads* panel of the interaction sketch.
//!
//! A lane is one thread's sampled [`RunState`] laid out across a fixed number of
//! columns of time. It answers "when was this thread on a core, and when was it
//! waiting" at a glance, which is what the user needs before choosing a window
//! to look into. It is the overview half of progressive disclosure: cheap to
//! build from the always-on samples, and the place a time selection is made.
//!
//! # Evidence, not inference
//!
//! Every column is a count of [`EventKind::ThreadSwitch`] observations that fell
//! inside it, broken down by state. A column with no observations is *no
//! evidence* — the thread did not exist yet, or the sampler did not reach it —
//! and is never filled in from its neighbours. With a ~1 kHz sampler a column
//! narrower than a millisecond is usually empty, and that is the truth.
//!
//! # One scale for drawing and selecting
//!
//! [`TimeScale`] maps between capture time and columns. The projection buckets
//! with it and the application model moves its cursor with it, so "column 12"
//! means the same range of nanoseconds in the picture and in the selection.
//! Two hand-rolled divisions would disagree by one at the edges.

use flambe_flat as flat;

use crate::{
    capture::Capture,
    clock::Nanos,
    event::{EventKind, RunState},
    thread::ThreadId,
    window::Window,
};

/// A mapping between an inclusive time range and `columns` equal columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeScale {
    from: Nanos,
    to: Nanos,
    columns: u16,
}

impl TimeScale {
    /// `None` when there is nothing to lay out: no columns, or a backwards
    /// range.
    pub fn new((from, to): (Nanos, Nanos), columns: u16) -> Option<TimeScale> {
        (columns > 0 && from <= to).then_some(TimeScale { from, to, columns })
    }

    pub fn range(&self) -> (Nanos, Nanos) {
        (self.from, self.to)
    }

    pub fn columns(&self) -> u16 {
        self.columns
    }

    /// The number of nanoseconds the scale covers. The range is inclusive, so a
    /// single-instant capture still covers one.
    fn width(&self) -> u128 {
        u128::from(self.to - self.from) + 1
    }

    /// The column `at` falls in, clamped to the scale.
    pub fn column_of(&self, at: Nanos) -> u16 {
        let offset = u128::from(at.clamp(self.from, self.to) - self.from);
        let column = offset * u128::from(self.columns) / self.width();
        // `offset < width`, so this is always `< columns`. The `min` is
        // for the reader, not the arithmetic.
        column.min(u128::from(self.columns - 1)) as u16
    }

    /// The first nanosecond of `column`, clamped to the scale.
    ///
    /// Rounds up, so that `column_of(start_of(c)) == c` for every column: a
    /// cursor placed at a column's start is drawn in that column, not the one
    /// before it. (When the scale has fewer nanoseconds than columns, several
    /// columns share an instant and that cannot hold; nothing real is that
    /// short.)
    pub fn start_of(&self, column: u16) -> Nanos {
        let column = u128::from(column.min(self.columns));
        let offset = (column * self.width()).div_ceil(u128::from(self.columns));
        self.from + offset as Nanos
    }

    /// The last nanosecond of `column`, inclusive.
    pub fn end_of(&self, column: u16) -> Nanos {
        if column + 1 >= self.columns {
            self.to
        } else {
            self.start_of(column + 1) - 1
        }
    }
}

/// Run-state observations in one column of one lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Bucket {
    /// Indexed by [`state_index`].
    counts: [u32; 5],
}

const STATES: [RunState; 5] = [
    RunState::Running,
    RunState::Waiting,
    RunState::Uninterruptible,
    RunState::Halted,
    RunState::Unknown,
];

fn state_index(state: RunState) -> usize {
    match state {
        RunState::Running => 0,
        RunState::Waiting => 1,
        RunState::Uninterruptible => 2,
        RunState::Halted => 3,
        RunState::Unknown => 4,
    }
}

impl Bucket {
    pub fn count(&self, state: RunState) -> u32 {
        self.counts[state_index(state)]
    }

    pub fn total(&self) -> u32 {
        self.counts.iter().sum()
    }

    pub fn is_empty(&self) -> bool {
        self.total() == 0
    }

    /// The state observed most often, or `None` with no observations. Ties go
    /// to the earlier state in [`RunState`]'s order, so on-CPU wins a tie.
    pub fn dominant(&self) -> Option<RunState> {
        let (index, &count) = self
            .counts
            .iter()
            .enumerate()
            .rev()
            .max_by_key(|&(_, c)| *c)?;
        (count > 0).then_some(STATES[index])
    }

    /// The fraction of observations on a core, or `None` with no observations.
    pub fn on_cpu(&self) -> Option<f32> {
        let total = self.total();
        (total > 0).then(|| self.count(RunState::Running) as f32 / total as f32)
    }

    fn add(&mut self, state: RunState) {
        self.counts[state_index(state)] += 1;
    }
}

/// One thread's buckets, left to right.
#[derive(Debug, Clone, PartialEq)]
pub struct Lane {
    pub thread: ThreadId,
    pub buckets: rpds::VectorSync<Bucket>,
}

/// Every selected thread's lane over one [`TimeScale`].
///
/// Small — threads × columns, a few kilobytes — so it is an ordinary value with
/// a real `PartialEq`, unlike a capture. It is built at draw time from the
/// capture in the model, not stored.
#[derive(Debug, Clone, PartialEq)]
pub struct Lanes {
    scale: TimeScale,
    lanes: rpds::VectorSync<Lane>,
}

impl Lanes {
    /// Lay out the threads `window` selects across `columns` columns of the
    /// window's time range. `None` when the capture has no events yet or there
    /// are no columns to lay out.
    ///
    /// Reads the capture's [state index](crate::states): a binary search to
    /// the window's start on each thread, then only the states in range. So
    /// its cost is set by the time drawn, not by how long the capture ran or
    /// how many calls it holds.
    ///
    /// Equal to [`from_events`](Self::from_events), which walks every event.
    pub fn build(capture: &Capture, window: &Window, columns: u16) -> Option<Lanes> {
        let scale = TimeScale::new(window.resolved_range(capture)?, columns)?;
        let (from, to) = scale.range();
        let lanes = window
            .threads(capture)
            .map(|thread| {
                let mut buckets = vec![Bucket::default(); usize::from(columns)].into_boxed_slice();
                let states = capture.states().thread(thread);
                for s in states.into_iter().flat_map(|row| row.from(from)) {
                    if s.at > to {
                        break;
                    }
                    buckets[usize::from(scale.column_of(s.at))].add(s.state);
                }
                Lane {
                    thread,
                    buckets: buckets.into_iter().collect(),
                }
            })
            .collect();
        Some(Lanes { scale, lanes })
    }

    /// The same lanes as [`build`](Self::build), from one pass over every
    /// event. The plain definition the fast one is tested against.
    pub fn from_events(capture: &Capture, window: &Window, columns: u16) -> Option<Lanes> {
        let scale = TimeScale::new(window.resolved_range(capture)?, columns)?;
        let threads: Vec<ThreadId> = window.threads(capture).collect();
        let index: flat::FlatMap<ThreadId, usize> =
            threads.iter().enumerate().map(|(i, &t)| (t, i)).collect();
        let mut grid =
            vec![Bucket::default(); threads.len() * usize::from(columns)].into_boxed_slice();

        let (from, to) = scale.range();
        for event in capture.events() {
            let EventKind::ThreadSwitch { state } = event.kind else {
                continue;
            };
            if event.timestamp < from || event.timestamp > to {
                continue;
            }
            let Some(&lane) = index.get(&event.thread) else {
                continue;
            };
            let column = usize::from(scale.column_of(event.timestamp));
            grid[lane * usize::from(columns) + column].add(state);
        }

        let lanes = threads
            .iter()
            .zip(grid.chunks(usize::from(columns)))
            .map(|(&thread, row)| Lane {
                thread,
                buckets: row.iter().copied().collect(),
            })
            .collect();
        Some(Lanes { scale, lanes })
    }

    pub fn scale(&self) -> TimeScale {
        self.scale
    }

    pub fn lanes(&self) -> impl Iterator<Item = &Lane> {
        self.lanes.iter()
    }

    pub fn len(&self) -> usize {
        self.lanes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lanes.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_column_start_lands_in_its_own_column() {
        for (range, columns) in [
            ((0, 999), 10),
            ((5, 1_000_004), 7),
            ((0, 2_030_000_000), 97),
        ] {
            let scale = TimeScale::new(range, columns).unwrap();
            for c in 0..columns {
                assert_eq!(scale.column_of(scale.start_of(c)), c, "{range:?}/{columns}");
                assert_eq!(scale.column_of(scale.end_of(c)), c, "{range:?}/{columns}");
            }
            assert_eq!(scale.start_of(0), range.0);
            assert_eq!(scale.end_of(columns - 1), range.1);
        }
    }

    #[test]
    fn times_outside_the_scale_clamp_to_its_ends() {
        let scale = TimeScale::new((100, 199), 10).unwrap();
        assert_eq!(scale.column_of(0), 0);
        assert_eq!(scale.column_of(10_000), 9);
    }

    #[test]
    fn a_tie_goes_to_running() {
        let mut bucket = Bucket::default();
        bucket.add(RunState::Waiting);
        bucket.add(RunState::Running);
        assert_eq!(bucket.dominant(), Some(RunState::Running));
        assert_eq!(bucket.on_cpu(), Some(0.5));
        assert_eq!(Bucket::default().dominant(), None);
    }
}

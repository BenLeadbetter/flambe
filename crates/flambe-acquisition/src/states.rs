//! Polled run states, filed by thread as they are recorded, for views that
//! draw a slice of time.
//!
//! The thread lanes count each thread's states per column. Walking the
//! capture's events to find them costs more the longer the capture runs, and
//! the events are mostly calls: at a million calls a pass is 25 ms in a debug
//! build, which is a frame lost on every zoom or scroll. A [`StateIndex`]
//! holds each thread's states in time order instead, so a view finds the
//! first one it shows with a binary search and reads only those in range.
//!
//! As with the [call index](crate::callindex), one thread's events arrive in
//! the order the thread produced them, so a row is filed by appending. A state
//! that arrives out of order is filed at the time of the one before it, so a
//! row stays sorted.

use std::sync::Arc;

use flambe_flat as flat;

use flat::FlatMap;

use crate::{
    clock::Nanos,
    event::{Event, EventKind, RunState},
    thread::ThreadId,
};

/// One polled run state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct State {
    pub at: Nanos,
    pub state: RunState,
}

/// States per block of a [`StateRow`]: every block but the last is full.
const BLOCK: usize = 1024;

/// One thread's states, in time order, as sealed blocks behind `Arc`s, so a
/// snapshot shares every full block.
#[derive(Debug, Clone, Default)]
pub struct StateRow {
    blocks: rpds::VectorSync<Arc<[State]>>,
    len: usize,
}

impl StateRow {
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The states at or after `at`, in order. Found by a binary search over
    /// the blocks, then within the one block.
    pub fn from(&self, at: Nanos) -> impl Iterator<Item = &State> {
        let (block, skip) = self.locate(at);
        self.blocks
            .iter()
            .skip(block)
            .enumerate()
            .flat_map(move |(i, b)| b[if i == 0 { skip } else { 0 }..].iter())
    }

    /// The last state before `at`, or `None` when there is none.
    pub fn before(&self, at: Nanos) -> Option<&State> {
        let (block, skip) = self.locate(at);
        match skip.checked_sub(1) {
            Some(i) => self.blocks[block].get(i),
            None => self.blocks.get(block.checked_sub(1)?)?.last(),
        }
    }

    /// Where the first state at or after `at` is: its block, and its index
    /// in the block. Past the last block when every state is before `at`.
    fn locate(&self, at: Nanos) -> (usize, usize) {
        let first = self
            .blocks
            .iter()
            .position(|b| b.last().is_some_and(|s| s.at >= at));
        // NOTE: `position` over the blocks is linear in the number of
        // blocks, a thousandth of the states; the search within a block is
        // binary.
        match first {
            Some(i) => (i, self.blocks[i].partition_point(|s| s.at < at)),
            None => (self.blocks.len(), 0),
        }
    }
}

/// Every thread's polled run states in a capture.
///
/// Persistent, so a snapshot shares it with the next. It has no `PartialEq`,
/// as a capture's events have none; it is compared through the capture.
///
/// ```
/// # use std::sync::Arc;
/// # use rpds::VectorSync;
/// # use flambe_acquisition::{CaptureMeta, Event, EventKind, ProbeCost, Recorder, RunState, ThreadId};
/// # let mut r = Recorder::new(CaptureMeta {
/// #     pid: 1, backend: Arc::from("test"), started_at: 0, frozen_at: None,
/// #     wall_clock_unix_nanos: None, probe_cost: ProbeCost::UNKNOWN,
/// #     instrumented: VectorSync::new_sync(),
/// # });
/// let at = |timestamp, state| Event {
///     timestamp, thread: ThreadId(1), cpu: None, kind: EventKind::ThreadSwitch { state },
/// };
/// for t in [100, 200, 300, 400] {
///     r.push(at(t, if t == 300 { RunState::Waiting } else { RunState::Running }));
/// }
/// let capture = r.snapshot();
/// let row = capture.states().thread(ThreadId(1)).unwrap();
/// let from: Vec<_> = row.from(250).map(|s| (s.at, s.state)).collect();
/// assert_eq!(from, [(300, RunState::Waiting), (400, RunState::Running)]);
/// ```
#[derive(Debug, Clone, Default)]
pub struct StateIndex {
    threads: rpds::RedBlackTreeMapSync<ThreadId, StateRow>,
}

impl StateIndex {
    pub fn thread(&self, thread: ThreadId) -> Option<&StateRow> {
        self.threads.get(&thread)
    }
}

/// A row as it is filled: sealed blocks and the one being filled.
#[derive(Debug, Default)]
struct Filling {
    sealed: rpds::VectorSync<Arc<[State]>>,
    tail: Vec<State>,
    len: usize,
    last: Nanos,
}

impl Filling {
    fn row(&self) -> StateRow {
        let mut blocks = self.sealed.clone();
        if !self.tail.is_empty() {
            blocks.push_back_mut(Arc::from(self.tail.as_slice()));
        }
        StateRow {
            blocks,
            len: self.len,
        }
    }
}

/// Builds a [`StateIndex`] from events as they are recorded. Owned by the
/// [`Recorder`](crate::Recorder).
#[derive(Debug, Default)]
pub(crate) struct StateFiler {
    threads: FlatMap<ThreadId, Filling>,
}

impl StateFiler {
    /// File one event. Anything but a run state is ignored.
    pub(crate) fn push(&mut self, event: &Event) {
        let EventKind::ThreadSwitch { state } = event.kind else {
            return;
        };
        let row = self.threads.entry(event.thread).or_default();
        let at = event.timestamp.max(row.last);
        row.last = at;
        row.tail.push(State { at, state });
        row.len += 1;
        if row.tail.len() == BLOCK {
            let full = std::mem::replace(&mut row.tail, Vec::with_capacity(BLOCK));
            row.sealed.push_back_mut(Arc::from(full));
        }
    }

    /// The states so far. Costs a block copy per thread, not per state.
    pub(crate) fn index(&self) -> StateIndex {
        StateIndex {
            threads: self
                .threads
                .iter()
                .map(|(&id, row)| (id, row.row()))
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One thread's row of `Running` states at each of `times`.
    fn row(times: impl IntoIterator<Item = Nanos>) -> StateRow {
        let mut filer = StateFiler::default();
        for timestamp in times {
            filer.push(&Event {
                timestamp,
                thread: ThreadId(1),
                cpu: None,
                kind: EventKind::ThreadSwitch {
                    state: RunState::Running,
                },
            });
        }
        filer
            .index()
            .thread(ThreadId(1))
            .cloned()
            .unwrap_or_default()
    }

    #[test]
    fn the_state_before_a_time_is_the_last_one_strictly_before_it() {
        // Every 10 ns, over three blocks.
        let row = row((0..2 * BLOCK as Nanos + 5).map(|i| i * 10));
        let before = |at| row.before(at).map(|s| s.at);
        assert_eq!(before(0), None, "nothing before the first");
        assert_eq!(before(1), Some(0));
        assert_eq!(before(10), Some(0), "strictly before");
        assert_eq!(before(15), Some(10));
        let edge = BLOCK as Nanos * 10;
        assert_eq!(before(edge), Some(edge - 10), "across a block's edge");
        assert_eq!(before(edge + 1), Some(edge));
        assert_eq!(before(Nanos::MAX), row.from(0).last().map(|s| s.at));
        assert_eq!(StateRow::default().before(100), None);
    }
}

//! Instrumented calls, matched once as they are recorded, for views that draw
//! a slice of time.
//!
//! [`intervals`](crate::calls::intervals) matches a whole capture from scratch:
//! it sorts every instrumentation event, so it costs more the longer a capture
//! runs, and a recording capture is a new one 30 times a second. A
//! [`CallIndex`] is built as events arrive instead. Each event is matched
//! once, in [`Recorder::push`](crate::Recorder::push), and every snapshot
//! shares what is already matched, as it shares sealed chunks.
//!
//! # A row of calls is sorted twice over
//!
//! The index holds, per thread and per depth of nesting, the calls that ran
//! there, in order. On one thread, at one depth, calls never overlap, so they
//! are ordered by start and by end at once. A view of any slice of time can
//! then binary-search a row rather than walk it: see
//! [`FlameChart::build`](crate::FlameChart::build).
//!
//! # Matching needs one thread's events in time order
//!
//! Across threads, events arrive in no particular order. Within one thread
//! they arrive in the order the thread produced them: the agent reserves a
//! ring slot before it reads the clock, and the host reads slots in order. An
//! event that breaks this is counted (see
//! [`RecorderCounters::calls_out_of_order`](crate::capture::RecorderCounters))
//! and matched at the time of the event before it, so a row stays sorted.
//!
//! # Levels, so that rows never move
//!
//! A return with no entry is a call that was already running when recording
//! began, so it sits *below* every call seen so far on its thread. Matching
//! everything first would say how many such calls there are; matching as
//! events arrive cannot. So a call is filed under a signed **level**: such a
//! call takes a level below the lowest so far, and a depth is a level counted
//! from the lowest. Rows already filed keep their level.

use std::collections::VecDeque;
use std::sync::Arc;

use flambe_flat::FlatMap;
use rpds::{RedBlackTreeMapSync, VectorSync};

use crate::callers::StackRef;
use crate::calls::Open;
use crate::clock::Nanos;
use crate::event::{Event, EventKind};
use crate::intern::FuncId;
use crate::thread::ThreadId;

/// One call in a [`CallIndex`] row. Its thread and depth are the row's.
///
/// An end the capture did not see is held as the extreme of the clock
/// (`0` or `Nanos::MAX`) and flagged in `open`. A view clamps it to the time
/// it draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot {
    pub func: FuncId,
    /// The stack the call was made from, as the probe named it at entry. `None`
    /// when the entry was not seen, or came with no stack. See
    /// [`Capture::stack`](crate::Capture::stack).
    pub stack: Option<StackRef>,
    pub start: Nanos,
    pub end: Nanos,
    pub open: Open,
}

/// Calls per block of a [`CallRow`]: every block but the last is full.
const BLOCK: usize = 1024;

/// One depth of one thread's calls, ordered by start and by end at once:
/// calls on a row do not overlap.
///
/// Held as sealed blocks of [`Slot`]s behind `Arc`s, the way a capture holds
/// its events, so that filing a call is a push onto a plain vector and a
/// search runs over contiguous memory. A snapshot shares every sealed block.
#[derive(Debug, Clone, Default)]
pub struct CallRow {
    blocks: VectorSync<Arc<[Slot]>>,
    len: usize,
    /// Where the calls with an open end are, in order.
    open: VectorSync<u32>,
}

impl CallRow {
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn get(&self, index: usize) -> Option<&Slot> {
        self.blocks.get(index / BLOCK)?.get(index % BLOCK)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Slot> {
        self.blocks.iter().flat_map(|b| b.iter())
    }

    /// The positions of calls with an open end, in order, so a view can skip
    /// runs of whole calls without looking at each.
    pub fn open(&self) -> &VectorSync<u32> {
        &self.open
    }

    /// The first position at or after `from` where `pred` stops holding.
    /// `pred` must hold for a prefix of the row and not after it, as
    /// "ends before t" or "starts by t" do.
    pub fn search(&self, from: usize, pred: impl Fn(&Slot) -> bool) -> usize {
        if from >= self.len {
            return self.len;
        }
        let first = from / BLOCK;
        // NOTE: blocks first, by their last call, then within the one block.
        let (mut a, mut b) = (first, self.blocks.len());
        while a < b {
            let mid = a + (b - a) / 2;
            let block = &self.blocks[mid];
            if pred(&block[block.len() - 1]) {
                a = mid + 1;
            } else {
                b = mid;
            }
        }
        let Some(block) = self.blocks.get(a) else {
            return self.len;
        };
        let skip = if a == first { from % BLOCK } else { 0 };
        a * BLOCK + skip + block[skip..].partition_point(pred)
    }
}

/// A row as it is filled: sealed blocks and the one being filled.
#[derive(Debug, Default)]
struct Filling {
    sealed: VectorSync<Arc<[Slot]>>,
    tail: Vec<Slot>,
    open: VectorSync<u32>,
    len: usize,
}

impl Filling {
    fn push(&mut self, slot: Slot) {
        if slot.open.left || slot.open.right {
            self.open.push_back_mut(self.len as u32);
        }
        self.tail.push(slot);
        self.len += 1;
        // NOTE: sealed as soon as it is full, so the tail is short of a block
        // between pushes, and a snapshot's last block, which adds the one call
        // on a row that can still be open, is never more than a block.
        if self.tail.len() == BLOCK {
            let full = std::mem::replace(&mut self.tail, Vec::with_capacity(BLOCK));
            self.sealed.push_back_mut(Arc::from(full));
        }
    }

    /// The row as it stands, with `still_open` — the call on this row that
    /// has not returned, if there is one — last.
    fn row(&self, still_open: Option<Slot>) -> CallRow {
        let mut blocks = self.sealed.clone();
        let mut open = self.open.clone();
        let mut len = self.len;
        let last: Vec<Slot> = self.tail.iter().copied().chain(still_open).collect();
        if still_open.is_some() {
            open.push_back_mut(len as u32);
            len += 1;
        }
        if !last.is_empty() {
            blocks.push_back_mut(Arc::from(last));
        }
        CallRow { blocks, len, open }
    }
}

/// One thread's calls: a row per depth, outermost first.
#[derive(Debug, Clone, Default)]
pub struct ThreadCalls {
    rows: VectorSync<CallRow>,
}

impl ThreadCalls {
    /// Rows by depth.
    pub fn rows(&self) -> impl ExactSizeIterator<Item = &CallRow> {
        self.rows.iter()
    }

    pub fn depth(&self) -> usize {
        self.rows.len()
    }
}

/// Every instrumented call in a capture, by thread and depth, including the
/// half-seen ones, as [`intervals`](crate::calls::intervals) defines them over
/// the whole capture.
///
/// Persistent, so a snapshot shares it with the next: cloning one is a few
/// pointer copies. It has no `PartialEq`, as [`Capture`](crate::Capture)'s
/// event chunks have none; it is compared, where it needs to be, through the
/// capture it belongs to.
///
/// ```
/// # use std::sync::Arc;
/// # use rpds::VectorSync;
/// # use flambe_aquisition::{CaptureMeta, Event, EventKind, Function, ProbeCost, Recorder, ThreadId};
/// use flambe_aquisition::{Open, Slot};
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
/// // Recording begins inside A. B runs inside it, A returns, then C is
/// // entered and has not returned when the snapshot is taken.
/// r.push(at(100, EventKind::FunctionEnter(b)));
/// r.push(at(200, EventKind::FunctionExit(b)));
/// r.push(at(300, EventKind::FunctionExit(a)));
/// r.push(at(400, EventKind::FunctionEnter(c)));
/// let capture = r.snapshot();
///
/// let thread = capture.calls().thread(ThreadId(1)).unwrap();
/// let rows: Vec<Vec<Slot>> = thread.rows().map(|r| r.iter().copied().collect()).collect();
/// let left = Open { left: true, right: false };
/// let right = Open { left: false, right: true };
/// assert_eq!(rows, [
///     // A was filed after B, a level below it, and B did not move.
///     vec![
///         Slot { func: a, stack: None, start: 0, end: 300, open: left },
///         Slot { func: c, stack: None, start: 400, end: u64::MAX, open: right },
///     ],
///     vec![Slot { func: b, stack: None, start: 100, end: 200, open: Open::default() }],
/// ]);
/// ```
#[derive(Debug, Clone, Default)]
pub struct CallIndex {
    threads: RedBlackTreeMapSync<ThreadId, ThreadCalls>,
}

impl CallIndex {
    pub fn thread(&self, thread: ThreadId) -> Option<&ThreadCalls> {
        self.threads.get(&thread)
    }

    /// Every thread that made a call, in id order.
    pub fn threads(&self) -> impl Iterator<Item = (ThreadId, &ThreadCalls)> {
        self.threads.iter().map(|(&id, calls)| (id, calls))
    }

    /// Whether any thread has a call, whole or half-seen.
    pub fn is_empty(&self) -> bool {
        self.threads.values().all(|t| t.rows.is_empty())
    }
}

/// A call entered and not yet returned.
#[derive(Debug, Clone, Copy)]
struct Frame {
    func: FuncId,
    stack: Option<StackRef>,
    start: Nanos,
    level: i32,
}

#[derive(Debug, Default)]
struct ThreadMatch {
    stack: Vec<Frame>,
    /// The level of a call entered with nothing open on the stack.
    base: i32,
    /// The level of `rows[0]`.
    lowest: i32,
    rows: VecDeque<Filling>,
    last: Nanos,
}

impl ThreadMatch {
    fn row(&mut self, level: i32) -> &mut Filling {
        if self.rows.is_empty() {
            self.lowest = level;
        }
        while level < self.lowest {
            self.rows.push_front(Filling::default());
            self.lowest -= 1;
        }
        let index = (level - self.lowest) as usize;
        while self.rows.len() <= index {
            self.rows.push_back(Filling::default());
        }
        &mut self.rows[index]
    }

    fn enter(&mut self, func: FuncId, stack: Option<StackRef>, at: Nanos) {
        let level = self.stack.last().map_or(self.base, |f| f.level + 1);
        // NOTE: the row is made at entry so a call still open at a snapshot
        // has one to be drawn in.
        self.row(level);
        self.stack.push(Frame {
            func,
            stack,
            start: at,
            level,
        });
    }

    fn exit(&mut self, func: FuncId, at: Nanos) {
        // The innermost open call of this function is the one that is
        // returning, so recursion pairs correctly.
        let (position, seed) = match self.stack.iter().rposition(|f| f.func == func) {
            Some(position) => (position, None),
            // NOTE: a return with no entry: the call began before recording
            // did, below everything open and everything filed so far.
            None => {
                let level = if self.rows.is_empty() {
                    self.base
                } else {
                    self.lowest - 1
                };
                (0, Some(level))
            }
        };
        let returning = seed.is_none();
        // NOTE: by index, not `drain`, so that `row` can borrow `self`; frames
        // are `Copy`, and nothing is allocated per event.
        for index in position..self.stack.len() {
            let frame = self.stack[index];
            // Anything above the returning call can never be matched now.
            let abandoned = index > position || !returning;
            self.row(frame.level).push(Slot {
                func: frame.func,
                stack: frame.stack,
                start: frame.start,
                end: at,
                open: Open {
                    left: false,
                    right: abandoned,
                },
            });
        }
        self.stack.truncate(position);
        if let Some(level) = seed {
            self.row(level).push(Slot {
                func,
                stack: None,
                start: 0,
                end: at,
                open: Open {
                    left: true,
                    right: false,
                },
            });
            self.base = level;
        }
    }

    fn calls(&self) -> ThreadCalls {
        // NOTE: the stack holds one frame per level, from its bottom up.
        let still_open = |level: i32| {
            let bottom = self.stack.first()?.level;
            let frame = self.stack.get(usize::try_from(level - bottom).ok()?)?;
            Some(Slot {
                func: frame.func,
                stack: frame.stack,
                start: frame.start,
                end: Nanos::MAX,
                open: Open {
                    left: false,
                    right: true,
                },
            })
        };
        ThreadCalls {
            rows: self
                .rows
                .iter()
                .enumerate()
                .map(|(index, filling)| filling.row(still_open(self.lowest + index as i32)))
                .collect(),
        }
    }
}

/// Builds a [`CallIndex`] from events as they are recorded. Owned by the
/// [`Recorder`](crate::Recorder).
#[derive(Debug, Default)]
pub(crate) struct CallMatcher {
    threads: FlatMap<ThreadId, ThreadMatch>,
    out_of_order: u64,
}

impl CallMatcher {
    /// Match one event, an entry made from `stack` if it is one. Anything but
    /// an entry or a return is ignored.
    pub(crate) fn push(&mut self, event: &Event, stack: Option<StackRef>) {
        use flambe_flat::FlatEntry;

        let (func, enter) = match event.kind {
            EventKind::FunctionEnter(func) => (func, true),
            EventKind::FunctionExit(func) => (func, false),
            _ => return,
        };
        let thread = self.threads.entry(event.thread).or_insert_default();
        let at = if event.timestamp < thread.last {
            self.out_of_order += 1;
            thread.last
        } else {
            event.timestamp
        };
        thread.last = at;
        if enter {
            thread.enter(func, stack, at);
        } else {
            thread.exit(func, at);
        }
    }

    /// The calls so far, with those still open running to the end of the
    /// clock. Costs a row clone per depth per thread, not per call.
    pub(crate) fn index(&self) -> CallIndex {
        CallIndex {
            threads: self
                .threads
                .iter()
                .map(|(&id, thread)| (id, thread.calls()))
                .collect(),
        }
    }

    /// Events matched at the time of the event before them, because they
    /// arrived out of order on their thread.
    pub(crate) fn out_of_order(&self) -> u64 {
        self.out_of_order
    }
}

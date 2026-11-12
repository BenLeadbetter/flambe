//! The one event stream.
//!
//! A sampled stack and an instrumented function entry are two [`EventKind`]s on
//! one timeline, correlated by timestamp and thread — not two parallel
//! subsystems with two data models. Everything the UI will ever draw (flame
//! graph, call tree, thread lanes, CPU lanes) is a projection of this stream.
//!
//! [`EventLog`] is the storage behind it. Events are held as packed 24-byte rows
//! in a growable buffer, so appending one allocates nothing amortised and the
//! `Event` struct is a decoded *view* rather than the thing on the heap. At the
//! rates M0 measured — a function called at 1 MHz produces two million events a
//! second — a per-event allocation would be the profiler's own bottleneck.
//!
//! # The one exception to persistent storage
//!
//! Everything else in a capture is built from [`rpds`] persistent structures so
//! that publishing a capture is a pointer copy. The row buffer here is a flat
//! `Vec<Row>`, and that is deliberate: it is the only per-event write in the
//! project, `Row` is plain old data, and a persistent vector would put a trie
//! traversal on the hottest path in the codebase. Value semantics are preserved
//! a level up instead — a log is **sealed** at
//! [`CHUNK_ROWS`](crate::capture::CHUNK_ROWS) rows, wrapped in an `Arc`, and
//! never mutated again, so the persistent vector of chunks shares them freely.
//! The rule this bends is
//! "state is persistent"; the rule it keeps is "a published value is immutable".

use crate::clock::Nanos;
use crate::intern::{FuncId, StackId};
use crate::thread::ThreadId;

/// A physical CPU core.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CoreId(pub u16);

/// What a thread was observed to be doing.
///
/// In M1 these come from *sampling* the thread's state, not from kernel
/// scheduling trace, so a transition is observed no sooner than the next sample.
/// The distinction matters enough that [`crate::backend::BackendInfo`] reports
/// it rather than letting the UI assume kernel fidelity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    /// Runnable: on a core, or queued for one. Mach does not tell the two apart
    /// in a thread's basic info.
    Running,
    /// Blocked in an ordinary (interruptible) wait: a sleep, a lock, IO.
    Waiting,
    /// Blocked in an uninterruptible wait.
    Uninterruptible,
    /// Suspended or halted.
    Halted,
    Unknown,
}

impl RunState {
    fn to_u32(self) -> u32 {
        match self {
            RunState::Running => 0,
            RunState::Waiting => 1,
            RunState::Uninterruptible => 2,
            RunState::Halted => 3,
            RunState::Unknown => 4,
        }
    }

    fn from_u32(v: u32) -> RunState {
        match v {
            0 => RunState::Running,
            1 => RunState::Waiting,
            2 => RunState::Uninterruptible,
            3 => RunState::Halted,
            _ => RunState::Unknown,
        }
    }

    pub fn is_on_cpu(self) -> bool {
        matches!(self, RunState::Running)
    }
}

/// The kinds of evidence a capture can hold about the timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    /// Statistical, cheap, always on: the thread's call stack at this instant.
    Sample(StackId),
    /// Exact, from instrumentation: the function was entered.
    FunctionEnter(FuncId),
    /// Exact, from instrumentation: the function returned.
    FunctionExit(FuncId),
    /// The thread changed scheduling state.
    ThreadSwitch { state: RunState },
}

/// One event on the timeline — a decoded view of a row in an [`EventLog`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Event {
    pub timestamp: Nanos,
    pub thread: ThreadId,
    pub cpu: Option<CoreId>,
    pub kind: EventKind,
}

/// Discriminants for the packed representation. Kept out of `EventKind` so that
/// adding a variant is a compile error here rather than a silent misdecode.
mod tag {
    pub const SAMPLE: u8 = 0;
    pub const ENTER: u8 = 1;
    pub const EXIT: u8 = 2;
    pub const SWITCH: u8 = 3;
}

/// `u16::MAX` means "no core recorded", which is the common case: nothing in M1
/// can attribute an event to a core without kernel scheduling data.
const NO_CORE: u16 = u16::MAX;

#[derive(Debug, Clone, Copy)]
struct Row {
    timestamp: Nanos,
    thread: u32,
    payload: u32,
    cpu: u16,
    tag: u8,
    _pad: u8,
}

/// An append-only log of events in arrival order.
///
/// Deliberately **not** `PartialEq`: uniflow dedupes `Reader` updates by
/// comparing values, and a derived `PartialEq` reaching this type would turn
/// every UI tick into a full scan of millions of rows. Captures compare by
/// identity instead — see [`crate::capture::Capture`].
#[derive(Debug, Default, Clone)]
pub struct EventLog {
    rows: Vec<Row>,
    samples: u64,
    enters: u64,
    exits: u64,
    switches: u64,
}

impl EventLog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(n: usize) -> Self {
        EventLog {
            rows: Vec::with_capacity(n),
            ..Default::default()
        }
    }

    /// Append one event. No allocation except when the buffer grows.
    pub fn push(&mut self, event: Event) {
        let (tag, payload) = match event.kind {
            EventKind::Sample(s) => (tag::SAMPLE, s.0),
            EventKind::FunctionEnter(f) => (tag::ENTER, f.0),
            EventKind::FunctionExit(f) => (tag::EXIT, f.0),
            EventKind::ThreadSwitch { state } => (tag::SWITCH, state.to_u32()),
        };
        match tag {
            tag::SAMPLE => self.samples += 1,
            tag::ENTER => self.enters += 1,
            tag::EXIT => self.exits += 1,
            _ => self.switches += 1,
        }
        self.rows.push(Row {
            timestamp: event.timestamp,
            thread: event.thread.0,
            payload,
            cpu: event.cpu.map_or(NO_CORE, |c| c.0),
            tag,
            _pad: 0,
        });
    }

    pub fn get(&self, index: usize) -> Option<Event> {
        self.rows.get(index).map(decode)
    }

    pub fn iter(&self) -> impl Iterator<Item = Event> + '_ {
        self.rows.iter().map(decode)
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Counts by kind, kept as we go so that reporting them at capture freeze
    /// costs nothing — the alternative, logging in the drain loop, is forbidden.
    pub fn counts(&self) -> EventCounts {
        EventCounts {
            samples: self.samples,
            function_enters: self.enters,
            function_exits: self.exits,
            thread_switches: self.switches,
        }
    }

    /// The span of the log, or `None` if it is empty.
    ///
    /// Computed by scanning rather than tracked, because events do not arrive in
    /// timestamp order: a drain returns each thread's ring in turn, and two
    /// threads' events interleave arbitrarily.
    pub fn time_span(&self) -> Option<(Nanos, Nanos)> {
        let mut it = self.rows.iter().map(|r| r.timestamp);
        let first = it.next()?;
        let (mut lo, mut hi) = (first, first);
        for t in it {
            lo = lo.min(t);
            hi = hi.max(t);
        }
        Some((lo, hi))
    }

    /// Sort into timestamp order, stable so that two events stamped in the same
    /// nanosecond keep their arrival order — which for an entry/exit pair on one
    /// thread is the only thing that keeps the nesting readable.
    pub fn sort_by_time(&mut self) {
        self.rows.sort_by_key(|r| r.timestamp);
    }

    /// Bytes of event storage, for the counters reported on freeze.
    pub fn bytes(&self) -> usize {
        self.rows.capacity() * std::mem::size_of::<Row>()
    }
}

fn decode(row: &Row) -> Event {
    Event {
        timestamp: row.timestamp,
        thread: ThreadId(row.thread),
        cpu: (row.cpu != NO_CORE).then_some(CoreId(row.cpu)),
        kind: match row.tag {
            tag::SAMPLE => EventKind::Sample(StackId(row.payload)),
            tag::ENTER => EventKind::FunctionEnter(FuncId(row.payload)),
            tag::EXIT => EventKind::FunctionExit(FuncId(row.payload)),
            _ => EventKind::ThreadSwitch {
                state: RunState::from_u32(row.payload),
            },
        },
    }
}

/// Per-kind event counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct EventCounts {
    pub samples: u64,
    pub function_enters: u64,
    pub function_exits: u64,
    pub thread_switches: u64,
}

impl EventCounts {
    pub fn total(&self) -> u64 {
        self.samples + self.function_enters + self.function_exits + self.thread_switches
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(timestamp: Nanos, thread: u32, kind: EventKind) -> Event {
        Event {
            timestamp,
            thread: ThreadId(thread),
            cpu: None,
            kind,
        }
    }

    #[test]
    fn a_row_is_twenty_four_bytes() {
        // Not a style preference: at a few million events a second the size of
        // this struct is the memory budget of a capture.
        assert_eq!(std::mem::size_of::<Row>(), 24);
    }

    #[test]
    fn every_kind_survives_the_round_trip() {
        let mut log = EventLog::new();
        log.push(at(10, 259, EventKind::Sample(StackId(7))));
        log.push(at(20, 259, EventKind::FunctionEnter(FuncId(1))));
        log.push(at(30, 259, EventKind::FunctionExit(FuncId(1))));
        log.push(at(
            40,
            7171,
            EventKind::ThreadSwitch {
                state: RunState::Waiting,
            },
        ));
        let mut with_core = at(50, 7171, EventKind::Sample(StackId(0)));
        with_core.cpu = Some(CoreId(3));
        log.push(with_core);

        let events: Vec<_> = log.iter().collect();
        assert_eq!(events[0].kind, EventKind::Sample(StackId(7)));
        assert_eq!(events[1].kind, EventKind::FunctionEnter(FuncId(1)));
        assert_eq!(events[2].kind, EventKind::FunctionExit(FuncId(1)));
        assert_eq!(
            events[3].kind,
            EventKind::ThreadSwitch {
                state: RunState::Waiting
            }
        );
        assert_eq!(events[0].cpu, None, "absent core stays absent");
        assert_eq!(events[4].cpu, Some(CoreId(3)));
        assert_eq!(events[3].thread, ThreadId(7171));
    }

    #[test]
    fn counts_are_kept_as_we_go() {
        let mut log = EventLog::new();
        for i in 0..5 {
            log.push(at(i, 1, EventKind::Sample(StackId(0))));
        }
        log.push(at(9, 1, EventKind::FunctionEnter(FuncId(0))));
        log.push(at(10, 1, EventKind::FunctionExit(FuncId(0))));
        let c = log.counts();
        assert_eq!(c.samples, 5);
        assert_eq!(c.function_enters, 1);
        assert_eq!(c.function_exits, 1);
        assert_eq!(c.total(), 7);
    }

    #[test]
    fn the_span_is_found_even_though_arrival_order_is_not_time_order() {
        let mut log = EventLog::new();
        log.push(at(500, 1, EventKind::Sample(StackId(0))));
        log.push(at(100, 2, EventKind::Sample(StackId(0))));
        log.push(at(900, 1, EventKind::Sample(StackId(0))));
        assert_eq!(log.time_span(), Some((100, 900)));
        assert_eq!(EventLog::new().time_span(), None);
    }

    #[test]
    fn sorting_keeps_same_nanosecond_events_in_arrival_order() {
        let mut log = EventLog::new();
        log.push(at(30, 1, EventKind::Sample(StackId(0))));
        log.push(at(10, 1, EventKind::FunctionEnter(FuncId(0))));
        log.push(at(10, 1, EventKind::FunctionExit(FuncId(0))));
        log.sort_by_time();
        let kinds: Vec<_> = log.iter().map(|e| e.kind).collect();
        assert_eq!(
            kinds,
            vec![
                EventKind::FunctionEnter(FuncId(0)),
                EventKind::FunctionExit(FuncId(0)),
                EventKind::Sample(StackId(0)),
            ],
            "an exit must not sort ahead of the entry it closes"
        );
    }
}

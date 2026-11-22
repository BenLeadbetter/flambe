//! A capture: one frozen (or still-growing) recorded window over a process.
//!
//! A capture is where the per-event data lives, and it is the only value that
//! crosses out of this crate into the application model. That crossing happens
//! at **UI rate**, not event rate: [`Recorder::snapshot`] hands out an
//! `Arc<Capture>` tens of times a second, and the reducer above never sees an
//! individual event.
//!
//! Two consequences shape the types here.
//!
//! **Snapshots must be cheap.** The event log is stored as a chain of sealed
//! chunks behind `Arc`s in an [`rpds`] persistent vector, so a snapshot copies
//! nothing but a root pointer plus the one partially-filled tail chunk — bounded
//! by [`CHUNK_ROWS`] regardless of how long the capture has been running. The
//! interning tables are shared and copied-on-write, so an idle frame copies
//! nothing at all.
//!
//! **Comparison must be cheap.** `uniflow` dedupes `Reader` updates with
//! `PartialEq`, so [`Capture`]'s is `(id, generation)` — deliberately hand-written
//! rather than derived, because a derived one would deep-compare the event
//! arrays and turn every UI tick into a full scan.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use flambe_flat::FlatMap;
use rpds::{HashTrieMapSync, RedBlackTreeMapSync, VectorSync};

use crate::callers::{Caller, Callers, StackRef};
use crate::callindex::{CallIndex, CallMatcher};
use crate::calls::calls;
use crate::clock::{DurationNanos, Nanos};
use crate::cost::ProbeCost;
use crate::event::{Event, EventCounts, EventLog};
use crate::intern::{FuncId, Function, FunctionTable, StackId, StackTable, StringInterner, Symbol};
use crate::states::{StateFiler, StateIndex};
use crate::thread::ThreadId;
use crate::window::Window;

/// Rows per sealed chunk. The unit of copying at snapshot time: 64 Ki rows is
/// 1.5 MiB, so a snapshot copies at most that no matter how large the capture.
pub const CHUNK_ROWS: usize = 64 * 1024;

/// Identifies a capture for the lifetime of the process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
#[serde(transparent)]
pub struct CaptureId(pub u64);

impl CaptureId {
    fn next() -> CaptureId {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        CaptureId(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

impl std::fmt::Display for CaptureId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// What we know about one thread in the target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadInfo {
    pub id: ThreadId,
    pub name: Option<Symbol>,
    /// True when this thread belongs to the instrumentation agent rather than
    /// to the program being profiled.
    ///
    /// Frida runs its own threads inside the target and they are indisputably
    /// *not* the user's program. They are recorded and flagged rather than
    /// dropped at the source, because "the profiler's own overhead" is a thing a
    /// profiling workbench should be able to show you.
    pub is_agent: bool,
    pub first_seen: Nanos,
    pub last_seen: Nanos,
}

/// The interning tables shared by every event in a capture.
#[derive(Debug, Default, Clone)]
pub struct Tables {
    pub strings: StringInterner,
    pub functions: FunctionTable,
    pub stacks: StackTable,
}

/// Everything about a capture that is not per-event data.
#[derive(Debug, Clone, PartialEq)]
pub struct CaptureMeta {
    pub pid: u32,
    /// Which backend produced it, for the record and for the UI's cost display.
    ///
    /// `Arc<str>` and not `String`: a capture is cloned every time one is
    /// published, and a clone of the value the model holds must not allocate.
    pub backend: Arc<str>,
    /// Canonical-clock time at which recording began.
    pub started_at: Nanos,
    /// Set when the capture is frozen; `None` while it is still growing.
    pub frozen_at: Option<Nanos>,
    /// Wall-clock time corresponding to [`started_at`](CaptureMeta::started_at),
    /// in nanoseconds since the Unix epoch.
    ///
    /// The capture clock is `CLOCK_UPTIME_RAW` — nanoseconds since boot — which
    /// is the right clock for correlating events and the wrong one for saying
    /// *when* a capture happened. Without this there is no wall-clock reference
    /// anywhere in a capture, and a format that wants one (Gecko's
    /// `meta.startTime` does) would have to invent it. `None` when the capture
    /// did not come from a live session, such as one read back from a file
    /// that did not carry the reference.
    pub wall_clock_unix_nanos: Option<u64>,
    /// The measured or declared cost of one instrumented boundary on the backend
    /// that produced this capture. Carried with the capture because M0 found it
    /// is a property of the backend, not a constant.
    pub probe_cost: ProbeCost,
    /// The functions instrumented while this capture was recording.
    pub instrumented: VectorSync<FuncId>,
}

/// A recorded window over a process: the event stream plus everything needed to
/// interpret it.
///
/// Cloning is cheap (pointer copies); this is the value the application model
/// holds.
#[derive(Debug, Clone)]
pub struct Capture {
    id: CaptureId,
    generation: u64,
    meta: CaptureMeta,
    tables: Arc<Tables>,
    threads: RedBlackTreeMapSync<ThreadId, ThreadInfo>,
    chunks: VectorSync<Arc<EventLog>>,
    counts: EventCounts,
    span: Option<(Nanos, Nanos)>,
    dropped: u64,
    calls: CallIndex,
    states: StateIndex,
    stacks: HashTrieMapSync<StackRef, StackId>,
    callers: Callers,
}

/// Identity comparison, on purpose. See the module docs: a derived `PartialEq`
/// here would deep-compare millions of events on every UI tick.
impl PartialEq for Capture {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.generation == other.generation
    }
}

impl Eq for Capture {}

/// A summary, never the events.
///
/// The application model holds an `Arc<Capture>` and is serialised whole for
/// remote control (`flambe-remote`). A capture's events run to tens of megabytes
/// a second, so what goes on the wire is what the header shows: identity,
/// size and health. Anything that wants the events exports a capture instead
/// (see [`crate::gecko`]).
///
/// ```
/// use flambe_aquisition::testing::{BASE, Scripted, session_with};
///
/// // 50,000 samples: as events, megabytes of JSON.
/// let script = (0..50_000)
///     .map(|i| Scripted::Sample {
///         thread: 259,
///         timestamp: 1_000 + i * 1_000,
///         frames: vec![BASE + 0x10, BASE + 0x20],
///     })
///     .collect();
/// let mut session = session_with(script, 0);
/// let id = session.start_capture()?;
/// let capture = session.poll()?;
///
/// let json = serde_json::to_value(&*capture)?;
/// assert_eq!(json["id"], id.0);
/// assert_eq!(json["counts"]["samples"], 50_000);
/// assert_eq!(json["threads"], 1);
/// assert_eq!(json["thread_names"], serde_json::json!({}), "it named itself nothing");
/// assert_eq!(json["frozen"], false);
/// assert!(json.to_string().len() < 1024, "{json}");
/// # Ok::<_, Box<dyn std::error::Error>>(())
/// ```
impl serde::Serialize for Capture {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(serde::Serialize)]
        struct Summary<'a> {
            id: CaptureId,
            generation: u64,
            pid: u32,
            backend: &'a str,
            frozen: bool,
            duration_ns: DurationNanos,
            span: Option<(Nanos, Nanos)>,
            threads: usize,
            /// The user's threads that have names, by id.
            #[serde(serialize_with = "flambe_flat::serde::as_map")]
            thread_names: FlatMap<u32, &'a str>,
            counts: EventCounts,
            dropped: u64,
        }
        Summary {
            id: self.id,
            generation: self.generation,
            pid: self.meta.pid,
            backend: &self.meta.backend,
            frozen: self.is_frozen(),
            duration_ns: self.duration(),
            span: self.span,
            // NOTE: the user's threads, as the header counts them.
            threads: self.threads().filter(|t| !t.is_agent).count(),
            thread_names: self
                .threads()
                .filter(|t| !t.is_agent)
                .filter_map(|t| Some((t.id.0, self.string(t.name?)?)))
                .collect(),
            counts: self.counts,
            dropped: self.dropped,
        }
        .serialize(serializer)
    }
}

impl Capture {
    pub fn id(&self) -> CaptureId {
        self.id
    }

    /// Bumped on every snapshot. `(id, generation)` is the whole of a capture's
    /// identity as far as change detection is concerned.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn meta(&self) -> &CaptureMeta {
        &self.meta
    }

    pub fn tables(&self) -> &Tables {
        &self.tables
    }

    pub fn counts(&self) -> EventCounts {
        self.counts
    }

    /// Events the backend produced but the capture could not keep — a ring
    /// buffer that wrapped before we drained it. Non-zero means the profile is
    /// incomplete and must say so rather than quietly under-reporting.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    pub fn len(&self) -> usize {
        self.chunks.iter().map(|c| c.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.chunks.iter().all(|c| c.is_empty())
    }

    /// Every event, in arrival order — which is *not* timestamp order across
    /// threads. Projections that need time order sort a copy of the window they
    /// care about.
    pub fn events(&self) -> impl Iterator<Item = Event> + '_ {
        self.chunks.iter().flat_map(|c| c.iter())
    }

    /// First and last timestamps, or `None` for an empty capture.
    pub fn span(&self) -> Option<(Nanos, Nanos)> {
        self.span
    }

    /// Wall-clock length of the recorded window.
    pub fn duration(&self) -> DurationNanos {
        match (self.span, self.meta.frozen_at) {
            (Some((lo, hi)), _) => hi.saturating_sub(lo),
            (None, Some(frozen)) => frozen.saturating_sub(self.meta.started_at),
            (None, None) => 0,
        }
    }

    pub fn threads(&self) -> impl Iterator<Item = &ThreadInfo> {
        self.threads.values()
    }

    pub fn thread(&self, id: ThreadId) -> Option<&ThreadInfo> {
        self.threads.get(&id)
    }

    pub fn function(&self, id: FuncId) -> Option<&Function> {
        self.tables.functions.get(id)
    }

    pub fn string(&self, sym: Symbol) -> Option<&str> {
        self.tables.strings.resolve(sym)
    }

    /// The display name of a function, or `"<unknown>"`.
    pub fn function_name(&self, id: FuncId) -> &str {
        self.function(id)
            .and_then(|f| self.string(f.name))
            .unwrap_or("<unknown>")
    }

    /// Every instrumented call, matched as it was recorded.
    pub fn calls(&self) -> &CallIndex {
        &self.calls
    }

    /// Every polled run state, by thread, filed as it was recorded.
    pub fn states(&self) -> &StateIndex {
        &self.states
    }

    /// The frames of a stack, leaf first.
    pub fn stack_frames(&self, id: StackId) -> impl Iterator<Item = FuncId> + '_ {
        self.tables.stacks.frames_leaf_first(id)
    }

    /// The stack a call was made from (its [`Slot::stack`](crate::Slot)), as
    /// its callers, leaf first.
    ///
    /// `None` until the capture freezes, which is when stacks are interned, and
    /// for a stack that was not captured whole.
    pub fn stack(&self, stack: StackRef) -> Option<StackId> {
        self.stacks.get(&stack).copied()
    }

    /// How `func` was reached in this capture, most common stack first. Empty
    /// until the capture freezes. See [`crate::callers`].
    ///
    /// ```
    /// use flambe_aquisition::FunctionSpec;
    /// use flambe_aquisition::testing::{BASE, Scripted, session_with};
    ///
    /// let enter = |timestamp, stack| Scripted::EnterFrom { probe: 0, thread: 259, timestamp, stack };
    /// let script = vec![
    ///     // Stack 1 is two callers, out to the thread's entry. Stack 2 is one
    ///     // more, nested in a call made from stack 1. Stack 3 never arrives.
    ///     Scripted::Stack { id: 1, parent: 0, thread: 259, frames: vec![BASE + 0x210, BASE + 0x310] },
    ///     Scripted::Stack { id: 2, parent: 1, thread: 259, frames: vec![BASE + 0x410] },
    ///     enter(1_000, 1), Scripted::Exit(0, 259, 1_100),
    ///     enter(2_000, 1), Scripted::Exit(0, 259, 2_100),
    ///     enter(3_000, 2), Scripted::Exit(0, 259, 3_100),
    ///     enter(4_000, 3), Scripted::Exit(0, 259, 4_100),
    /// ];
    /// let mut session = session_with(script, 0);
    /// session.instrument(&FunctionSpec::Address(BASE + 0x100))?;
    /// session.start_capture()?;
    /// let capture = session.freeze()?;
    ///
    /// let func = capture.meta().instrumented[0];
    /// let callers: Vec<_> = capture
    ///     .callers(func)
    ///     .iter()
    ///     .map(|caller| {
    ///         let frames = caller.stack.map(|stack| {
    ///             capture.stack_frames(stack).map(|f| capture.function_name(f)).collect::<Vec<_>>()
    ///         });
    ///         (frames, caller.calls)
    ///     })
    ///     .collect();
    /// // NOTE: the module has no symbols, so a frame is named by where it is:
    /// // a byte before its return address, which is inside the call.
    /// assert_eq!(callers, [
    ///     (Some(vec!["fake+0x20f", "fake+0x30f"]), 2),
    ///     (Some(vec!["fake+0x40f", "fake+0x20f", "fake+0x30f"]), 1),
    ///     (None, 1),
    /// ]);
    /// # Ok::<_, Box<dyn std::error::Error>>(())
    /// ```
    pub fn callers(&self, func: FuncId) -> &[Caller] {
        self.callers.of(func)
    }

    /// Whether recording has finished.
    pub fn is_frozen(&self) -> bool {
        self.meta.frozen_at.is_some()
    }
}

/// Accumulates events into a capture.
///
/// Lives on the acquisition side of the boundary and is never touched by the
/// reducer. Its whole job is to turn a stream of backend events into an
/// occasional `Arc<Capture>`.
#[derive(Debug)]
pub struct Recorder {
    id: CaptureId,
    generation: u64,
    meta: CaptureMeta,
    tables: Arc<Tables>,
    threads: RedBlackTreeMapSync<ThreadId, ThreadInfo>,
    sealed: VectorSync<Arc<EventLog>>,
    tail: EventLog,
    dropped: u64,
    matcher: CallMatcher,
    states: StateFiler,
    /// Names given to threads no event has come from yet, for when one does.
    unseen_names: FlatMap<ThreadId, Symbol>,
    stacks: HashTrieMapSync<StackRef, StackId>,
    callers: Callers,
}

impl Recorder {
    pub fn new(meta: CaptureMeta) -> Self {
        Recorder {
            id: CaptureId::next(),
            generation: 0,
            meta,
            tables: Arc::new(Tables::default()),
            threads: RedBlackTreeMapSync::new_sync(),
            sealed: VectorSync::new_sync(),
            tail: EventLog::with_capacity(CHUNK_ROWS.min(4096)),
            dropped: 0,
            matcher: CallMatcher::default(),
            states: StateFiler::default(),
            unseen_names: FlatMap::default(),
            stacks: HashTrieMapSync::new_sync(),
            callers: Callers::default(),
        }
    }

    pub fn id(&self) -> CaptureId {
        self.id
    }

    /// Mutable access to the interning tables.
    ///
    /// `Arc::make_mut` is the copy-on-write: after a snapshot the tables are
    /// shared, so the first interning of the next frame clones them once, and
    /// every subsequent one in that frame is free. That clone is seven reference
    /// counts — one per persistent structure in [`Tables`] — not a copy of the
    /// tables — [`Tables`] is built from persistent
    /// structures precisely so that this is true no matter how large a capture
    /// gets. It was not true when they were `HashMap`s.
    pub fn tables_mut(&mut self) -> &mut Tables {
        Arc::make_mut(&mut self.tables)
    }

    pub fn tables(&self) -> &Tables {
        &self.tables
    }

    /// Append one event. This is the hot path — no logging, no allocation.
    pub fn push(&mut self, event: Event) {
        self.push_with_stack(event, None);
    }

    /// Append one event, which if it is an entry was made from `stack`.
    ///
    /// NOTE: the stack goes to the call, not to the event log. A call is what
    /// a stack is asked of, and the log's rows stay as they are.
    pub fn push_with_stack(&mut self, event: Event, stack: Option<StackRef>) {
        if self.tail.len() >= CHUNK_ROWS {
            self.seal();
        }
        self.observe_thread(event.thread, event.timestamp);
        self.matcher.push(&event, stack);
        self.states.push(&event);
        self.tail.push(event);
    }

    /// Every call matched so far, as a snapshot would hold them.
    pub fn calls(&self) -> CallIndex {
        self.matcher.index()
    }

    /// The interned stacks of the capture's calls, and how each function was
    /// reached. Set as the capture freezes.
    pub fn set_stacks(&mut self, stacks: HashTrieMapSync<StackRef, StackId>, callers: Callers) {
        self.stacks = stacks;
        self.callers = callers;
    }

    /// Record that the backend lost `n` events before we could drain them.
    pub fn record_dropped(&mut self, n: u64) {
        self.dropped += n;
    }

    /// Note a thread, optionally naming it.
    pub fn see_thread(&mut self, id: ThreadId, at: Nanos, name: Option<&str>, is_agent: bool) {
        let name = name.map(|n| self.tables_mut().strings.intern(n));
        if let Some(existing) = self.threads.get_mut(&id) {
            existing.last_seen = existing.last_seen.max(at);
            existing.first_seen = existing.first_seen.min(at);
            if name.is_some() {
                existing.name = name;
            }
            existing.is_agent |= is_agent;
            return;
        }
        let name = name.or_else(|| self.unseen_names.remove(&id));
        self.threads.insert_mut(
            id,
            ThreadInfo {
                id,
                name,
                is_agent,
                first_seen: at,
                last_seen: at,
            },
        );
    }

    /// Name a thread, whether or not anything has been seen of it yet.
    ///
    /// Unlike [`see_thread`](Recorder::see_thread), it says nothing about when
    /// the thread was seen, so naming one cannot stretch the capture. A thread
    /// named before its first event takes the name when that event arrives.
    pub fn name_thread(&mut self, id: ThreadId, name: &str) {
        let name = self.tables_mut().strings.intern(name);
        match self.threads.get_mut(&id) {
            Some(existing) => existing.name = Some(name),
            None => {
                self.unseen_names.insert(id, name);
            }
        }
    }

    fn observe_thread(&mut self, id: ThreadId, at: Nanos) {
        // Fast path: the overwhelmingly common case is a thread we have already
        // seen at or after `at`, and a read-only lookup answers that. It is worth
        // a separate `get` because `get_mut` on a persistent map has to clone the
        // path to the node it hands back, and this runs once per event.
        if let Some(existing) = self.threads.get(&id) {
            if existing.last_seen >= at {
                return;
            }
        }
        if let Some(existing) = self.threads.get_mut(&id) {
            existing.last_seen = existing.last_seen.max(at);
            return;
        }
        let name = self.unseen_names.remove(&id);
        self.threads.insert_mut(
            id,
            ThreadInfo {
                id,
                name,
                is_agent: false,
                first_seen: at,
                last_seen: at,
            },
        );
    }

    /// Record which functions are instrumented for this capture.
    pub fn set_instrumented(&mut self, functions: impl IntoIterator<Item = FuncId>) {
        self.meta.instrumented = functions.into_iter().collect();
    }

    pub fn meta_mut(&mut self) -> &mut CaptureMeta {
        &mut self.meta
    }

    fn seal(&mut self) {
        let full = std::mem::replace(&mut self.tail, EventLog::with_capacity(CHUNK_ROWS));
        self.sealed.push_back_mut(Arc::new(full));
    }

    /// Publish the capture as it stands. Called at UI rate.
    pub fn snapshot(&mut self) -> Arc<Capture> {
        self.generation += 1;
        let mut chunks = self.sealed.clone();
        if !self.tail.is_empty() {
            chunks.push_back_mut(Arc::new(self.tail.clone()));
        }
        let counts = chunks
            .iter()
            .map(|c| c.counts())
            .fold(EventCounts::default(), |a, b| EventCounts {
                samples: a.samples + b.samples,
                function_enters: a.function_enters + b.function_enters,
                function_exits: a.function_exits + b.function_exits,
                thread_switches: a.thread_switches + b.thread_switches,
            });
        let span = chunks
            .iter()
            .filter_map(|c| c.time_span())
            .reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)));

        Arc::new(Capture {
            id: self.id,
            generation: self.generation,
            meta: self.meta.clone(),
            tables: Arc::clone(&self.tables),
            threads: self.threads.clone(),
            chunks,
            counts,
            span,
            dropped: self.dropped,
            calls: self.matcher.index(),
            states: self.states.index(),
            stacks: self.stacks.clone(),
            callers: self.callers.clone(),
        })
    }

    /// Stop recording and publish the final capture.
    pub fn freeze(&mut self, at: Nanos) -> Arc<Capture> {
        self.meta.frozen_at = Some(at);
        self.snapshot()
    }

    /// Counters worth reporting at `info!` on freeze — the substitute for the
    /// logging that is forbidden in the drain loop.
    pub fn counters(&self) -> RecorderCounters {
        let sealed: EventCounts =
            self.sealed
                .iter()
                .map(|c| c.counts())
                .fold(EventCounts::default(), |a, b| EventCounts {
                    samples: a.samples + b.samples,
                    function_enters: a.function_enters + b.function_enters,
                    function_exits: a.function_exits + b.function_exits,
                    thread_switches: a.thread_switches + b.thread_switches,
                });
        let tail = self.tail.counts();
        RecorderCounters {
            events: EventCounts {
                samples: sealed.samples + tail.samples,
                function_enters: sealed.function_enters + tail.function_enters,
                function_exits: sealed.function_exits + tail.function_exits,
                thread_switches: sealed.thread_switches + tail.thread_switches,
            },
            dropped: self.dropped,
            threads: self.threads.size(),
            functions: self.tables.functions.len(),
            stacks: self.tables.stacks.len(),
            strings: self.tables.strings.len(),
            event_bytes: self.sealed.iter().map(|c| c.bytes()).sum::<usize>() + self.tail.bytes(),
            calls_out_of_order: self.matcher.out_of_order(),
        }
    }
}

/// Summary counters for one recorder, reported when a capture freezes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecorderCounters {
    pub events: EventCounts,
    pub dropped: u64,
    pub threads: usize,
    pub functions: usize,
    pub stacks: usize,
    pub strings: usize,
    pub event_bytes: usize,
    /// Entries and returns that arrived before an earlier event of their own
    /// thread. Matching assumes they never do (see [`crate::callindex`]).
    pub calls_out_of_order: u64,
}

/// Per-function statistics derived from the exact instrumentation events in a
/// capture. This is the panel M4 shows, and it is a pure projection of the
/// stream — nothing is accumulated for it during recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FunctionStats {
    pub calls: u64,
    pub total: DurationNanos,
    pub min: DurationNanos,
    pub max: DurationNanos,
    /// Entries that never got a matching return before the capture froze.
    pub unclosed: u64,
}

impl FunctionStats {
    pub fn mean(&self) -> Option<DurationNanos> {
        (self.calls > 0).then(|| self.total / self.calls)
    }
}

/// Compute per-function statistics from the instrumentation events a window
/// selects.
///
/// A pure projection of the event stream — nothing is accumulated for it during
/// recording. The matching itself lives in [`crate::calls`], which this shares
/// with the call tree's exact overlay and the Gecko exporter's markers.
pub fn function_stats(
    capture: &Capture,
    window: &Window,
) -> RedBlackTreeMapSync<FuncId, FunctionStats> {
    use flambe_flat::FlatEntry;

    let matched = calls(capture, window);

    // The working map is a local, so it is a flat one; only the value
    // that leaves for the model is persistent.
    let mut stats: FlatMap<FuncId, FunctionStats> = FlatMap::default();
    for call in matched.calls.iter() {
        let elapsed = call.duration();
        let s = stats.entry(call.func).or_insert_default();
        s.calls += 1;
        s.total += elapsed;
        s.min = if s.calls == 1 {
            elapsed
        } else {
            s.min.min(elapsed)
        };
        s.max = s.max.max(elapsed);
    }
    for unclosed in matched.unclosed.iter() {
        stats.entry(unclosed.func).or_insert_default().unclosed += 1;
    }

    stats.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::EventKind;
    use crate::intern::Function;

    fn meta() -> CaptureMeta {
        CaptureMeta {
            pid: 1234,
            backend: Arc::from("test"),
            started_at: 1_000,
            frozen_at: None,
            wall_clock_unix_nanos: None,
            probe_cost: ProbeCost::UNKNOWN,
            instrumented: VectorSync::new_sync(),
        }
    }

    fn recorder_with_fn(name: &str) -> (Recorder, FuncId) {
        let mut r = Recorder::new(meta());
        let tables = r.tables_mut();
        let module = tables.strings.intern("target");
        let n = tables.strings.intern(name);
        let f = tables.functions.intern(Function {
            name: n,
            raw_name: None,
            module,
            address: Some(0x1000),
            module_offset: Some(0x1000),
        });
        (r, f)
    }

    fn event(t: Nanos, thread: u32, kind: EventKind) -> Event {
        Event {
            timestamp: t,
            thread: ThreadId(thread),
            cpu: None,
            kind,
        }
    }

    #[test]
    fn snapshots_differ_by_generation_and_captures_compare_by_identity() {
        let (mut r, f) = recorder_with_fn("B");
        let first = r.snapshot();
        r.push(event(2_000, 259, EventKind::FunctionEnter(f)));
        let second = r.snapshot();

        assert_eq!(first.id(), second.id());
        assert_ne!(first, second, "a new generation is a new value");
        assert_eq!(first, first.clone(), "a clone is the same value");
        assert_eq!(second.generation(), 2);
    }

    #[test]
    fn a_snapshot_shares_its_sealed_chunks_with_the_next_one() {
        let (mut r, f) = recorder_with_fn("B");
        for i in 0..(CHUNK_ROWS + 10) {
            r.push(event(i as Nanos, 259, EventKind::FunctionEnter(f)));
        }
        let a = r.snapshot();
        r.push(event(999_999, 259, EventKind::FunctionExit(f)));
        let b = r.snapshot();

        assert!(
            Arc::ptr_eq(&a.chunks[0], &b.chunks[0]),
            "the sealed chunk must not be copied on every snapshot"
        );
        assert_eq!(a.len(), CHUNK_ROWS + 10);
        assert_eq!(b.len(), CHUNK_ROWS + 11);
    }

    #[test]
    fn an_idle_frame_does_not_copy_the_tables() {
        let (mut r, _f) = recorder_with_fn("B");
        let a = r.snapshot();
        let b = r.snapshot();
        assert!(
            Arc::ptr_eq(&a.tables, &b.tables),
            "nothing changed, so nothing should have been cloned"
        );
    }

    #[test]
    fn threads_are_noticed_as_events_arrive() {
        let (mut r, f) = recorder_with_fn("B");
        r.push(event(2_000, 259, EventKind::FunctionEnter(f)));
        r.push(event(3_000, 259, EventKind::FunctionExit(f)));
        r.push(event(2_500, 7171, EventKind::FunctionEnter(f)));
        r.see_thread(ThreadId(259), 2_000, Some("main"), false);
        let c = r.snapshot();

        assert_eq!(c.threads().count(), 2);
        let main = c.thread(ThreadId(259)).unwrap();
        assert_eq!(c.string(main.name.unwrap()), Some("main"));
        assert_eq!(main.first_seen, 2_000);
        assert_eq!(main.last_seen, 3_000);
        assert!(!main.is_agent);
    }

    #[test]
    fn a_thread_can_be_named_before_or_after_it_is_seen() {
        let (mut r, f) = recorder_with_fn("B");
        r.name_thread(ThreadId(7171), "worker");
        r.push(event(2_000, 259, EventKind::FunctionEnter(f)));
        r.push(event(3_000, 259, EventKind::FunctionExit(f)));
        r.name_thread(ThreadId(259), "main");
        r.push(event(2_500, 7171, EventKind::FunctionEnter(f)));
        let c = r.snapshot();

        let name = |id| {
            c.thread(ThreadId(id))
                .and_then(|t| t.name)
                .and_then(|s| c.string(s))
        };
        assert_eq!(name(259), Some("main"));
        assert_eq!(name(7171), Some("worker"));
        assert_eq!(c.span(), Some((2_000, 3_000)), "naming stretches nothing");
    }

    #[test]
    fn naming_an_unseen_thread_does_not_add_it() {
        let (mut r, _) = recorder_with_fn("B");
        r.name_thread(ThreadId(7171), "worker");
        assert_eq!(r.snapshot().threads().count(), 0);
    }

    #[test]
    fn duration_spans_the_events_not_the_wall_clock() {
        let (mut r, f) = recorder_with_fn("B");
        r.push(event(5_000, 259, EventKind::FunctionEnter(f)));
        r.push(event(9_000, 259, EventKind::FunctionExit(f)));
        let c = r.freeze(20_000);
        assert_eq!(c.duration(), 4_000);
        assert!(c.is_frozen());
    }

    #[test]
    fn function_stats_match_per_thread_not_globally() {
        let (mut r, f) = recorder_with_fn("B");
        // Two threads' calls interleave. A global stack would pair thread 1's
        // entry with thread 2's return and report one 300ns call plus junk.
        r.push(event(100, 1, EventKind::FunctionEnter(f)));
        r.push(event(150, 2, EventKind::FunctionEnter(f)));
        r.push(event(200, 1, EventKind::FunctionExit(f)));
        r.push(event(400, 2, EventKind::FunctionExit(f)));
        let c = r.freeze(500);

        let stats = function_stats(&c, &Window::all());
        let s = stats[&f];
        assert_eq!(s.calls, 2);
        assert_eq!(s.total, 100 + 250);
        assert_eq!(s.min, 100);
        assert_eq!(s.max, 250);
        assert_eq!(s.mean(), Some(175));
        assert_eq!(s.unclosed, 0);
    }

    #[test]
    fn recursion_pairs_the_innermost_call() {
        let (mut r, f) = recorder_with_fn("recurse");
        r.push(event(100, 1, EventKind::FunctionEnter(f)));
        r.push(event(120, 1, EventKind::FunctionEnter(f)));
        r.push(event(160, 1, EventKind::FunctionExit(f)));
        r.push(event(200, 1, EventKind::FunctionExit(f)));
        let c = r.freeze(300);

        let s = function_stats(&c, &Window::all())[&f];
        assert_eq!(s.calls, 2);
        assert_eq!(s.min, 40, "the inner call");
        assert_eq!(s.max, 100, "the outer call");
        assert_eq!(s.unclosed, 0);
    }

    #[test]
    fn calls_the_capture_only_half_saw_are_reported_not_invented() {
        let (mut r, f) = recorder_with_fn("B");
        // A return whose entry predates the capture, and an entry that never
        // returned before it froze.
        r.push(event(100, 1, EventKind::FunctionExit(f)));
        r.push(event(200, 1, EventKind::FunctionEnter(f)));
        let c = r.freeze(300);

        let s = function_stats(&c, &Window::all())[&f];
        assert_eq!(s.calls, 0, "neither is a complete call");
        assert_eq!(s.unclosed, 2);
    }

    #[test]
    fn counters_report_what_freeze_should_log() {
        let (mut r, f) = recorder_with_fn("B");
        r.push(event(100, 1, EventKind::FunctionEnter(f)));
        r.push(event(200, 1, EventKind::FunctionExit(f)));
        r.record_dropped(7);
        let c = r.counters();
        assert_eq!(c.events.function_enters, 1);
        assert_eq!(c.events.function_exits, 1);
        assert_eq!(c.dropped, 7);
        assert_eq!(c.threads, 1);
        assert_eq!(c.functions, 1);
        assert_eq!(r.snapshot().dropped(), 7);
    }
}

//! Reading a processed profile back into a capture.
//!
//! An imported capture is built through [`Recorder`] — the same path a live
//! session uses — so it is indistinguishable from a recorded one and every
//! projection works on it unchanged. That is the point of doing it this way
//! rather than constructing a `Capture` directly: the call tree does not need
//! to know where its capture came from.
//!
//! # What comes back, and what does not
//!
//! From any processed profile: threads, sampled stacks, functions, modules and
//! sample times. From one Flambé wrote: also the instrumented set, the probe
//! cost, the dropped-event count, which threads were the profiler's own, and
//! the original capture-clock timestamps.
//!
//! **Scheduling state does not come back at all**, from either. The exporter
//! folds `RunState` into `threadCPUDelta`, which is a number of nanoseconds and
//! not a state, and the private `meta.flambe` extension carries per-*capture*
//! metadata rather than a per-event column — adding one would mean writing a
//! second copy of the whole event stream into the file. So a round trip loses
//! `ThreadSwitch`, and [`ImportReport::run_states_not_recovered`] counts it
//! rather than letting it go quietly.
//!
//! # Time
//!
//! Gecko stores milliseconds relative to the start of the profile; the capture
//! clock is `CLOCK_UPTIME_RAW` nanoseconds since boot. A profile Flambé wrote
//! records the origin, so its timestamps are restored exactly. A **foreign**
//! profile has no such reference, so its capture starts at zero — meaning its
//! `Nanos` are not comparable with a live capture's. Durations and ordering are
//! correct either way; absolute instants are not.

use std::sync::Arc;

use rpds::VectorSync;

use crate::capture::{Capture, CaptureMeta, Recorder};
use crate::clock::Nanos;
use crate::cost::ProbeCost;
use crate::event::{Event, EventKind};
use crate::gecko::schema::{self, CALL_MARKER_TYPE, Profile, frame_flag, phase};
use crate::gecko::{GeckoError, Result};
use crate::intern::{FuncId, Function, StackId, Symbol};
use crate::thread::ThreadId;

/// What an import found, and what it had to leave behind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub threads: u64,
    pub samples: u64,
    pub call_markers: u64,
    pub half_call_markers: u64,
    /// Markers that were not Flambé calls. Kept out of the capture rather than
    /// guessed at — a `RefreshDriverTick` is not a function call.
    pub markers_ignored: u64,
    /// Threads whose `tid` was not a number we could use, given a synthetic id.
    pub synthetic_thread_ids: u64,
    /// Gecko categories discarded. Flambé has no notion of one.
    pub categories_dropped: u64,
    /// Samples whose scheduling state the format could not carry. See the
    /// module docs.
    pub run_states_not_recovered: u64,
    /// Whether this profile carried Flambé's own metadata.
    pub had_flambe_metadata: bool,
}

/// Read a processed profile from JSON.
pub fn read_json<R: std::io::Read>(reader: R) -> Result<(Arc<Capture>, ImportReport)> {
    let profile: Profile = serde_json::from_reader(reader)?;
    import(&profile)
}

/// Turn a processed profile into a capture.
pub fn import(profile: &Profile) -> Result<(Arc<Capture>, ImportReport)> {
    // The version gate comes first, before anything is interned. Reading a
    // format we do not understand would not fail loudly — it would produce a
    // capture that looks fine and is wrong.
    if profile.meta.preprocessed_profile_version != schema::PROCESSED_PROFILE_VERSION {
        return Err(GeckoError::UnsupportedVersion {
            found: profile.meta.preprocessed_profile_version,
            expected: schema::PROCESSED_PROFILE_VERSION,
        });
    }
    Importer::new(profile).run()
}

struct Importer<'a> {
    profile: &'a Profile,
    report: ImportReport,
    /// Gecko `stringArray` index to our [`Symbol`].
    strings: Vec<Symbol>,
    /// Gecko `funcTable` index to our [`FuncId`].
    funcs: Vec<FuncId>,
    /// Gecko `stackTable` index to our [`StackId`].
    stacks: Vec<StackId>,
}

impl<'a> Importer<'a> {
    fn new(profile: &'a Profile) -> Importer<'a> {
        Importer {
            profile,
            report: ImportReport::default(),
            strings: Vec::new(),
            funcs: Vec::new(),
            stacks: Vec::new(),
        }
    }

    fn run(mut self) -> Result<(Arc<Capture>, ImportReport)> {
        let flambe = self.profile.meta.flambe.as_ref();
        self.report.had_flambe_metadata = flambe.is_some();
        self.report.categories_dropped = self.profile.meta.categories.len() as u64;

        let mut recorder = Recorder::new(self.capture_meta());
        self.intern_strings(&mut recorder);
        self.intern_functions(&mut recorder)?;
        self.intern_stacks(&mut recorder)?;

        if let Some(flambe) = flambe {
            let instrumented: Vec<FuncId> = flambe
                .instrumented
                .iter()
                .filter_map(|&i| self.funcs.get(i as usize).copied())
                .collect();
            recorder.set_instrumented(instrumented);
            recorder.record_dropped(flambe.dropped);
        }

        let mut last = 0;
        for thread in &self.profile.threads {
            let id = self.thread_id(thread);
            let agent = flambe
                .map(|f| f.threads.iter().any(|t| t.tid == id.0 && t.is_agent))
                .unwrap_or(false);
            let name = (!thread.name.is_empty()).then_some(thread.name.as_str());

            let first = self.samples(&mut recorder, thread, id);
            let marked = self.markers(&mut recorder, thread, id);
            let seen = first.into_iter().chain(marked).min().unwrap_or(0);
            recorder.see_thread(id, seen, name, agent);
            last = last.max(self.thread_end(thread));
            self.report.threads += 1;
        }

        Ok((recorder.freeze(last), self.report))
    }

    fn capture_meta(&self) -> CaptureMeta {
        let flambe = self.profile.meta.flambe.as_ref();
        let pid = self
            .profile
            .threads
            .first()
            .and_then(|t| t.pid.parse().ok())
            .unwrap_or(0);
        CaptureMeta {
            pid,
            backend: match flambe {
                Some(f) if !f.backend.is_empty() => f.backend.as_str().into(),
                _ => "gecko-import".into(),
            },
            started_at: flambe.map_or(0, |f| f.started_at),
            frozen_at: None,
            wall_clock_unix_nanos: (self.profile.meta.start_time > 0.0)
                .then_some((self.profile.meta.start_time * 1_000_000.0) as u64),
            probe_cost: flambe
                .and_then(|f| f.probe_cost_nanos)
                .map_or(ProbeCost::UNKNOWN, ProbeCost::measured),
            instrumented: VectorSync::new_sync(),
        }
    }

    /// The capture-clock instant this profile's relative milliseconds count
    /// from. Zero for a foreign profile — see the module docs.
    fn origin(&self) -> Nanos {
        self.profile
            .meta
            .flambe
            .as_ref()
            .map_or(0, |f| f.origin_nanos)
    }

    fn nanos(&self, ms: f64) -> Nanos {
        if !ms.is_finite() || ms < 0.0 {
            return self.origin();
        }
        self.origin()
            .saturating_add((ms * 1_000_000.0).round() as u64)
    }

    fn intern_strings(&mut self, recorder: &mut Recorder) {
        let tables = recorder.tables_mut();
        self.strings = self
            .profile
            .shared
            .string_array
            .iter()
            .map(|s| tables.strings.intern(s))
            .collect();
    }

    fn string(&self, index: u32) -> Option<Symbol> {
        self.strings.get(index as usize).copied()
    }

    /// Each function's offset into its module, indexed by function.
    ///
    /// Gecko separates a code location (`frameTable`) from a function
    /// (`funcTable`); Flambé's `FuncId` is both. Several frames collapsing
    /// onto one function is the expected case and is exactly what
    /// `FunctionTable::intern` already deduplicates.
    ///
    /// A module offset comes from `meta.flambe` when we wrote the file, and
    /// otherwise from a frame address -- but only one whose `HasAddress`
    /// flag says it is real. An unflagged address is a placeholder, and
    /// reading it would key every such function on offset 0.
    fn module_offsets(&self, funcs: usize) -> Vec<Option<u64>> {
        let mut offsets = vec![None; funcs];
        let ours = self
            .profile
            .meta
            .flambe
            .as_ref()
            .map(|f| &f.module_offsets)
            .filter(|offsets| !offsets.is_empty());
        if let Some(ours) = ours {
            for (slot, &offset) in offsets.iter_mut().zip(ours.iter()) {
                *slot = offset;
            }
            return offsets;
        }
        let frames = &self.profile.shared.frame_table;
        for i in 0..frames.length {
            let (Some(&func), Some(&address), Some(&flags)) = (
                frames.func.get(i),
                frames.address.get(i),
                frames.flags.get(i),
            ) else {
                continue;
            };
            if flags & frame_flag::HAS_ADDRESS == 0 || address < 0 {
                continue;
            }
            // NOTE: the first real address of a function's frames is its offset.
            if let Some(slot) = offsets.get_mut(func as usize) {
                slot.get_or_insert(address as u64);
            }
        }
        offsets
    }

    fn intern_functions(&mut self, recorder: &mut Recorder) -> Result<()> {
        let shared = &self.profile.shared;
        let funcs = &shared.func_table;
        if funcs.name.len() < funcs.length {
            return Err(GeckoError::Malformed(
                "funcTable.name is shorter than its declared length".into(),
            ));
        }

        let address_of_func = self.module_offsets(funcs.length);

        let unknown = recorder.tables_mut().strings.intern("<unknown>");
        let no_module = recorder.tables_mut().strings.intern("<unknown module>");
        let mut interned = Vec::with_capacity(funcs.length);
        for (i, &module_offset) in address_of_func.iter().enumerate() {
            let name = funcs
                .name
                .get(i)
                .and_then(|&s| self.string(s))
                .unwrap_or(unknown);
            let module = funcs
                .resource
                .get(i)
                .copied()
                .filter(|&r| r >= 0)
                .and_then(|r| shared.resource_table.name.get(r as usize).copied())
                .and_then(|s| self.string(s))
                .unwrap_or(no_module);
            interned.push(recorder.tables_mut().functions.intern(Function {
                name,
                raw_name: None,
                module,
                // A profile records where code *was* mapped in a process that
                // has since exited; the module offset is the part that still
                // means something, so the runtime address is not invented.
                address: None,
                module_offset,
            }));
        }
        self.funcs = interned;
        Ok(())
    }

    fn intern_stacks(&mut self, recorder: &mut Recorder) -> Result<()> {
        let shared = &self.profile.shared;
        let stacks = &shared.stack_table;
        let mut interned: Vec<StackId> = Vec::with_capacity(stacks.length);

        for i in 0..stacks.length {
            let frame = *stacks.frame.get(i).ok_or_else(|| {
                GeckoError::Malformed(format!("stackTable.frame is missing row {i}"))
            })?;
            let offset = *stacks.prefix_offset.get(i).ok_or_else(|| {
                GeckoError::Malformed(format!("stackTable.prefixOffset is missing row {i}"))
            })?;
            // `prefixOffset` is a distance backwards, not an index. Zero means
            // root; anything that would point forwards or past the start is a
            // malformed table rather than something to paper over.
            let prefix = if offset == 0 {
                None
            } else {
                let at = (i as u32).checked_sub(offset).ok_or_else(|| {
                    GeckoError::Malformed(format!(
                        "stackTable row {i} has prefixOffset {offset}, which points before the table"
                    ))
                })?;
                Some(*interned.get(at as usize).ok_or_else(|| {
                    GeckoError::Malformed(format!("stackTable row {i} names an unwritten prefix"))
                })?)
            };

            let func = shared
                .frame_table
                .func
                .get(frame as usize)
                .copied()
                .and_then(|f| self.funcs.get(f as usize).copied())
                .ok_or_else(|| {
                    GeckoError::Malformed(format!(
                        "stackTable row {i} names frame {frame}, which is not in frameTable"
                    ))
                })?;
            interned.push(recorder.tables_mut().stacks.push(prefix, func));
        }
        self.stacks = interned;
        Ok(())
    }

    fn samples(
        &mut self,
        recorder: &mut Recorder,
        thread: &schema::Thread,
        id: ThreadId,
    ) -> Option<Nanos> {
        let times = thread.samples.times();
        let mut first = None;
        for (i, &stack) in thread.samples.stack.iter().enumerate() {
            let Some(stack) = stack.and_then(|s| self.stacks.get(s as usize).copied()) else {
                continue;
            };
            let at = self.nanos(times.get(i).copied().unwrap_or(0.0));
            recorder.push(Event {
                timestamp: at,
                thread: id,
                cpu: None,
                kind: EventKind::Sample(stack),
            });
            first = Some(first.map_or(at, |f: Nanos| f.min(at)));
            self.report.samples += 1;
            // The state that produced this sample was folded into a CPU delta
            // on the way out and cannot be recovered from one.
            self.report.run_states_not_recovered += 1;
        }
        first
    }

    fn markers(
        &mut self,
        recorder: &mut Recorder,
        thread: &schema::Thread,
        id: ThreadId,
    ) -> Option<Nanos> {
        let markers = &thread.markers;
        let mut first: Option<Nanos> = None;
        let mut spans: Vec<Span> = Vec::with_capacity(markers.length);
        let note = |at: Nanos, first: &mut Option<Nanos>| {
            *first = Some(first.map_or(at, |f: Nanos| f.min(at)));
        };

        for i in 0..markers.length {
            let data = markers.data.get(i).and_then(|d| d.as_ref());
            let is_call = data
                .and_then(|d| d.get("type"))
                .and_then(|t| t.as_str())
                .is_some_and(|t| t == CALL_MARKER_TYPE);
            let func = data
                .and_then(|d| d.get("func"))
                .and_then(|f| f.as_u64())
                .and_then(|f| self.funcs.get(f as usize).copied());
            let (Some(func), true) = (func, is_call) else {
                self.report.markers_ignored += 1;
                continue;
            };

            let start = markers.start_time.get(i).copied().unwrap_or(0.0);
            let end = markers.end_time.get(i).copied().unwrap_or(0.0);
            let span = match markers.phase.get(i).copied().unwrap_or(phase::INSTANT) {
                phase::INTERVAL => {
                    self.report.call_markers += 1;
                    Span {
                        func,
                        start: Some(self.nanos(start)),
                        end: Some(self.nanos(end)),
                    }
                }
                phase::INTERVAL_START => {
                    self.report.half_call_markers += 1;
                    Span {
                        func,
                        start: Some(self.nanos(start)),
                        end: None,
                    }
                }
                phase::INTERVAL_END => {
                    self.report.half_call_markers += 1;
                    Span {
                        func,
                        start: None,
                        end: Some(self.nanos(end)),
                    }
                }
                _ => {
                    self.report.markers_ignored += 1;
                    continue;
                }
            };
            if let Some(at) = span.start.or(span.end) {
                note(at, &mut first);
            }
            spans.push(span);
        }

        for event in nesting_order(spans, id) {
            recorder.push(event);
        }
        first
    }

    /// The `tid` column is a string in this format, and a foreign profile's may
    /// not be a number we can use. A synthetic id is counted rather than
    /// silently substituted.
    fn thread_id(&mut self, thread: &schema::Thread) -> ThreadId {
        match thread.tid.parse::<u32>() {
            Ok(tid) => ThreadId(tid),
            Err(_) => {
                self.report.synthetic_thread_ids += 1;
                ThreadId(u32::MAX - self.report.synthetic_thread_ids as u32)
            }
        }
    }

    fn thread_end(&self, thread: &schema::Thread) -> Nanos {
        let last_sample = thread.samples.times().last().copied().unwrap_or(0.0);
        let last_marker = thread
            .markers
            .end_time
            .iter()
            .chain(thread.markers.start_time.iter())
            .copied()
            .fold(0.0f64, f64::max);
        self.nanos(last_sample.max(last_marker))
    }
}

/// One call marker, as an interval. `None` is an edge of the capture: a call
/// already running when it started, or still running when it froze.
struct Span {
    func: FuncId,
    start: Option<Nanos>,
    end: Option<Nanos>,
}

impl Span {
    /// `None` as +∞, so that a call that never returned outlasts everything.
    fn end_key(&self) -> (bool, Nanos) {
        self.end.map_or((true, 0), |end| (false, end))
    }

    fn contains(&self, inner: &Span) -> bool {
        // `Option`'s own order already treats a missing start as -∞.
        self.start <= inner.start && inner.end_key() <= self.end_key()
    }
}

/// Turn one thread's call markers back into enter/exit events, in an order the
/// call matcher will pair correctly.
///
/// A marker is an interval, not a pair of events, so the order the two events
/// originally arrived in is gone. That matters because the clock is coarse
/// (~42ns on Apple Silicon): a callee and its caller returning back to back
/// often share a timestamp, and [`crate::calls`] breaks timestamp ties by
/// arrival order. Emitting markers one by one would put the caller's exit
/// ahead of the callee's and turn one call into two unclosed halves. So the
/// nesting is rebuilt from the intervals — outermost first, then a stack —
/// and events are emitted in the order a real call stack would produce them.
fn nesting_order(mut spans: Vec<Span>, thread: ThreadId) -> Vec<Event> {
    // Stable, so identical intervals (recursion, or zero-length calls) keep
    // marker order and nest rather than interleave.
    spans.sort_by_key(|s| (s.start, std::cmp::Reverse(s.end_key())));

    let mut events = Vec::with_capacity(spans.len() * 2);
    let mut open: Vec<Span> = Vec::new();
    let close = |span: Span, events: &mut Vec<Event>| {
        if let Some(at) = span.end {
            events.push(exit(at, thread, span.func));
        }
    };
    for span in spans {
        while open.last().is_some_and(|top| !top.contains(&span)) {
            close(open.pop().expect("checked above"), &mut events);
        }
        if let Some(at) = span.start {
            events.push(enter(at, thread, span.func));
        }
        open.push(span);
    }
    while let Some(top) = open.pop() {
        close(top, &mut events);
    }
    events
}

fn enter(at: Nanos, thread: ThreadId, func: FuncId) -> Event {
    Event {
        timestamp: at,
        thread,
        cpu: None,
        kind: EventKind::FunctionEnter(func),
    }
}

fn exit(at: Nanos, thread: ThreadId, func: FuncId) -> Event {
    Event {
        timestamp: at,
        thread,
        cpu: None,
        kind: EventKind::FunctionExit(func),
    }
}

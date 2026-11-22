//! Turning a capture into a processed profile.
//!
//! Mostly a projection rather than a conversion: Flambé's interning tables are
//! already columnar and already profile-global, so `stringArray`, `funcTable`
//! and `stackTable` are re-indexings of tables that exist. The work is in the
//! three places where the two models genuinely differ — time, threads, and the
//! exact half of the evidence.

use std::io::Write;

use flambe_flat::FlatMap;

use crate::calls::calls;
use crate::capture::Capture;
use crate::clock::Nanos;
use crate::event::{EventKind, RunState};
use crate::gecko::Result;
use crate::gecko::schema::{self, *};
use crate::intern::FuncId;
use crate::thread::ThreadId;
use crate::window::Window;

/// What the export could not carry, counted rather than guessed at.
///
/// This is the evidence behind the claims in [`crate::gecko`]'s module docs: a
/// report is what turns "Gecko loses scheduling state" from an opinion into a
/// number.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExportReport {
    pub samples: u64,
    pub call_markers: u64,
    /// Markers for calls the capture only saw one half of.
    pub half_call_markers: u64,
    pub threads: u64,
    /// `ThreadSwitch` events folded into `threadCPUDelta` rather than written
    /// as themselves.
    pub thread_switches_folded: u64,
    /// `ThreadSwitch` states that the CPU-delta encoding cannot distinguish:
    /// everything that is not `Running` becomes the same zero.
    pub run_states_flattened: u64,
    /// Events the capture had already lost. Carried in `meta.flambe`, invisible
    /// to any other consumer.
    pub dropped_events_not_representable: u64,
}

/// Convert a capture into a processed profile.
pub fn export(capture: &Capture, window: &Window) -> (Profile, ExportReport) {
    Exporter::new(capture, window).run()
}

/// Convert and serialise, pretty-printed.
pub fn to_json(capture: &Capture, window: &Window) -> Result<(String, ExportReport)> {
    let (profile, report) = export(capture, window);
    Ok((serde_json::to_string_pretty(&profile)?, report))
}

/// Convert and serialise to a writer, compactly.
pub fn write_json<W: Write>(capture: &Capture, window: &Window, writer: W) -> Result<ExportReport> {
    let (profile, report) = export(capture, window);
    serde_json::to_writer(writer, &profile)?;
    Ok(report)
}

struct Exporter<'a> {
    capture: &'a Capture,
    window: &'a Window,
    /// Capture-clock time that Gecko's relative milliseconds count from.
    origin: Nanos,
    /// Filled in by `shared`, indexed like `funcTable`, for `meta.flambe`.
    module_offsets: Vec<Option<u64>>,
    report: ExportReport,
}

impl<'a> Exporter<'a> {
    fn new(capture: &'a Capture, window: &'a Window) -> Exporter<'a> {
        let origin = window
            .resolved_range(capture)
            .map(|(from, _)| from)
            .unwrap_or(capture.meta().started_at);
        Exporter {
            capture,
            window,
            origin,
            module_offsets: Vec::new(),
            report: ExportReport::default(),
        }
    }

    /// Capture-clock nanoseconds to profile-relative milliseconds.
    fn ms(&self, at: Nanos) -> f64 {
        (at.saturating_sub(self.origin)) as f64 / 1_000_000.0
    }

    fn run(mut self) -> (Profile, ExportReport) {
        let shared = self.shared();
        let threads = self.threads();
        let meta = self.meta();
        self.report.dropped_events_not_representable = self.capture.dropped();
        (
            Profile {
                meta,
                // Deliberately empty. Flambé symbolicates before an event is
                // ever recorded, so names are already in `funcTable` and the
                // profiler has nothing to look up — which also means we do not
                // have to invent the `breakpadId` we do not have. Module names
                // still reach the UI, through `resourceTable`.
                //
                // NOTE: with no libs, no frame can have `HasAddress` (v71 ties
                // an address to a lib), so module offsets travel in
                // `meta.flambe` instead.
                libs: Vec::new(),
                shared,
                threads,
            },
            self.report,
        )
    }

    /// The interning tables, re-indexed.
    ///
    /// Flambé has no frame table: a `FuncId` is both the function and the code
    /// location. So one frame is emitted per function and `frame.func[i] == i`,
    /// which is the honest mapping rather than a collapsed one.
    fn shared(&mut self) -> Shared {
        let tables = self.capture.tables();
        let string_array: Vec<String> = (0..tables.strings.len())
            .map(|i| {
                tables
                    .strings
                    .resolve(crate::intern::Symbol(i as u32))
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect();

        // One resource per distinct module, so the profiler can group functions
        // by the library they came from.
        let mut resource_of_module: FlatMap<u32, u32> = FlatMap::default();
        let mut resources = ResourceTable::default();
        let instrumented: flambe_flat::FlatSet<FuncId> =
            self.capture.meta().instrumented.iter().copied().collect();

        let mut funcs = FuncTable::default();
        let mut frames = FrameTable::default();
        for (id, function) in tables.functions.iter() {
            let next = resources.length as u32;
            let resource = *resource_of_module
                .entry(function.module.0)
                .or_insert_with(|| {
                    resources.name.push(function.module.0);
                    resources.host.push(None);
                    resources.kind.push(1); // library
                    resources.length += 1;
                    next
                });

            funcs.name.push(function.name.0);
            funcs.is_js.push(false);
            funcs.relevant_for_js.push(false);
            funcs.resource.push(resource as i64);
            funcs.source.push(None);
            funcs.line_number.push(None);
            funcs.column_number.push(None);
            funcs.original_location.push(None);
            funcs.length += 1;
            self.module_offsets.push(function.module_offset);

            let category = if instrumented.contains(&id) {
                schema::category::INSTRUMENTED
            } else {
                schema::category::OTHER
            };
            // NOTE: every frame states its category. Without `HasCategory` a
            // frame inherits its caller's, so the instrumented colour would
            // never appear on the function itself, and would leak into
            // everything it calls.
            frames.flags.push(frame_flag::HAS_CATEGORY);
            frames.func.push(id.0);
            frames.category.push(category);
            frames.subcategory.push(0);
            // The rest are v71 placeholders: their flag bits are unset, so the
            // profiler ignores them.
            frames.line.push(0);
            frames.column.push(0);
            frames.address.push(0);
            frames.lib.push(0);
            frames.native_symbol.push(0);
            frames.inner_window_id.push(0.0);
            frames.original_location.push(0);
            frames.length += 1;
        }

        // A prefix is always interned before the node that names it, so the
        // offset is always positive and this single pass is enough.
        let mut stacks = StackTable::default();
        for (id, node) in tables.stacks.iter() {
            let offset = match node.prefix {
                Some(prefix) => id.0 - prefix.0,
                None => 0,
            };
            stacks.prefix_offset.push(offset);
            stacks.frame.push(node.frame.0);
            stacks.length += 1;
        }

        Shared {
            stack_table: stacks,
            frame_table: frames,
            func_table: funcs,
            native_symbols: NativeSymbols::default(),
            resource_table: resources,
            sources: SourceTable::default(),
            // Empty: no frame sets `HasOriginalLocation`, so nothing indexes it.
            source_location_table: SourceLocationTable::default(),
            string_array,
        }
    }

    fn threads(&mut self) -> Vec<Thread> {
        use flambe_flat::FlatEntry;

        let pid = self.capture.meta().pid;
        let matched = calls(self.capture, self.window);

        // Group the window's events by thread in one pass. Arrival order is not
        // time order, so each thread's rows are sorted afterwards — Gecko's
        // sample table is a timeline and must be monotonic.
        let mut samples: FlatMap<ThreadId, Vec<(Nanos, u32)>> = FlatMap::default();
        let mut states: FlatMap<ThreadId, Vec<(Nanos, RunState)>> = FlatMap::default();
        for event in self.window.events(self.capture) {
            match event.kind {
                EventKind::Sample(stack) => {
                    samples
                        .entry(event.thread)
                        .or_insert_default()
                        .push((event.timestamp, stack.0));
                }
                EventKind::ThreadSwitch { state } => {
                    self.report.thread_switches_folded += 1;
                    if !state.is_on_cpu() {
                        self.report.run_states_flattened += 1;
                    }
                    states
                        .entry(event.thread)
                        .or_insert_default()
                        .push((event.timestamp, state));
                }
                _ => {}
            }
        }

        let mut markers_by_thread: FlatMap<ThreadId, MarkerTable> = FlatMap::default();
        // Marker names are string-table indices, and the tables are already
        // written, so a call marker reuses the function's own name index.
        for call in matched.calls.iter() {
            let table = markers_by_thread.entry(call.thread).or_insert_default();
            let name_index = self.name_index(call.func);
            table.category.push(schema::category::INSTRUMENTED);
            table.data.push(Some(serde_json::json!({
                "type": CALL_MARKER_TYPE,
                "function": self.capture.function_name(call.func),
                "func": call.func.0,
                "depth": call.depth,
            })));
            table.name.push(name_index);
            table.phase.push(phase::INTERVAL);
            table.start_time.push(self.ms(call.start));
            table.end_time.push(self.ms(call.end));
            table.length += 1;
            self.report.call_markers += 1;
        }
        // A half-seen call is shown as the half we saw, not invented into a
        // whole one and not dropped.
        for half in matched.unclosed.iter() {
            use crate::calls::UnclosedReason::*;
            let table = markers_by_thread.entry(half.thread).or_insert_default();
            let name_index = self.name_index(half.func);
            let (marker_phase, start, end) = match half.reason {
                NoEntry => (phase::INTERVAL_END, 0.0, self.ms(half.at)),
                NeverReturned | Abandoned => (phase::INTERVAL_START, self.ms(half.at), 0.0),
            };
            table.category.push(schema::category::INSTRUMENTED);
            table.data.push(Some(serde_json::json!({
                "type": CALL_MARKER_TYPE,
                "function": self.capture.function_name(half.func),
                "func": half.func.0,
                "depth": 0,
            })));
            table.name.push(name_index);
            table.phase.push(marker_phase);
            table.start_time.push(start);
            table.end_time.push(end);
            table.length += 1;
            self.report.half_call_markers += 1;
        }

        let mut out = Vec::new();
        let mut is_first = true;
        for id in self.window.threads(self.capture) {
            let info = self.capture.thread(id);
            let name = info
                .and_then(|i| i.name)
                .and_then(|sym| self.capture.string(sym))
                .map(|s| s.to_owned())
                .unwrap_or_else(|| format!("tid {}", id.0));
            let register_time = info.map_or(0.0, |i| self.ms(i.first_seen));

            let mut rows = samples.remove(&id).unwrap_or_default();
            rows.sort_by_key(|&(at, _)| at);
            let cpu = states.remove(&id).unwrap_or_default();
            let table = self.samples_table(&rows, &cpu);
            self.report.samples += table.length as u64;

            out.push(Thread {
                name,
                // The capture has no notion of a main thread, and guessing from
                // "lowest port" would be a guess. The first thread the window
                // selects gets the flag so the profiler has something to open
                // on; nothing downstream depends on it being right.
                is_main_thread: std::mem::take(&mut is_first),
                process_type: "default".into(),
                process_name: format!("pid {pid}"),
                process_startup_time: 0.0,
                process_shutdown_time: None,
                register_time,
                unregister_time: None,
                paused_ranges: Vec::new(),
                pid: pid.to_string(),
                tid: id.0.to_string(),
                show_markers_in_timeline: true,
                samples: table,
                markers: markers_by_thread.remove(&id).unwrap_or_default(),
            });
            self.report.threads += 1;
        }
        out
    }

    fn name_index(&self, func: FuncId) -> u32 {
        self.capture
            .function(func)
            .map_or(0, |function| function.name.0)
    }

    /// One Gecko sample row per Flambé sample, with scheduling state folded into
    /// the CPU delta.
    ///
    /// The ingest path records a `Sample` and a `ThreadSwitch` at the same
    /// instant on the same thread, so the state of every sample is known. Gecko
    /// has no scheduling lane to put it in, but it does have `threadCPUDelta` —
    /// nanoseconds of CPU since the previous sample — and a thread that was not
    /// running accrued none. That makes the profiler's activity graph correct
    /// instead of flat. What it cannot express is *why* a thread was off CPU:
    /// waiting and blocked both become zero, which the report counts.
    fn samples_table(&self, rows: &[(Nanos, u32)], cpu: &[(Nanos, RunState)]) -> SamplesTable {
        let on_cpu: FlatMap<Nanos, bool> = cpu
            .iter()
            .map(|&(at, state)| (at, state.is_on_cpu()))
            .collect();

        let mut table = SamplesTable {
            weight_type: "samples".into(),
            ..SamplesTable::default()
        };
        let mut previous: Option<Nanos> = None;
        for &(at, stack) in rows {
            table.stack.push(Some(stack));
            table.weight.push(1);
            let elapsed = previous.map_or(0, |p| at.saturating_sub(p));
            let running = on_cpu.get(&at).copied().unwrap_or(true);
            table
                .thread_cpu_delta
                .push(Some(if running { elapsed as f64 } else { 0.0 }));
            table.time_deltas.push(match previous {
                Some(p) => self.ms(at) - self.ms(p),
                None => self.ms(at),
            });
            table.length += 1;
            previous = Some(at);
        }
        table
    }

    fn meta(&self) -> Meta {
        let capture_meta = self.capture.meta();
        let span = self.window.resolved_range(self.capture);
        Meta {
            version: GECKO_PROFILE_VERSION,
            preprocessed_profile_version: PROCESSED_PROFILE_VERSION,
            interval: 1.0,
            // The capture clock counts from boot, so the wall-clock reference
            // has to come from `CaptureMeta`; a capture that never had one
            // exports as starting at the epoch rather than lying about a date.
            start_time: capture_meta
                .wall_clock_unix_nanos
                .map_or(0.0, |n| n as f64 / 1_000_000.0),
            end_time: span.map(|(_, to)| self.ms(to)),
            process_type: 0,
            product: format!("Flambé ({})", capture_meta.backend),
            stackwalk: 1,
            categories: categories(),
            marker_schema: vec![call_marker_schema()],
            symbolicated: true,
            uses_only_one_stack_type: true,
            sample_units: SampleUnits {
                time: "ms".into(),
                event_delay: "ms".into(),
                thread_cpu_delta: "ns".into(),
            },
            oscpu: None,
            platform: None,
            flambe: Some(FlambeMeta {
                backend: capture_meta.backend.to_string(),
                started_at: capture_meta.started_at,
                origin_nanos: self.origin,
                frozen_at: capture_meta.frozen_at,
                probe_cost_nanos: capture_meta.probe_cost.nanos_per_boundary(),
                instrumented: capture_meta.instrumented.iter().map(|f| f.0).collect(),
                dropped: self.capture.dropped(),
                threads: self
                    .capture
                    .threads()
                    .map(|t| FlambeThread {
                        tid: t.id.0,
                        is_agent: t.is_agent,
                        first_seen: t.first_seen,
                        last_seen: t.last_seen,
                    })
                    .collect(),
                module_offsets: self.module_offsets.clone(),
            }),
        }
    }
}

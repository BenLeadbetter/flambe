//! A session: an attachment to a process, which may produce many captures.
//!
//! This is where a [`Backend`]'s raw, address-addressed events become a
//! [`Capture`]'s interned ones. It owns the three things that have to agree —
//! the backend, the symbol index and the recorder — and it is the only place
//! that touches per-event data.
//!
//! The drain is **pulled at UI rate**: [`Session::poll`] is what the
//! application's acquisition `Effect` calls, tens of times a second, and it
//! returns one `Arc<Capture>`. There is no thread here delivering events into
//! the application, and no action that carries a single event. The drain cadence
//! and the reducer cadence are the same number, by construction.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rpds::VectorSync;
use tracing::{debug, info, warn};

use crate::backend::{
    AcquisitionError, Backend, BackendInfo, DrainReport, EventSink, FunctionSpec,
    InstrumentedFunction, ProbeId, RawEvent, Result,
};
use crate::capture::{Capture, CaptureId, CaptureMeta, Recorder, RecorderCounters};
use crate::clock::{self, Nanos};
use crate::event::{Event, EventKind};
use crate::intern::{FuncId, Function, Symbol};
use crate::symbols::{Module, ModuleMap, ResolvedFrame, SymbolIndex};
use crate::thread::ThreadId;

/// Counters for one session's ingest, kept rather than logged: a `debug!` per
/// event would be an allocation and a lock in the hottest code in the project.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IngestStats {
    pub frames: u64,
    /// Frames that landed in no loaded module.
    pub unmapped_frames: u64,
    /// Unmapped frames identified as an instrumentation trampoline — see
    /// [`Session::poll`].
    pub trampoline_frames: u64,
    /// Frames whose module was found but whose name we could not read from disk.
    pub unnamed_frames: u64,
    /// Stacks the unwinder cut short at its frame limit.
    pub truncated_stacks: u64,
    /// Frames later named by asking the live target.
    pub remotely_named: u64,
    /// Instrumentation events referring to a probe we have no record of.
    pub orphan_probe_events: u64,
}

/// An attachment to a process.
pub struct Session {
    pid: u32,
    backend: Box<dyn Backend>,
    symbols: SymbolIndex,
    recorder: Recorder,
    /// Runtime address to interned function. The reason ingest is a hash lookup
    /// per frame rather than a symbol lookup per frame.
    frames: HashMap<u64, FuncId>,
    probes: HashMap<ProbeId, FuncId>,
    /// The instrumented set as *functions* rather than probes. Redundant with
    /// `probes`' values and kept anyway: ingest asks "is this frame an
    /// instrumented function?" once per sampled frame, and answering it by
    /// scanning `probes` made ingest O(frames x probes).
    probe_functions: HashSet<FuncId>,
    /// Addresses in a module whose symbols we could not read from disk, awaiting
    /// a batched round trip to the target.
    pending_remote: Vec<u64>,
    /// Scratch for interning one sampled stack. It lives on the session and not
    /// on [`Ingest`] because `Ingest` is rebuilt per drain, and a buffer rebuilt
    /// per drain is a buffer allocated per sample.
    frame_scratch: Vec<FuncId>,
    unmapped: Option<FuncId>,
    trampoline: Option<FuncId>,
    stats: IngestStats,
    recording: bool,
    /// Every thread name the backend has reported this session. The backend
    /// reports a name once, so each new capture is given them all.
    thread_names: HashMap<ThreadId, String>,
}

impl Session {
    /// Attach to a running process with the default backend for this platform.
    #[cfg(target_os = "macos")]
    pub fn attach(pid: u32) -> Result<Session> {
        let backend = crate::backends::frida::FridaBackend::attach(pid)?;
        Session::with_backend(pid, Box::new(backend))
    }

    /// Attach with a backend chosen by the caller. Also how the session is
    /// tested without a live process.
    pub fn with_backend(pid: u32, mut backend: Box<dyn Backend>) -> Result<Session> {
        let modules = backend.modules().unwrap_or_else(|e| {
            warn!(pid, "could not read the target's module map: {e}");
            ModuleMap::default()
        });
        debug!(pid, modules = modules.len(), "module map read");

        let meta = CaptureMeta {
            pid,
            backend: backend.info().name.clone(),
            started_at: clock::now(),
            frozen_at: None,
            wall_clock_unix_nanos: clock::wall_clock_now(),
            probe_cost: backend.info().probe_cost,
            instrumented: VectorSync::new_sync(),
        };

        Ok(Session {
            pid,
            backend,
            symbols: SymbolIndex::new(modules),
            recorder: Recorder::new(meta),
            frames: HashMap::new(),
            probes: HashMap::new(),
            probe_functions: HashSet::new(),
            pending_remote: Vec::new(),
            frame_scratch: Vec::new(),
            unmapped: None,
            trampoline: None,
            stats: IngestStats::default(),
            recording: false,
            thread_names: HashMap::new(),
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn backend_info(&self) -> &BackendInfo {
        self.backend.info()
    }

    pub fn symbols(&mut self) -> &mut SymbolIndex {
        &mut self.symbols
    }

    pub fn stats(&self) -> IngestStats {
        self.stats
    }

    pub fn counters(&self) -> RecorderCounters {
        self.recorder.counters()
    }

    /// The target's main executable: what the symbol browser lists.
    ///
    /// As the backend reports it, or else the first module loaded, which dyld
    /// makes the executable.
    pub fn main_module(&self) -> Option<Module> {
        self.backend
            .main_module()
            .or_else(|| self.symbols.modules().iter().next().cloned())
    }

    /// Re-read the target's modules, e.g. after it `dlopen`ed something.
    pub fn refresh_modules(&mut self) -> Result<()> {
        let modules = self.backend.modules()?;
        self.symbols.update_modules(modules);
        Ok(())
    }

    /// Add a function to the instrumented set on the live target.
    ///
    /// Resolution happens host-side against the Mach-O symbol table, so a local
    /// symbol — which is what an ordinary Rust function is — is found, and the
    /// name the user sees comes from the same place as the names in sampled
    /// stacks. Only if that fails do we ask the agent.
    pub fn instrument(&mut self, spec: &FunctionSpec) -> Result<InstrumentedFunction> {
        let address = self.resolve_spec(spec)?;
        let resolved = self.symbols.resolve(address);
        let instrumented = self.instrument_resolved(spec, address, resolved)?;
        let function = self.function_for(address);
        self.probes.insert(instrumented.probe, function);
        self.probe_functions.insert(function);
        self.recorder
            .set_instrumented(self.probes.values().copied());
        Ok(instrumented)
    }

    fn resolve_spec(&mut self, spec: &FunctionSpec) -> Result<u64> {
        match spec {
            FunctionSpec::Address(address) => Ok(*address),
            FunctionSpec::ModuleOffset { module, offset } => self
                .symbols
                .modules()
                .iter()
                .find(|m| m.name == *module)
                .map(|m| m.base + offset)
                .ok_or_else(|| AcquisitionError::SymbolNotFound(module.to_string())),
            FunctionSpec::Name(name) => {
                if let Some(address) = self.symbols.find_function(name) {
                    return Ok(address);
                }
                // The host could not read a file with this symbol in it. Ask the
                // target, which can see inside the dyld shared cache.
                match self.backend.resolve_symbol(name)? {
                    Some(address) => {
                        debug!(%name, address, "resolved through the target, not from disk");
                        Ok(address)
                    }
                    None => Err(AcquisitionError::SymbolNotFound(name.to_string())),
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn instrument_resolved(
        &mut self,
        spec: &FunctionSpec,
        address: u64,
        resolved: Option<ResolvedFrame>,
    ) -> Result<InstrumentedFunction> {
        self.backend
            .instrument(&FunctionSpec::Address(address))
            .map(|mut i| {
                i.spec = spec.clone();
                if let Some(resolved) = resolved {
                    i.resolved = resolved;
                }
                i
            })
    }

    #[cfg(not(target_os = "macos"))]
    fn instrument_resolved(
        &mut self,
        spec: &FunctionSpec,
        address: u64,
        resolved: Option<ResolvedFrame>,
    ) -> Result<InstrumentedFunction> {
        let _ = (address, resolved);
        self.backend.instrument(spec)
    }

    /// Remove a function from the instrumented set.
    pub fn uninstrument(&mut self, probe: ProbeId) -> Result<()> {
        self.backend.uninstrument(probe)?;
        self.probes.remove(&probe);
        // Rebuilt rather than removed from: another probe may still stand on the
        // same function, and dropping it from the set would make ingest stop
        // recognising its trampolines.
        self.probe_functions = self.probes.values().copied().collect();
        self.recorder
            .set_instrumented(self.probes.values().copied());
        Ok(())
    }

    pub fn instrumented(&self) -> Vec<InstrumentedFunction> {
        self.backend.instrumented()
    }

    /// Turn thread-state polling on or off for subsequent captures.
    pub fn set_polling_enabled(&mut self, enabled: bool) -> Result<()> {
        self.backend.set_polling_enabled(enabled)
    }

    /// Ask for a thread-state poll interval; returns what the backend will
    /// actually do.
    pub fn set_poll_interval(
        &mut self,
        interval: std::time::Duration,
    ) -> Result<std::time::Duration> {
        self.backend.set_poll_interval(interval)
    }

    /// Start recording a new capture window.
    ///
    /// Recording is a window, not a session: this can be called many times
    /// against one attachment, and the instrumented set survives across them.
    pub fn start_capture(&mut self) -> Result<CaptureId> {
        self.backend.start()?;
        let meta = CaptureMeta {
            pid: self.pid,
            backend: self.backend.info().name.clone(),
            started_at: clock::now(),
            frozen_at: None,
            wall_clock_unix_nanos: clock::wall_clock_now(),
            probe_cost: self.backend.info().probe_cost,
            instrumented: VectorSync::new_sync(),
        };
        self.recorder = Recorder::new(meta);
        for (&thread, name) in &self.thread_names {
            self.recorder.name_thread(thread, name);
        }
        // The interning tables start empty with the recorder, so the caches that
        // point into them have to go too.
        self.frames.clear();
        self.probes.clear();
        self.probe_functions.clear();
        self.unmapped = None;
        self.trampoline = None;
        self.stats = IngestStats::default();
        self.recording = true;

        // Re-establish the probe-to-function mapping against the new tables.
        for instrumented in self.backend.instrumented() {
            let function = self.function_for(instrumented.address);
            self.probes.insert(instrumented.probe, function);
            self.probe_functions.insert(function);
        }
        self.recorder
            .set_instrumented(self.probes.values().copied());

        let id = self.recorder.id();
        info!(pid = self.pid, capture = %id, probes = self.probes.len(), "capture started");
        Ok(id)
    }

    /// Drain the backend and publish the capture as it stands.
    ///
    /// Called at UI rate by the acquisition effect. Everything expensive that
    /// can be deferred out of the per-event path happens here instead: the
    /// batched round trip that names frames the host could not.
    pub fn poll(&mut self) -> Result<Arc<Capture>> {
        self.drain()?;
        self.name_pending_frames();
        Ok(self.recorder.snapshot())
    }

    fn drain(&mut self) -> Result<DrainReport> {
        self.ingest(|backend, sink| backend.events(sink))
    }

    /// Feed what `read` takes from the backend into the recorder, and count
    /// what it says was dropped.
    fn ingest(
        &mut self,
        read: impl FnOnce(&mut dyn Backend, &mut dyn EventSink) -> Result<DrainReport>,
    ) -> Result<DrainReport> {
        let mut ingest = Ingest {
            recorder: &mut self.recorder,
            symbols: &mut self.symbols,
            frames: &mut self.frames,
            probes: &self.probes,
            probe_functions: &self.probe_functions,
            pending_remote: &mut self.pending_remote,
            scratch: &mut self.frame_scratch,
            unmapped: &mut self.unmapped,
            trampoline: &mut self.trampoline,
            stats: &mut self.stats,
            thread_names: &mut self.thread_names,
            previous_frame_instrumented: false,
        };
        let report = read(self.backend.as_mut(), &mut ingest)?;
        if report.dropped > 0 {
            self.recorder.record_dropped(report.dropped);
        }
        Ok(report)
    }

    /// Ask the target to name the addresses we had no file to read.
    ///
    /// Batched, and only for addresses we genuinely could not resolve: this is a
    /// round trip into the target, so doing it per frame would put an RPC call
    /// on the sampling path.
    fn name_pending_frames(&mut self) {
        if self.pending_remote.is_empty() {
            return;
        }
        if !self.backend.info().capabilities.remote_symbolication {
            self.pending_remote.clear();
            return;
        }
        let addresses = std::mem::take(&mut self.pending_remote);
        let resolved = match self.backend.symbolicate_remote(&addresses) {
            Ok(resolved) => resolved,
            Err(e) => {
                warn!("naming frames through the target failed: {e}");
                return;
            }
        };
        for (address, frame) in addresses.iter().zip(resolved) {
            let Some(frame) = frame else { continue };
            let Some(name) = frame.name else { continue };
            let Some(&id) = self.frames.get(address) else {
                continue;
            };
            let tables = self.recorder.tables_mut();
            let name = tables.strings.intern(&name);
            let raw = frame.raw_name.map(|r| tables.strings.intern(&r));
            if tables.functions.rename(id, name, raw) {
                self.stats.remotely_named += 1;
            }
        }
    }

    /// Stop recording and publish the final capture.
    pub fn freeze(&mut self) -> Result<Arc<Capture>> {
        self.backend.stop()?;
        self.drain()?;
        self.name_pending_frames();
        Ok(self.finish())
    }

    /// Freeze what has been drained so far, without asking the backend for
    /// anything more.
    ///
    /// For when the target is gone (see [`AcquisitionError::ends_session`]):
    /// every event already drained is as good as it was, so the capture keeps
    /// them rather than being thrown away with the session.
    ///
    /// A backend that can still read what the target left behind (see
    /// [`Backend::final_events`]) gets one last read first.
    pub fn freeze_drained(&mut self) -> Arc<Capture> {
        let report = self.ingest(|backend, sink| Ok(backend.final_events(sink)));
        let read = report.map(|r| r.events).unwrap_or(0);
        if read > 0 {
            info!(
                pid = self.pid,
                capture = %self.recorder.id(),
                events = read,
                "read what the target left behind"
            );
        } else {
            warn!(
                pid = self.pid,
                capture = %self.recorder.id(),
                "freezing without a final drain; events after the last poll are lost"
            );
        }
        self.finish()
    }

    fn finish(&mut self) -> Arc<Capture> {
        self.recording = false;

        let capture = self.recorder.freeze(clock::now());
        let counters = self.recorder.counters();
        // The counters are reported here rather than logged as they happened:
        // this is the substitute for logging in the drain loop.
        info!(
            pid = self.pid,
            capture = %capture.id(),
            samples = counters.events.samples,
            enters = counters.events.function_enters,
            exits = counters.events.function_exits,
            dropped = counters.dropped,
            threads = counters.threads,
            functions = counters.functions,
            stacks = counters.stacks,
            event_bytes = counters.event_bytes,
            calls_out_of_order = counters.calls_out_of_order,
            unmapped_frames = self.stats.unmapped_frames,
            trampoline_frames = self.stats.trampoline_frames,
            unnamed_frames = self.stats.unnamed_frames,
            truncated_stacks = self.stats.truncated_stacks,
            "capture frozen"
        );
        if counters.calls_out_of_order > 0 {
            warn!(
                pid = self.pid,
                capture = %capture.id(),
                out_of_order = counters.calls_out_of_order,
                "instrumentation events arrived out of order on their thread; \
                 the flame chart matched them at the time of the event before"
            );
        }
        if counters.dropped > 0 {
            warn!(
                pid = self.pid,
                capture = %capture.id(),
                dropped = counters.dropped,
                "the target produced events faster than they could be drained; \
                 this capture is incomplete"
            );
        }
        capture
    }

    pub fn is_recording(&self) -> bool {
        self.recording
    }

    /// The capture as it stands, without draining.
    pub fn capture(&mut self) -> Arc<Capture> {
        self.recorder.snapshot()
    }

    /// Intern the function containing `address`, resolving it if we have not
    /// seen it before.
    fn function_for(&mut self, address: u64) -> FuncId {
        let mut ingest = Ingest {
            recorder: &mut self.recorder,
            symbols: &mut self.symbols,
            frames: &mut self.frames,
            probes: &self.probes,
            probe_functions: &self.probe_functions,
            pending_remote: &mut self.pending_remote,
            scratch: &mut self.frame_scratch,
            unmapped: &mut self.unmapped,
            trampoline: &mut self.trampoline,
            stats: &mut self.stats,
            thread_names: &mut self.thread_names,
            previous_frame_instrumented: false,
        };
        ingest.function_for(address)
    }
}

/// The borrow of the session that a drain writes through.
///
/// Separate from [`Session`] because [`Backend::events`] takes the backend by
/// `&mut` and the sink by `&mut`, so the two cannot be the same object.
struct Ingest<'a> {
    recorder: &'a mut Recorder,
    symbols: &'a mut SymbolIndex,
    frames: &'a mut HashMap<u64, FuncId>,
    probes: &'a HashMap<ProbeId, FuncId>,
    probe_functions: &'a HashSet<FuncId>,
    pending_remote: &'a mut Vec<u64>,
    scratch: &'a mut Vec<FuncId>,
    unmapped: &'a mut Option<FuncId>,
    trampoline: &'a mut Option<FuncId>,
    stats: &'a mut IngestStats,
    thread_names: &'a mut HashMap<ThreadId, String>,
    /// Whether the previous (leaf-ward) frame of the stack being ingested was
    /// inside an instrumented function, or was itself a probe trampoline. See
    /// [`Ingest::frame_for`].
    previous_frame_instrumented: bool,
}

impl Ingest<'_> {
    fn placeholder(&mut self, slot: PlaceholderSlot, name: &str) -> FuncId {
        let existing = match slot {
            PlaceholderSlot::Unmapped => *self.unmapped,
            PlaceholderSlot::Trampoline => *self.trampoline,
        };
        if let Some(id) = existing {
            return id;
        }
        let tables = self.recorder.tables_mut();
        let module = tables.strings.intern("???");
        let name = tables.strings.intern(name);
        let id = tables.functions.intern(Function {
            name,
            raw_name: None,
            module,
            address: None,
            module_offset: None,
        });
        match slot {
            PlaceholderSlot::Unmapped => *self.unmapped = Some(id),
            PlaceholderSlot::Trampoline => *self.trampoline = Some(id),
        }
        id
    }

    /// Intern the function containing a runtime address.
    fn function_for(&mut self, address: u64) -> FuncId {
        if let Some(&id) = self.frames.get(&address) {
            return id;
        }
        let resolved = self.symbols.resolve(address);
        let id = match resolved {
            None => self.placeholder(PlaceholderSlot::Unmapped, "<unmapped>"),
            Some(frame) => {
                if frame.name.is_none() {
                    self.stats.unnamed_frames += 1;
                    self.pending_remote.push(address);
                }
                let tables = self.recorder.tables_mut();
                let module = tables.strings.intern(&frame.module);
                let name = tables.strings.intern(&frame.display_name());
                let raw = frame.raw_name.as_deref().map(|r| tables.strings.intern(r));
                // Identity is the function's own start, not the address the
                // sample landed on, or every instruction inside a function would
                // intern as a separate function.
                let module_offset = frame
                    .function_start
                    .map(|start| frame.module_offset - (address - start))
                    .unwrap_or(frame.module_offset);
                tables.functions.intern(Function {
                    name,
                    raw_name: raw,
                    module,
                    address: frame.function_start.or(Some(address)),
                    module_offset: Some(module_offset),
                })
            }
        };
        self.frames.insert(address, id);
        id
    }

    /// Intern one frame of a sampled stack.
    ///
    /// Handles the one artifact M1 measured where sampling and instrumentation
    /// interact. Gum replaces the return address in an instrumented function's
    /// frame with a pointer to its own return trampoline, and hides that memory
    /// from range enumeration — so a stack sampled through an instrumented
    /// function contains one address that belongs to no module, standing exactly
    /// where the function's caller should be. Recognising it by position (the
    /// frame directly outside an instrumented function) is what lets the call
    /// tree say `<probe trampoline>` instead of silently attributing the frame to
    /// nothing, or worse, dropping it and joining two unrelated frames.
    ///
    /// Trampolines chain. With `b` and `c` both instrumented and `b` calling
    /// `c`, neither function appears as a *return address* at all — `c`'s frame
    /// and `b`'s frame both hold trampoline addresses — so the stack contains
    /// two adjacent unmapped frames and only the first is directly outside a
    /// resolved instrumented function. A trampoline therefore counts as
    /// "instrumented" for the frame after it.
    fn frame_for(&mut self, address: u64, is_first: bool) -> FuncId {
        if is_first {
            self.previous_frame_instrumented = false;
        }
        let mapped = self.symbols.modules().is_mapped(address);
        let id = if mapped {
            self.function_for(address)
        } else {
            self.stats.unmapped_frames += 1;
            if self.previous_frame_instrumented {
                self.stats.trampoline_frames += 1;
                self.placeholder(PlaceholderSlot::Trampoline, "<probe trampoline>")
            } else {
                self.placeholder(PlaceholderSlot::Unmapped, "<unmapped>")
            }
        };
        self.stats.frames += 1;
        self.previous_frame_instrumented = if mapped {
            self.probe_functions.contains(&id)
        } else {
            // A trampoline is followed by another trampoline when instrumented
            // functions nest; an `<unmapped>` frame is not evidence of anything.
            Some(id) == *self.trampoline
        };
        id
    }
}

#[derive(Clone, Copy)]
enum PlaceholderSlot {
    Unmapped,
    Trampoline,
}

impl EventSink for Ingest<'_> {
    fn accept(&mut self, event: RawEvent<'_>) {
        match event {
            RawEvent::Enter {
                probe,
                thread,
                timestamp,
            }
            | RawEvent::Exit {
                probe,
                thread,
                timestamp,
            } => {
                let Some(&function) = self.probes.get(&probe) else {
                    // A probe we never recorded — an event from a previous
                    // capture's ring, most likely. Counted, not guessed at.
                    self.stats.orphan_probe_events += 1;
                    return;
                };
                let kind = match event {
                    RawEvent::Enter { .. } => EventKind::FunctionEnter(function),
                    _ => EventKind::FunctionExit(function),
                };
                self.recorder.push(Event {
                    timestamp,
                    thread,
                    cpu: None,
                    kind,
                });
            }
            RawEvent::Sample {
                thread,
                timestamp,
                frames,
                state,
                truncated,
                agent_thread,
            } => {
                if truncated {
                    self.stats.truncated_stacks += 1;
                }
                if agent_thread {
                    self.recorder.see_thread(thread, timestamp, None, true);
                }
                // Frames arrive leaf first; the stack table wants each frame's
                // caller interned before it, so walk outwards and build inwards.
                // The buffer is the session's, reused: a fresh `Vec` here would
                // be one allocation per sample.
                self.scratch.clear();
                for (i, &address) in frames.iter().enumerate() {
                    let id = self.frame_for(address, i == 0);
                    self.scratch.push(id);
                }
                let interned = self.scratch.as_slice();
                let stack = self
                    .recorder
                    .tables_mut()
                    .stacks
                    .intern_leaf_first(interned);
                let Some(stack) = stack else { return };
                self.recorder.push(Event {
                    timestamp,
                    thread,
                    cpu: None,
                    kind: EventKind::Sample(stack),
                });
                self.recorder.push(Event {
                    timestamp,
                    thread,
                    cpu: None,
                    kind: EventKind::ThreadSwitch { state },
                });
            }
            RawEvent::ThreadState {
                thread,
                timestamp,
                state,
            } => {
                self.recorder.push(Event {
                    timestamp,
                    thread,
                    cpu: None,
                    kind: EventKind::ThreadSwitch { state },
                });
            }
            RawEvent::ThreadName { thread, name } => {
                self.recorder.name_thread(thread, name);
                self.thread_names.insert(thread, name.to_string());
            }
        }
    }
}

/// A [`Symbol`] the recorder has already interned, for callers that want to
/// avoid re-interning a constant.
pub type InternedName = Symbol;

/// Thread ids seen in a capture, for callers that want them without walking the
/// whole event stream.
pub fn threads_in(capture: &Capture) -> Vec<ThreadId> {
    capture.threads().map(|t| t.id).collect()
}

/// Timestamp the session considers "now" on the capture clock.
pub fn now() -> Nanos {
    clock::now()
}

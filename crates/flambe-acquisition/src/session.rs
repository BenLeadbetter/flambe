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

use std::sync::Arc;

use flambe_flat as flat;

use flat::{FlatMap, FlatSet};

use flambe_core as core;

use crate::{
    backend::{
        AcquisitionError, Backend, DrainReport, EventSink, FunctionSpec, InstrumentedFunction,
        RawEvent, Result,
    },
    clock,
    symbols::{Module, ModuleMap, ResolvedFrame, SymbolIndex},
};
use core::{
    backend::{BackendInfo, LaunchSpec, ProbeId},
    callers::{Callers, StackRef},
    callindex::CallIndex,
    capture::{Capture, CaptureId, CaptureMeta, Recorder, RecorderCounters},
    clock::Nanos,
    event::{Event, EventKind},
    intern::{FuncId, Function, StackId, Symbol},
    thread::ThreadId,
};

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
    /// Stacks the probes have sent, this session.
    pub stacks: u64,
    /// Calls in the last frozen capture whose stack was not captured whole:
    /// lost to a lapped ring, or never taken.
    pub calls_without_stack: u64,
}

/// A stack as a probe sent it: see [`RawEvent::Stack`].
#[derive(Debug)]
struct ProbeStack {
    parent: Option<StackRef>,
    /// Return addresses, leaf first.
    frames: Box<[u64]>,
}

/// Every stack the probes have sent this session, indexed by id.
///
/// Ids are dense (see [`StackRef::index`]), so this is a `Vec` with a slot per
/// id. A slot stays empty when its stack's records were lost, or when they have
/// not been drained yet: threads' rings drain one after another, so a stack can
/// arrive after one with a larger id.
#[derive(Debug, Default)]
struct SentStacks {
    by_id: Vec<Option<ProbeStack>>,
}

impl SentStacks {
    /// How far past the last slot an id may land and still be kept.
    ///
    /// NOTE: ids are handed out in order, so a jump this far is not a gap
    /// between rings but a corrupt record, and growing the table to fit it
    /// could exhaust memory. Its stack is treated as never sent, which every
    /// call made from it reports as a call without a stack.
    const MAX_GAP: usize = 1 << 20;

    fn insert(&mut self, id: StackRef, stack: ProbeStack) {
        let index = id.index();
        if index >= self.by_id.len() + Self::MAX_GAP {
            return;
        }
        if index >= self.by_id.len() {
            self.by_id.resize_with(index + 1, || None);
        }
        self.by_id[index] = Some(stack);
    }

    fn get(&self, id: StackRef) -> Option<&ProbeStack> {
        self.by_id.get(id.index())?.as_ref()
    }

    /// One more than the largest id a stack was sent under.
    fn len(&self) -> usize {
        self.by_id.len()
    }
}

/// What [`Ingest::intern_stack`] has made of a sent stack so far.
#[derive(Debug, Clone, Copy, Default)]
enum Interned {
    #[default]
    Unvisited,
    /// Its frames, or an ancestor's, never arrived, so it is not captured.
    Uncaptured,
    Done(StackId),
}

/// An attachment to a process.
pub struct Session {
    pid: u32,
    backend: Box<dyn Backend>,
    symbols: SymbolIndex,
    recorder: Recorder,
    /// Runtime address to interned function. The reason ingest is a binary
    /// search per frame rather than a symbol lookup per frame.
    ///
    /// NOTE: a flat map, though it grows while recording: it holds the call
    /// sites on instrumented calls' stacks, which is hundreds to a few
    /// thousand, and each is inserted once.
    frames: FlatMap<u64, FuncId>,
    probes: FlatMap<ProbeId, FuncId>,
    /// The instrumented set as *functions* rather than probes. Redundant with
    /// `probes`' values and kept anyway: ingest asks "is this frame an
    /// instrumented function?" once per sampled frame, and answering it by
    /// scanning `probes` made ingest O(frames x probes).
    probe_functions: FlatSet<FuncId>,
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
    thread_names: FlatMap<ThreadId, String>,
    /// Every stack the probes have sent this session. A probe sends a stack
    /// once and refers to it by id from then on, in this capture or a later
    /// one, so these outlive captures. Interned into a capture's tables as it
    /// freezes: see [`Session::freeze`].
    stacks: SentStacks,
    /// Probes waiting for their module to load, with what was asked for:
    /// see [`Session::instrument_when_loaded`].
    waiting: FlatMap<ProbeId, FunctionSpec>,
    /// Set when a probe was placed as its module loaded, so the module map
    /// is out of date.
    modules_stale: bool,
    /// Waiting probes placed since [`Session::take_placed`] last asked, with
    /// where they went.
    placed: Vec<(ProbeId, u64)>,
}

/// Where [`Session::instrument_when_loaded`] put a probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placement {
    /// On the live target now.
    Placed(InstrumentedFunction),
    /// Waiting for its module to load.
    Waiting(ProbeId),
}

impl Session {
    /// Attach to a running process with the default backend for this platform.
    #[cfg(target_os = "macos")]
    pub fn attach(pid: u32) -> Result<Session> {
        use crate::backends::frida::FridaBackend;

        let backend = FridaBackend::attach(pid)?;
        Session::with_backend(pid, Box::new(backend))
    }

    /// Start `spec`'s program suspended, with the default backend for this
    /// platform.
    ///
    /// It runs only once [`Session::resume`] is called, so whatever is
    /// instrumented, and a capture started, before then covers its whole run.
    #[cfg(target_os = "macos")]
    pub fn launch(spec: &LaunchSpec) -> Result<Session> {
        use crate::backends::frida::{AttachOptions, FridaBackend};

        let backend = FridaBackend::launch(spec, AttachOptions::default())?;
        Session::with_backend(backend.pid(), Box::new(backend))
    }

    /// Let a target started by [`Session::launch`] run.
    pub fn resume(&mut self) -> Result<()> {
        self.backend.resume()
    }

    /// End a target started by [`Session::launch`], at once. What it recorded
    /// is still read by [`Session::freeze_drained`].
    pub fn kill(&mut self) -> Result<()> {
        self.backend.kill()
    }

    /// Whether the target is still there, without asking it anything: for
    /// noticing it has gone while nothing is recording.
    pub fn alive(&mut self) -> Result<()> {
        self.backend.alive()
    }

    /// The waiting probes placed since this was last asked, with where they
    /// went.
    pub fn take_placed(&mut self) -> Vec<(ProbeId, u64)> {
        std::mem::take(&mut self.placed)
    }

    /// Attach with a backend chosen by the caller. Also how the session is
    /// tested without a live process.
    pub fn with_backend(pid: u32, mut backend: Box<dyn Backend>) -> Result<Session> {
        let modules = backend.modules().unwrap_or_else(|e| {
            tracing::warn!(pid, "could not read the target's module map: {e}");
            ModuleMap::default()
        });
        tracing::debug!(pid, modules = modules.len(), "module map read");

        let meta = CaptureMeta {
            pid,
            backend: backend.info().name.clone(),
            started_at: clock::now(),
            frozen_at: None,
            wall_clock_unix_nanos: clock::wall_clock_now(),
            probe_cost: backend.info().probe_cost,
            instrumented: rpds::VectorSync::new_sync(),
        };

        Ok(Session {
            pid,
            backend,
            symbols: SymbolIndex::new(modules),
            recorder: Recorder::new(meta),
            frames: FlatMap::default(),
            probes: FlatMap::default(),
            probe_functions: FlatSet::new(),
            pending_remote: Vec::new(),
            frame_scratch: Vec::new(),
            unmapped: None,
            trampoline: None,
            stats: IngestStats::default(),
            recording: false,
            thread_names: FlatMap::default(),
            stacks: SentStacks::default(),
            waiting: FlatMap::default(),
            modules_stale: false,
            placed: Vec::new(),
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
        let function = self.function_starting_at(address);
        self.probes.insert(instrumented.probe, function);
        self.probe_functions.insert(function);
        self.recorder
            .set_instrumented(self.probes.values().copied());
        Ok(instrumented)
    }

    /// Add a function to the instrumented set now if its module is loaded,
    /// or as it loads (launch mode, issue #18).
    ///
    /// Only a [`FunctionSpec::ModuleOffset`], which names its module, can
    /// wait: any other spec is [`Session::instrument`]. A waiting probe is in
    /// [`Session::waiting`] until its module loads. It goes on before the
    /// module's initialisers run, so every call into the module is traced.
    pub fn instrument_when_loaded(&mut self, spec: &FunctionSpec) -> Result<Placement> {
        let FunctionSpec::ModuleOffset { module, .. } = spec else {
            return self.instrument(spec).map(Placement::Placed);
        };
        if !self.has_module(module) {
            // NOTE: the map is read when the session starts, and the module
            // may have loaded since.
            self.refresh_modules()?;
        }
        if self.has_module(module) {
            return self.instrument(spec).map(Placement::Placed);
        }
        let probe = self.backend.instrument_when_loaded(spec)?;
        self.waiting.insert(probe, spec.clone());
        Ok(Placement::Waiting(probe))
    }

    /// The probes waiting for their module to load, with what was asked for.
    pub fn waiting(&self) -> Vec<(ProbeId, FunctionSpec)> {
        self.backend.waiting()
    }

    fn has_module(&self, name: &str) -> bool {
        self.symbols.modules().iter().any(|m| &*m.name == name)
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
                        tracing::debug!(
                            %name,
                            address,
                            "resolved through the target, not from disk"
                        );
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
        self.waiting.remove(&probe);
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
        self.forget_placed_while_idle();
        self.read_loaded_modules();
        let meta = CaptureMeta {
            pid: self.pid,
            backend: self.backend.info().name.clone(),
            started_at: clock::now(),
            frozen_at: None,
            wall_clock_unix_nanos: clock::wall_clock_now(),
            probe_cost: self.backend.info().probe_cost,
            instrumented: rpds::VectorSync::new_sync(),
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
        self.stats = IngestStats {
            stacks: self.stats.stacks,
            ..IngestStats::default()
        };
        self.recording = true;

        // Re-establish the probe-to-function mapping against the new tables.
        for instrumented in self.backend.instrumented() {
            // A probe is at its function's first instruction, so its
            // address is where the function starts, symbols or none.
            let function = self.function_starting_at(instrumented.address);
            self.probes.insert(instrumented.probe, function);
            self.probe_functions.insert(function);
        }
        self.recorder
            .set_instrumented(self.probes.values().copied());

        let id = self.recorder.id();
        tracing::info!(
            pid = self.pid,
            capture = %id,
            probes = self.probes.len(),
            "capture started"
        );
        Ok(id)
    }

    /// Drain the backend and publish the capture as it stands.
    ///
    /// Called at UI rate by the acquisition effect. Everything expensive that
    /// can be deferred out of the per-event path happens here instead: the
    /// batched round trip that names frames the host could not.
    pub fn poll(&mut self) -> Result<Arc<Capture>> {
        self.drain()?;
        self.read_loaded_modules();
        self.name_pending_frames();
        Ok(self.recorder.snapshot())
    }

    /// Re-read the module map once a probe has gone on as its module loaded,
    /// so that stacks through that module resolve.
    fn read_loaded_modules(&mut self) {
        if !std::mem::take(&mut self.modules_stale) {
            return;
        }
        if let Err(e) = self.refresh_modules() {
            tracing::warn!(pid = self.pid, "could not re-read the module map: {e}");
        }
    }

    /// Forget the waiting probes the backend has placed while no capture was
    /// recording, whose placement no drain carried.
    fn forget_placed_while_idle(&mut self) {
        let waiting = self.backend.waiting();
        let placed: Vec<ProbeId> = self
            .waiting
            .keys()
            .filter(|probe| !waiting.iter().any(|(p, _)| p == *probe))
            .copied()
            .collect();
        if placed.is_empty() {
            return;
        }
        for instrumented in self.backend.instrumented() {
            if placed.contains(&instrumented.probe) {
                self.placed.push((instrumented.probe, instrumented.address));
            }
        }
        self.waiting.retain(|probe, _| !placed.contains(probe));
        self.modules_stale = true;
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
            probes: &mut self.probes,
            probe_functions: &mut self.probe_functions,
            waiting: &mut self.waiting,
            modules_stale: &mut self.modules_stale,
            placed: &mut self.placed,
            pending_remote: &mut self.pending_remote,
            scratch: &mut self.frame_scratch,
            unmapped: &mut self.unmapped,
            trampoline: &mut self.trampoline,
            stats: &mut self.stats,
            thread_names: &mut self.thread_names,
            stacks: &mut self.stacks,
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
                tracing::warn!("naming frames through the target failed: {e}");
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
    ///
    /// This is when the stacks of the capture's calls are interned, from what
    /// the probes sent (see [`flambe_core::callers`]): every call's stack has arrived
    /// by the last drain, which a drain during recording cannot promise.
    pub fn freeze(&mut self) -> Result<Arc<Capture>> {
        self.backend.stop()?;
        self.drain()?;
        self.read_loaded_modules();
        self.resolve_stacks();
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
            tracing::info!(
                pid = self.pid,
                capture = %self.recorder.id(),
                events = read,
                "read what the target left behind"
            );
        } else {
            tracing::warn!(
                pid = self.pid,
                capture = %self.recorder.id(),
                "freezing without a final drain; events after the last poll are lost"
            );
        }
        self.resolve_stacks();
        self.finish()
    }

    /// Intern the stack of every call in the capture, and count how each
    /// function was reached.
    ///
    /// Costs a pass over the capture's calls, once, as it freezes.
    fn resolve_stacks(&mut self) {
        let counted = count_by_stack(&self.recorder.calls());

        let mut interned = vec![Interned::Unvisited; self.stacks.len()];
        let mut sink = self.sink();
        let counted: Vec<(FuncId, Option<StackId>, u64)> = counted
            .into_iter()
            .map(|(func, stack, calls)| {
                let stack = stack.and_then(|stack| sink.intern_stack(stack, &mut interned));
                (func, stack, calls)
            })
            .collect();
        self.stats.calls_without_stack = counted
            .iter()
            .filter(|(_, stack, _)| stack.is_none())
            .map(|(_, _, calls)| calls)
            .sum();
        let stacks = interned
            .iter()
            .enumerate()
            .filter_map(|(index, interned)| match *interned {
                Interned::Done(id) => Some((StackRef::from_index(index), id)),
                Interned::Unvisited | Interned::Uncaptured => None,
            })
            .collect();
        self.recorder.set_stacks(stacks, Callers::new(counted));
    }

    fn finish(&mut self) -> Arc<Capture> {
        self.recording = false;
        let capture = self.recorder.freeze(clock::now());
        self.report_freeze(&capture);
        capture
    }

    /// Log what went into a capture as it freezes, and warn of what it lacks.
    ///
    /// The counters are reported here rather than logged as they happened:
    /// this is the substitute for logging in the drain loop.
    fn report_freeze(&self, capture: &Capture) {
        let counters = self.recorder.counters();
        tracing::info!(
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
            probe_stacks = self.stats.stacks,
            calls_without_stack = self.stats.calls_without_stack,
            "capture frozen"
        );
        if self.stats.stacks > 0 && self.stats.calls_without_stack > 0 {
            tracing::warn!(
                pid = self.pid,
                capture = %capture.id(),
                calls = self.stats.calls_without_stack,
                "some calls' stacks were not captured; the call-stack tab says so for them"
            );
        }
        if counters.calls_out_of_order > 0 {
            tracing::warn!(
                pid = self.pid,
                capture = %capture.id(),
                out_of_order = counters.calls_out_of_order,
                "instrumentation events arrived out of order on their thread; \
                 the flame chart matched them at the time of the event before"
            );
        }
        if counters.dropped > 0 {
            tracing::warn!(
                pid = self.pid,
                capture = %capture.id(),
                dropped = counters.dropped,
                "the target produced events faster than they could be drained; \
                 this capture is incomplete"
            );
        }
    }

    pub fn is_recording(&self) -> bool {
        self.recording
    }

    /// The capture as it stands, without draining.
    pub fn capture(&mut self) -> Arc<Capture> {
        self.recorder.snapshot()
    }

    /// Intern the function that starts at `address`, resolving it if we have
    /// not seen it before.
    fn function_starting_at(&mut self, address: u64) -> FuncId {
        self.sink().function_starting_at(address)
    }

    /// The session, borrowed as a drain writes through it, with no drain.
    fn sink(&mut self) -> Ingest<'_> {
        Ingest {
            recorder: &mut self.recorder,
            symbols: &mut self.symbols,
            frames: &mut self.frames,
            probes: &mut self.probes,
            probe_functions: &mut self.probe_functions,
            waiting: &mut self.waiting,
            modules_stale: &mut self.modules_stale,
            placed: &mut self.placed,
            pending_remote: &mut self.pending_remote,
            scratch: &mut self.frame_scratch,
            unmapped: &mut self.unmapped,
            trampoline: &mut self.trampoline,
            stats: &mut self.stats,
            thread_names: &mut self.thread_names,
            stacks: &mut self.stacks,
            previous_frame_instrumented: false,
        }
    }
}

/// The borrow of the session that a drain writes through.
///
/// Separate from [`Session`] because [`Backend::events`] takes the backend by
/// `&mut` and the sink by `&mut`, so the two cannot be the same object.
struct Ingest<'a> {
    recorder: &'a mut Recorder,
    symbols: &'a mut SymbolIndex,
    frames: &'a mut FlatMap<u64, FuncId>,
    probes: &'a mut FlatMap<ProbeId, FuncId>,
    probe_functions: &'a mut FlatSet<FuncId>,
    waiting: &'a mut FlatMap<ProbeId, FunctionSpec>,
    modules_stale: &'a mut bool,
    placed: &'a mut Vec<(ProbeId, u64)>,
    pending_remote: &'a mut Vec<u64>,
    scratch: &'a mut Vec<FuncId>,
    unmapped: &'a mut Option<FuncId>,
    trampoline: &'a mut Option<FuncId>,
    stats: &'a mut IngestStats,
    thread_names: &'a mut FlatMap<ThreadId, String>,
    stacks: &'a mut SentStacks,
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
        self.intern_function(address, None)
    }

    /// Intern the function that starts at a runtime address.
    fn function_starting_at(&mut self, address: u64) -> FuncId {
        self.intern_function(address, Some(address))
    }

    /// Intern the function containing `address`, which starts at `start` if
    /// the symbols do not say where.
    fn intern_function(&mut self, address: u64, start: Option<u64>) -> FuncId {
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
                    // Only where the function starts is known. A
                    // probe goes at a function's first instruction, and an
                    // address in the middle of one is no place for it.
                    address: frame.function_start.or(start),
                    module_offset: Some(module_offset),
                })
            }
        };
        self.frames.insert(address, id);
        id
    }

    /// Intern the stack a probe sent as `stack`, and the stacks it is nested
    /// in, into the capture's tables.
    ///
    /// `interned` holds what is done already, by stack index, with a slot for
    /// every id sent. A stack whose frames, or whose parent's, never arrived is
    /// [`Interned::Uncaptured`]. It is never cut short and passed off as whole.
    fn intern_stack(&mut self, stack: StackRef, interned: &mut [Interned]) -> Option<StackId> {
        // The chain from this stack out to one already interned, or to the
        // thread's entry.
        let mut chain = Vec::new();
        let mut next = Some(stack);
        let mut prefix = None;
        while let Some(at) = next {
            match interned.get(at.index()).copied().unwrap_or_default() {
                Interned::Done(id) => {
                    prefix = Some(id);
                    break;
                }
                Interned::Uncaptured => {
                    // An ancestor was not captured, so neither is this.
                    mark_uncaptured(interned, &chain);
                    return None;
                }
                Interned::Unvisited => {}
            }
            // NOTE: a stack's parent was entered first, so its id is the
            // smaller. Anything else is not a stack a probe sent, and is not
            // followed, so a bad parent cannot send this round for ever.
            let sent = self
                .stacks
                .get(at)
                .filter(|sent| sent.parent.is_none_or(|parent| parent < at));
            let Some(sent) = sent else {
                chain.push(at);
                mark_uncaptured(interned, &chain);
                return None;
            };
            chain.push(at);
            next = sent.parent;
        }

        // Outermost first: each stack extends the one it is nested in.
        for &at in chain.iter().rev() {
            let frames = self.stacks.get(at).expect("in the chain").frames.clone();
            for &address in frames.iter().rev() {
                let frame = self.probe_frame(address);
                prefix = Some(self.recorder.tables_mut().stacks.push(prefix, frame));
            }
            interned[at.index()] = prefix.map_or(Interned::Uncaptured, Interned::Done);
        }
        prefix
    }

    /// Intern one return address of a probe's stack.
    ///
    /// Unlike a sampled stack's, none is ever a probe trampoline: the probe's
    /// walk stops at the nearest instrumented caller, before the frame whose
    /// return address Frida swapped for its own (docs/spike-call-stacks.md).
    fn probe_frame(&mut self, address: u64) -> FuncId {
        self.stats.frames += 1;
        if !self.symbols.modules().is_mapped(address) {
            self.stats.unmapped_frames += 1;
            return self.placeholder(PlaceholderSlot::Unmapped, "<unmapped>");
        }
        // NOTE: a return address is the instruction after the call. After a
        // call that never returns it can be the first of the next function, so
        // the call itself, a byte back, is what names the caller.
        self.function_for(address - 1)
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
                stack,
            } => self.function_event(probe, thread, timestamp, EventKind::FunctionEnter, stack),
            RawEvent::Exit {
                probe,
                thread,
                timestamp,
            } => self.function_event(probe, thread, timestamp, EventKind::FunctionExit, None),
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
                let Some(stack) = self.intern_sample(frames) else {
                    return;
                };
                self.push(thread, timestamp, EventKind::Sample(stack));
                self.push(thread, timestamp, EventKind::ThreadSwitch { state });
            }
            RawEvent::ThreadState {
                thread,
                timestamp,
                state,
            } => self.push(thread, timestamp, EventKind::ThreadSwitch { state }),
            RawEvent::ThreadName { thread, name } => {
                self.recorder.name_thread(thread, name);
                self.thread_names.insert(thread, name.to_string());
            }
            RawEvent::ProbePlaced { probe, address } => self.placed(probe, address),
            RawEvent::Stack {
                id, parent, frames, ..
            } => {
                self.stats.stacks += 1;
                self.stacks.insert(
                    id,
                    ProbeStack {
                        parent,
                        frames: frames.into(),
                    },
                );
            }
        }
    }
}

impl Ingest<'_> {
    /// A waiting probe went on at `address` as its module loaded: its calls
    /// from here on are its function's.
    fn placed(&mut self, probe: ProbeId, address: u64) {
        let Some(spec) = self.waiting.remove(&probe) else {
            return;
        };
        let function = self.placed_function(&spec, address);
        self.probes.insert(probe, function);
        self.probe_functions.insert(function);
        self.recorder
            .set_instrumented(self.probes.values().copied());
        *self.modules_stale = true;
        self.placed.push((probe, address));
    }

    /// The function a probe placed at `address` is on.
    ///
    /// The module has only just loaded, so the symbols have not read it, and
    /// the function goes by its spec until it is named through the target
    /// ([`Session::poll`]).
    fn placed_function(&mut self, spec: &FunctionSpec, address: u64) -> FuncId {
        if self.symbols.resolve(address).is_some() {
            return self.function_starting_at(address);
        }
        let FunctionSpec::ModuleOffset { module, offset } = spec else {
            return self.function_starting_at(address);
        };
        let tables = self.recorder.tables_mut();
        let function = Function {
            name: tables.strings.intern(&spec.to_string()),
            raw_name: None,
            module: tables.strings.intern(module),
            address: Some(address),
            module_offset: Some(*offset),
        };
        let id = tables.functions.intern(function);
        self.frames.insert(address, id);
        self.pending_remote.push(address);
        id
    }

    /// Record an event on a thread that carries no stack.
    fn push(&mut self, thread: ThreadId, timestamp: Nanos, kind: EventKind) {
        self.recorder.push(Event {
            timestamp,
            thread,
            cpu: None,
            kind,
        });
    }

    /// Record an entry or a return of the function `probe` is on, as `kind`
    /// says, with the stack an entry came with.
    fn function_event(
        &mut self,
        probe: ProbeId,
        thread: ThreadId,
        timestamp: Nanos,
        kind: fn(FuncId) -> EventKind,
        stack: Option<StackRef>,
    ) {
        let Some(&function) = self.probes.get(&probe) else {
            // A probe we never recorded — an event from a previous capture's
            // ring, most likely. Counted, not guessed at.
            self.stats.orphan_probe_events += 1;
            return;
        };
        let event = Event {
            timestamp,
            thread,
            cpu: None,
            kind: kind(function),
        };
        self.recorder.push_with_stack(event, stack);
    }

    /// Intern a sampled stack, given leaf first.
    fn intern_sample(&mut self, frames: &[u64]) -> Option<StackId> {
        // The stack table wants each frame's caller interned before it, so walk
        // outwards and build inwards. The buffer is the session's, reused: a
        // fresh `Vec` here would be one allocation per sample.
        self.scratch.clear();
        for (i, &address) in frames.iter().enumerate() {
            let id = self.frame_for(address, i == 0);
            self.scratch.push(id);
        }
        self.recorder
            .tables_mut()
            .stacks
            .intern_leaf_first(self.scratch.as_slice())
    }
}

/// A [`Symbol`] the recorder has already interned, for callers that want to
/// avoid re-interning a constant.
pub type InternedName = Symbol;

/// Mark every stack in `chain` as not captured. An id past the end of
/// `interned` was never sent, so there is nothing to mark.
fn mark_uncaptured(interned: &mut [Interned], chain: &[StackRef]) {
    for stack in chain {
        if let Some(slot) = interned.get_mut(stack.index()) {
            *slot = Interned::Uncaptured;
        }
    }
}

/// How many calls each function had from each stack, as `(func, stack, calls)`.
///
/// A sort and one pass over the runs, rather than a hash map: the pairs are
/// eight bytes each, and a capture holds far more calls than distinct pairs.
fn count_by_stack(calls: &CallIndex) -> Vec<(FuncId, Option<StackRef>, u64)> {
    let mut pairs: Vec<(FuncId, Option<StackRef>)> = calls
        .threads()
        .flat_map(|(_, thread)| thread.rows())
        .flat_map(|row| row.iter())
        // A call already running when recording began was entered unseen, so
        // there is no stack of it to count.
        .filter(|slot| !slot.open.left)
        .map(|slot| (slot.func, slot.stack))
        .collect();
    pairs.sort_unstable();
    pairs
        .chunk_by(|a, b| a == b)
        .map(|run| (run[0].0, run[0].1, run.len() as u64))
        .collect()
}

/// Thread ids seen in a capture, for callers that want them without walking the
/// whole event stream.
pub fn threads_in(capture: &Capture) -> Vec<ThreadId> {
    capture.threads().map(|t| t.id).collect()
}

/// Timestamp the session considers "now" on the capture clock.
pub fn now() -> Nanos {
    clock::now()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sent(parent: u32, frames: &[u64]) -> ProbeStack {
        ProbeStack {
            parent: StackRef::new(parent),
            frames: frames.into(),
        }
    }

    fn id(id: u32) -> StackRef {
        StackRef::new(id).expect("a non-zero id")
    }

    #[test]
    fn sent_stacks_arrive_in_any_order_and_leave_gaps() {
        let mut stacks = SentStacks::default();
        stacks.insert(id(3), sent(1, &[0x30]));
        stacks.insert(id(1), sent(0, &[0x10]));

        assert_eq!(stacks.len(), 3, "a slot for every id up to the largest");
        assert_eq!(stacks.get(id(3)).map(|s| s.parent), Some(StackRef::new(1)));
        assert_eq!(stacks.get(id(1)).map(|s| &*s.frames), Some(&[0x10][..]));
        assert!(stacks.get(id(2)).is_none(), "2 never arrived");
        assert!(stacks.get(id(9)).is_none(), "nor did anything past the end");
    }

    #[test]
    fn a_sent_stack_with_a_corrupt_id_is_not_kept() {
        let mut stacks = SentStacks::default();
        let corrupt = id(u32::try_from(SentStacks::MAX_GAP).expect("fits") + 1);
        stacks.insert(corrupt, sent(0, &[0x10]));

        assert_eq!(stacks.len(), 0, "the table did not grow to fit it");
        assert!(stacks.get(corrupt).is_none());
    }
}

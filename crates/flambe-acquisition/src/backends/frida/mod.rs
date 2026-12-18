//! The Frida backend: instrumentation and thread states from one agent.
//!
//! M0 chose Frida as the primary backend — it clears the exit criterion
//! unprivileged, with SIP enabled — and this is its implementation behind
//! [`Backend`]. Both halves of the event stream come from the same agent
//! (`agent.js`), which is what makes "thread states and instrumentation are one
//! timeline" true by construction rather than by conversion: both stamp
//! `CLOCK_UPTIME_RAW` and both identify threads by Mach thread port.
//!
//! The agent polls thread run states; the poll never suspends a thread or walks
//! a stack, so this backend produces no [`RawEvent::Sample`]s. The stack-walking
//! sampler M1 built was removed on 2026-11-13, when the views became
//! instrumented-only (docs/design.md). The agent suspends the target's threads
//! only while a probe goes on or comes off, to hold them clear of the code
//! being patched (issue #32, docs/m1-acquisition.md).
//!
//! # How events reach the host
//!
//! The agent writes events into three rings: instrumentation, thread states,
//! and the stacks its probes take at each instrumented function's entry
//! ([`stacks`]).
//! The host creates them in shared memory ([`crate::shared`]) and reads them
//! where they lie, so no event crosses Frida's RPC boundary, and RPC is left
//! for control. Before that, every event crossed it as a JSON number, and that
//! capped the whole product at ~230k events/s (docs/design.md §9 Q12). If the agent
//! cannot map the region, the rings live in its own memory and the old `drain`
//! RPC carries them: slower, but the attach still works. [`Transport`] says
//! which, and [`FridaBackend::attach_with`] can ask for the slow one.
//!
//! # Why this is an actor
//!
//! `frida::Script` holds `Rc<RefCell<..>>`, so it is not `Send`, and frida-core
//! is happier when one thread owns a session for its lifetime. So a dedicated
//! thread owns the runtime, device, session and script, and [`FridaBackend`] is
//! a handle that sends it commands. That also gives teardown one obvious place
//! to happen — see [`Drop`] and the note on `frida-helper` lifetime below.
//!
//! # `frida-helper` lifetime
//!
//! M0 found that Frida leaks a `frida-helper` process per session and does not
//! reap them (55 accumulated over the spike). Three things here address it: the
//! `Frida` runtime is obtained **once per process** rather than per session,
//! shutdown unloads the script and detaches the session explicitly instead of
//! letting the process exit do it, and the device manager is closed at process
//! exit, which is what makes the helper itself exit (see [`ManagerHandle`]). A
//! process killed with `SIGKILL` still orphans its helper.
//! [`helper_process_count`] exists so a session can check, and warn, rather than
//! assume.
//!
//! # A target that goes away
//!
//! frida-rust 0.17.2's `Exports::call` posts the RPC and then waits for the
//! reply with no timeout. A target that exits, or is stopped, mid-call never
//! replies, so that wait never ends (issue #1). Two things keep it from taking
//! Flambé down with it. The agent thread checks `Session::is_detached` around
//! every call, so a target that has already gone is reported at once as
//! [`AcquisitionError::TargetExited`]. And the host never waits on the agent
//! thread for longer than [`CALL_TIMEOUT`]: past that, the backend gives up on
//! the target for good and leaves the agent thread parked in its call.
//!
//! A parked call also blocks closing the device manager at exit, because that
//! detaches every session and detaching waits on the target too. So once any
//! call has been given up on, the close is skipped (see [`GAVE_UP`]), and this
//! process's `frida-helper` may then outlive it.
//!
//! # The helper's directory
//!
//! frida-core writes the helper and agent, ~47 MB, into a directory that only
//! closing the device manager removes. Flambé names it `flambe-<pid>` so that
//! one left by a Flambé that did not close is known for stale and removed: see
//! the `cache` module (issue #40).

mod cache;
mod stacks;

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tracing::{debug, error, info, warn};

use flambe_walk as walk;

use flambe_core as core;

use crate::{
    backend::{
        AcquisitionError, Backend, DrainReport, EventSink, FunctionSpec, InstrumentedFunction,
        RawEvent, Result,
    },
    shared::{
        SharedRegion,
        ring::{self, Record, RingLayout, RingReader, Uncommitted},
    },
    symbols::{Module, ModuleMap, ResolvedFrame, SymbolIndex, demangle},
};
use core::{
    backend::{BackendInfo, Capabilities, LaunchSpec, ProbeId, SchedulingFidelity},
    callers::StackRef,
    clock::Nanos,
    cost::ProbeCost,
    event::RunState,
    thread::{ThreadId, ThreadIdSpace},
};

const AGENT: &str = include_str!("agent.js");

/// The probe's C, but for its stack walk, compiled by Frida's tcc in the
/// target behind [`flambe_walk::C_SOURCE`] ([`probe_c`]).
///
/// It is a file of its own so that it reads, diffs and formats as C. A
/// CModule takes its source as a string and tcc can include only Frida's own
/// headers, so the host embeds it in the agent script ([`agent_script`]).
const PROBE_C: &str = include_str!("probe.c");

/// The agent script with the probe's C ([`probe_c`]) and the assembled walk
/// defined, as the agent expects.
///
/// NOTE: the definitions are appended, not prepended, so that the agent's
/// `'use strict'` stays its first statement. JSON is also a JS literal.
fn agent_script() -> String {
    let probe_c = Value::String(probe_c());
    let walk = walk_literal();
    format!("{AGENT}\nconst PROBE_C = {probe_c};\nconst WALK = {walk};\n")
}

/// The probe's whole C source: the stack walk, which defines what the rest
/// uses of it, then the rest.
fn probe_c() -> String {
    format!("{}\n{PROBE_C}", walk::C_SOURCE)
}

/// The host's assembled stack walk as the agent's `WALK`: its architecture and
/// its bytes, or null if there is none for this host.
fn walk_literal() -> Value {
    match walk::code() {
        Some(code) => json!({ "arch": code.arch, "code": code.bytes }),
        None => Value::Null,
    }
}

/// Instrumentation ring: 2^20 records of 24 bytes, 24 MiB in the target and
/// mapped again in the host.
///
/// With shared memory, reading is no longer the limit; this is. The
/// writers must not lap the reader between drains, ~33 ms apart. Measured in
/// release (`docs/spike-shared-memory.md`): 2^18 dropped events above ~3M
/// events/s, 2^20 carries 5.5M with none dropped, and 2^21 carried 15.9M, the
/// most the test target can produce.
const INSTRUMENTATION_CAPACITY: u32 = 1 << 20;

/// Thread-state ring: 2^14 records, 384 KiB. At 1 kHz over a dozen threads,
/// over a second between drains.
const STATE_CAPACITY: u32 = 1 << 14;

/// Stacks ring: 2^16 records, 1.5 MiB. A stack is sent once per thread, so this
/// carries a burst of new stacks, not a stream: a thousand stacks of 64 frames
/// between two drains.
const STACK_CAPACITY: u32 = 1 << 16;

/// With shared rings no drain asks the agent for anything, so the list of
/// Frida's own threads that the poller must skip is refreshed this often
/// instead.
const DENY_REFRESH: Duration = Duration::from_secs(1);

/// How drained events reach the host. See the module docs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    /// The rings are in memory the host maps, and read where they lie.
    SharedMemory,
    /// The rings are the agent's own, and each drain carries them across
    /// Frida's RPC as JSON.
    Rpc,
}

/// How the probe walks the stack at each instrumented call.
///
/// The probe is C that Frida compiles with tcc inside the target, and
/// tcc does not optimise, which matters most in the walk: ~2 ns a frame
/// against ~0.6 ns optimised (issue #35). So the host also has the walk in
/// assembly (the `flambe-walk` crate), and the agent copies it into the target,
/// checks it against the C one, and uses it if it agrees. The C walk is the
/// fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StackWalk {
    /// The host's walk, assembled for the target's architecture.
    Assembled,
    /// The C walk, compiled by tcc with the rest of the probe.
    Compiled,
}

/// What to ask for when attaching. Each is only asked for: what the backend
/// got is on [`FridaBackend::transport`] and [`FridaBackend::stack_walk`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttachOptions {
    pub transport: Transport,
    pub stack_walk: StackWalk,
}

impl Default for AttachOptions {
    fn default() -> AttachOptions {
        AttachOptions {
            transport: Transport::SharedMemory,
            stack_walk: StackWalk::Assembled,
        }
    }
}

/// The rings, when they are shared.
struct SharedRings {
    events: RingReader,
    states: RingReader,
    stacks: RingReader,
    /// Reused across reads so a read allocates nothing steady-state.
    records: Vec<Record>,
    deny_refreshed: Instant,
}

/// Default thread-state poll interval: 1 kHz per thread, the rate the agent's
/// C loop was measured holding to within 0.04% when it also walked stacks.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(1);

/// The longest the host waits on any one call into the target.
///
/// The slowest call measured is a drain under a heavy instrumented set,
/// at a mean of 76 ms (`docs/m1-acquisition.md`), so this is over twenty times
/// that. It is also how long a quit can take when the target dies mid-call.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(2);

/// The process-wide Frida runtime.
///
/// Deliberately one per process: `Frida` is a unit struct whose real content is
/// frida-core's global state, and obtaining it repeatedly is what multiplies
/// `frida-helper` processes.
fn runtime() -> &'static frida::Frida {
    static RUNTIME: OnceLock<frida::Frida> = OnceLock::new();
    // SAFETY: `frida_init` is idempotent and documented as safe to call more
    // than once; `OnceLock` means we call it exactly once regardless.
    RUNTIME.get_or_init(|| unsafe { frida::Frida::obtain() })
}

/// The process-wide `DeviceManager`, closed only at process exit.
///
/// `DeviceManager::drop` calls `frida_device_manager_close_sync`, which closes
/// the **process-wide** manager. A per-session manager therefore works exactly
/// once — the second `attach` in the same process fails with "Failed to attach",
/// which is what the integration tests found. So there is one manager, leaked,
/// for the life of the process.
///
/// It must still be closed before the process ends, because closing it is what
/// tells this process's `frida-helper` to exit. Left open, the helper is orphaned
/// to launchd and holds the stdout and stderr it inherited, so a pipeline
/// reading Flambé's output never sees EOF (issue #2). [`close_device_manager`]
/// does it from `atexit`, and sets this to `None` so nothing uses it afterwards.
struct ManagerHandle(Option<*mut frida::DeviceManager<'static>>);

// SAFETY: frida-core's device manager is internally thread-safe — it owns a
// GLib main loop and the `_sync` entry points marshal onto it. The Rust type is
// not `Send`/`Sync` only because it holds a raw pointer. The handle is reachable
// solely through the `Mutex` below, so at most one thread touches it at a time,
// and it is destroyed only by `close_device_manager`, under that same lock.
unsafe impl Send for ManagerHandle {}
unsafe impl Sync for ManagerHandle {}

static MANAGER: OnceLock<Mutex<ManagerHandle>> = OnceLock::new();

/// Held by the agent thread that is connecting to its target: see
/// `agent_thread`.
static CONNECTING: Mutex<()> = Mutex::new(());

/// Set once any backend in this process has given up on a call into its target.
///
/// Closing the device manager detaches every session, and detaching waits on the
/// target, so with a call parked on a target that will never answer the close
/// never returns and the process never exits. Skipping it costs at most an
/// orphaned `frida-helper`; not skipping it costs the exit.
static GAVE_UP: AtomicBool = AtomicBool::new(false);

fn device_manager() -> &'static Mutex<ManagerHandle> {
    MANAGER.get_or_init(|| {
        cache::claim();
        cache::sweep_in_background();
        let manager = Box::into_raw(Box::new(frida::DeviceManager::obtain(runtime())));
        // SAFETY: `atexit` is libSystem's, and `close_device_manager` is an
        // `extern "C" fn()` that does not unwind. `get_or_init` runs this once.
        if unsafe { atexit(close_device_manager) } != 0 {
            warn!("could not register the frida-helper cleanup; helpers will outlive this process");
        }
        Mutex::new(ManagerHandle(Some(manager)))
    })
}

unsafe extern "C" {
    fn atexit(callback: extern "C" fn()) -> std::ffi::c_int;
}

/// Close the process-wide `DeviceManager`, so this process's `frida-helper` exits.
///
/// Runs from `atexit`, so it covers a normal return from `main`, the end of a
/// test binary and `std::process::exit`. It cannot run on `SIGKILL` or an abort,
/// and helpers orphaned that way are still left behind. Measured at about 3 ms,
/// including with a session still attached and its script loaded.
///
/// When the close is skipped ([`GAVE_UP`]), the helper's directory is removed
/// here instead, as the close would have.
extern "C" fn close_device_manager() {
    let Some(mutex) = MANAGER.get() else {
        return;
    };
    if GAVE_UP.load(Ordering::Acquire) {
        // NOTE: no logging here. This runs after `main` has returned, and the
        // log file's writer thread may already be gone. The give-up itself
        // was logged when it happened.
        cache::remove_own();
        return;
    }
    let mut handle = mutex.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(manager) = handle.0.take() {
        // SAFETY: `manager` came from `Box::into_raw` in `device_manager`, so it
        // is valid and its provenance allows the mutation `drop_in_place` does.
        // `take()` under the lock removes the only path to it, so nothing can use
        // it after this. Dropping it in place runs the crate's own `Drop`:
        // `close_sync` then `unref`. The allocation itself is not freed, which is
        // harmless at exit.
        unsafe {
            std::ptr::drop_in_place(manager);
        }
    }
}

/// One drained batch, owned so it can cross the channel from the agent thread.
///
/// The buffers are reused across drains, so a drain allocates nothing
/// steady-state.
#[derive(Debug, Default)]
pub(crate) struct DrainBatch {
    /// `(kind, probe index, thread, timestamp)`.
    events: Vec<(u32, u32, u32, Nanos)>,
    states: Vec<StateRecord>,
    /// The stacks ring's records, as they lie: see [`stacks`].
    stacks: Vec<Record>,
    names: Vec<String>,
    thread_names: Vec<(ThreadId, String)>,
    events_dropped: u64,
    states_dropped: u64,
    pending: u64,
}

/// One polled thread state.
#[derive(Debug, Clone, Copy, PartialEq)]
struct StateRecord {
    timestamp: Nanos,
    thread: u32,
    state: RunState,
}

impl DrainBatch {
    fn clear(&mut self) {
        self.events.clear();
        self.states.clear();
        self.stacks.clear();
        self.names.clear();
        self.thread_names.clear();
        self.events_dropped = 0;
        self.states_dropped = 0;
        self.pending = 0;
    }
}

/// A request to the agent thread. Its name, in camelCase, is the agent call
/// it becomes, for errors and logs.
#[derive(strum::IntoStaticStr)]
#[strum(serialize_all = "camelCase")]
enum Command {
    Instrument {
        address: u64,
        label: String,
    },
    Uninstrument {
        index: u32,
    },
    InstrumentWhenLoaded {
        module: String,
        offset: u64,
        label: String,
    },
    Placements,
    Resolve(String),
    Modules,
    Symbolicate(Vec<u64>),
    StartPolling(u32),
    StopPolling,
    Drain {
        limit: u32,
        buffer: Box<DrainBatch>,
    },
    RefreshDeny,
    /// Ask nothing of the target: the answer is whether it is still there.
    Alive,
    /// Let a launched target run. Served by the device, not the agent.
    Resume,
    Shutdown,
}

enum Reply {
    Value(Value),
    Modules(Vec<Module>),
    Batch(Box<DrainBatch>),
    Done,
}

struct Request {
    command: Command,
    reply: Sender<Result<Reply>>,
}

/// What the agent reported at load.
#[derive(Debug, Clone)]
pub(crate) struct AgentInfo {
    pub epoch: Nanos,
    pub frida_version: String,
    pub arch: String,
    pub main_module: Option<Module>,
    /// Whether the agent mapped the shared rings.
    pub shared: bool,
    /// Why it did not, if it did not.
    pub fallback: Option<String>,
    pub stack_walk: StackWalk,
    /// Why the probe walks stacks in C, if it does.
    pub walk_fallback: Option<String>,
}

/// The Frida backend.
pub struct FridaBackend {
    pid: u32,
    info: BackendInfo,
    agent: AgentInfo,
    requests: Sender<Request>,
    worker: Option<JoinHandle<()>>,
    probes: Vec<InstrumentedFunction>,
    /// Reused across drains so a drain allocates nothing steady-state.
    buffer: Option<Box<DrainBatch>>,
    /// `None` when the rings are not shared, and `drain` carries them.
    rings: Option<SharedRings>,
    poll_interval: Duration,
    started: bool,
    polling_requested: bool,
    /// Set once a call has timed out. The agent thread is then parked in that
    /// call for good, so nothing is sent to it again and it is never joined.
    wedged: Cell<bool>,
    /// Thread names the agent has reported and the sink has not been given.
    names: Vec<(ThreadId, String)>,
    /// Stacks part way through being read, across reads of either transport.
    assembler: stacks::StackAssembler,
    /// Stacks the host could not read whole, this attachment.
    stacks_lost: u64,
    /// Whether the target was launched, rather than attached to.
    launched: bool,
    /// Whether the target was launched and has not yet been let run.
    suspended: bool,
    /// Probes waiting for their module to load: see
    /// [`Backend::instrument_when_loaded`].
    waiting: Vec<(ProbeId, FunctionSpec)>,
    /// Probes placed as their module loaded, read from the ring and not yet
    /// moved out of `waiting`. Reused across reads.
    placed: Vec<(ProbeId, u64)>,
}

impl FridaBackend {
    /// Attach to an already-running process.
    ///
    /// Attach, never spawn: "without relaunching the target" is the whole
    /// premise, and a spawn-based path would quietly weaken it. Launch mode is
    /// a separate constructor, [`FridaBackend::launch`].
    pub fn attach(pid: u32) -> Result<FridaBackend> {
        FridaBackend::attach_with_options(pid, AttachOptions::default())
    }

    /// Attach, asking for events to arrive by `transport`.
    ///
    /// Shared memory is only asked for: if it cannot be had, the backend falls
    /// back to RPC and logs why. [`FridaBackend::transport`] says what it got.
    pub fn attach_with(pid: u32, transport: Transport) -> Result<FridaBackend> {
        FridaBackend::attach_with_options(
            pid,
            AttachOptions {
                transport,
                ..AttachOptions::default()
            },
        )
    }

    /// Attach, asking for what `options` says.
    pub fn attach_with_options(pid: u32, options: AttachOptions) -> Result<FridaBackend> {
        FridaBackend::connect(Target::Attach(pid), options)
    }

    /// Start `spec`'s program suspended, before its first instruction, and
    /// attach to it.
    ///
    /// It runs only once [`Backend::resume`] is called, so the instrumented
    /// set and the thread-state poll can be in place first: a capture started
    /// before the resume covers the program's whole run.
    pub fn launch(spec: &LaunchSpec, options: AttachOptions) -> Result<FridaBackend> {
        // NOTE: the frida crate unwraps its CStrings, so a NUL would panic the
        // agent thread. Refused here, before any shared memory, thread or
        // frida-core state exists for it.
        if let Some(text) = spec.with_nul() {
            return Err(AcquisitionError::Launch {
                program: spec.program.to_string(),
                message: format!("{text:?} holds a NUL"),
            });
        }
        FridaBackend::connect(Target::Launch(spec.clone()), options)
    }

    /// Attach to `target`, asking for what `options` says.
    fn connect(target: Target, options: AttachOptions) -> Result<FridaBackend> {
        let AttachOptions {
            transport,
            stack_walk,
        } = options;
        let suspended = matches!(target, Target::Launch(_));
        let (layouts, size) =
            ring::stack([INSTRUMENTATION_CAPACITY, STATE_CAPACITY, STACK_CAPACITY]);
        let region = match transport {
            Transport::SharedMemory => create_region(size, layouts),
            Transport::Rpc => None,
        };
        let layout = agent_layout(region.as_ref(), size, layouts, stack_walk);
        let (pid, requests, worker, agent) = spawn_agent(target, layout)?;
        let rings = region.and_then(|region| host_rings(pid, region, layouts, &agent));

        log_stack_walk(pid, stack_walk, &agent);
        info!(
            pid,
            frida = %agent.frida_version,
            arch = %agent.arch,
            transport = ?if rings.is_some() { Transport::SharedMemory } else { Transport::Rpc },
            stack_walk = ?agent.stack_walk,
            "attached"
        );

        Ok(FridaBackend {
            pid,
            info: backend_info(&agent),
            agent,
            requests,
            worker: Some(worker),
            probes: Vec::new(),
            buffer: Some(Box::default()),
            rings,
            poll_interval: DEFAULT_POLL_INTERVAL,
            started: false,
            polling_requested: true,
            wedged: Cell::new(false),
            names: Vec::new(),
            assembler: stacks::StackAssembler::default(),
            stacks_lost: 0,
            launched: suspended,
            suspended,
            waiting: Vec::new(),
            placed: Vec::new(),
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// How events reach the host from this target.
    pub fn transport(&self) -> Transport {
        if self.rings.is_some() {
            Transport::SharedMemory
        } else {
            Transport::Rpc
        }
    }

    /// How the probe walks stacks in this target.
    pub fn stack_walk(&self) -> StackWalk {
        self.agent.stack_walk
    }

    /// Read the shared rings into `sink`, after a call that checks the target
    /// is still there.
    fn events_shared(&mut self, sink: &mut dyn EventSink) -> Result<DrainReport> {
        let rings = self.rings.as_ref().expect("events_shared needs the rings");
        // NOTE: nothing below asks the target anything, so this is what
        // notices that it has gone.
        let refresh = rings.deny_refreshed.elapsed() >= DENY_REFRESH;
        let reply = self.send(if refresh {
            Command::RefreshDeny
        } else {
            Command::Alive
        })?;
        if let Reply::Value(value) = &reply {
            thread_names(value, &mut self.names);
        }
        give_names(&mut self.names, sink);
        let rings = self.rings.as_mut().expect("checked above");
        if refresh {
            rings.deny_refreshed = Instant::now();
        }
        let (report, lost) = FridaBackend::read_shared(
            rings,
            &mut self.assembler,
            sink,
            Uncommitted::Wait,
            &mut self.placed,
        );
        self.stacks_lost += lost;
        self.note_placed();
        Ok(report)
    }

    /// Drain the agent's rings over RPC into `sink`, reusing the last drain's
    /// buffers.
    fn events_over_rpc(&mut self, sink: &mut dyn EventSink) -> Result<DrainReport> {
        let buffer = self.buffer.take().unwrap_or_default();
        let reply = self.send(Command::Drain { limit: 0, buffer });
        let mut batch = match reply {
            Ok(Reply::Batch(batch)) => batch,
            Ok(_) => {
                self.buffer = Some(Box::default());
                return Err(AcquisitionError::Protocol {
                    call: "drain".into(),
                    message: "unexpected reply shape".into(),
                });
            }
            Err(e) => {
                self.buffer = Some(Box::default());
                return Err(e);
            }
        };
        self.names.append(&mut batch.thread_names);
        give_names(&mut self.names, sink);
        let report = self.accept_batch(&batch, sink);
        batch.clear();
        self.buffer = Some(batch);
        Ok(report)
    }

    /// Hand a drained batch's events, stacks and states to `sink`.
    fn accept_batch(&mut self, batch: &DrainBatch, sink: &mut dyn EventSink) -> DrainReport {
        for &(kind, index, thread, timestamp) in &batch.events {
            let event = instrumentation_event(kind, index, thread, timestamp);
            if let RawEvent::ProbePlaced { probe, address } = event {
                self.placed.push((probe, address));
            }
            sink.accept(event);
        }
        self.note_placed();
        // Over RPC the agent bumps the epoch itself when the ring laps; a
        // stack thrown away here is only counted.
        for record in &batch.stacks {
            self.assembler.push(record, sink);
        }
        self.stacks_lost += self.assembler.take_discarded();
        for record in &batch.states {
            sink.accept(RawEvent::ThreadState {
                thread: ThreadId(record.thread),
                timestamp: record.timestamp,
                state: record.state,
            });
        }
        DrainReport {
            events: (batch.events.len() + batch.states.len()) as u64,
            dropped: batch.events_dropped + batch.states_dropped,
        }
    }

    /// Read the shared rings into `sink`. Asks nothing of the target.
    ///
    /// The probes placed as their module loaded go in `placed` as well as to
    /// the sink.
    fn read_shared(
        rings: &mut SharedRings,
        assembler: &mut stacks::StackAssembler,
        sink: &mut dyn EventSink,
        uncommitted: Uncommitted,
        placed: &mut Vec<(ProbeId, u64)>,
    ) -> (DrainReport, u64) {
        let records = &mut rings.records;
        records.clear();
        let events = rings.events.read(records, uncommitted);
        for record in records.iter() {
            let event =
                instrumentation_event(record.tag, record.value, record.thread, record.timestamp);
            if let RawEvent::ProbePlaced { probe, address } = event {
                placed.push((probe, address));
            }
            sink.accept(event);
        }

        records.clear();
        let states = rings.states.read(records, uncommitted);
        for record in records.iter() {
            sink.accept(RawEvent::ThreadState {
                thread: ThreadId(record.thread),
                timestamp: record.timestamp,
                state: run_state(u64::from(record.tag)),
            });
        }

        // NOTE: a call's stack may come in this read or another, earlier or
        // later; the session matches them up as the capture freezes.
        records.clear();
        let stacks = rings.stacks.read(records, uncommitted);
        if stacks.dropped > 0 {
            // The ring drops from the front of what it read, so a stack
            // carried over from the last read cannot be finished.
            assembler.lost();
        }
        for record in records.iter() {
            assembler.push(record, sink);
        }
        records.clear();
        let lost = assembler.take_discarded();
        if stacks.dropped > 0 || lost > 0 {
            rings.stacks.bump_epoch();
        }

        (
            DrainReport {
                events: events.read + states.read,
                dropped: events.dropped + states.dropped,
            },
            lost,
        )
    }

    /// The agent's `CLOCK_UPTIME_RAW` reading at load. Every timestamp the agent
    /// reports is a delta from this, so adding it is the whole of the clock
    /// normalisation for this backend — there is no offset to calibrate,
    /// because the agent reads the same clock the host does.
    pub fn epoch(&self) -> Nanos {
        self.agent.epoch
    }

    fn send(&self, command: Command) -> Result<Reply> {
        let call: &'static str = (&command).into();
        if self.wedged.get() {
            return Err(self.lost(call));
        }
        let (reply, answer) = channel();
        self.requests
            .send(Request { command, reply })
            .map_err(|_| AcquisitionError::NotAttached)?;
        match answer.recv_timeout(CALL_TIMEOUT) {
            Ok(reply) => reply,
            Err(RecvTimeoutError::Disconnected) => Err(AcquisitionError::NotAttached),
            Err(RecvTimeoutError::Timeout) => {
                self.wedged.set(true);
                GAVE_UP.store(true, Ordering::Release);
                let lost = self.lost(call);
                error!(
                    pid = self.pid,
                    call,
                    critical = true,
                    "{lost}; the session is lost"
                );
                warn!(
                    pid = self.pid,
                    "the frida device manager will not be closed at exit, so a \
                     frida-helper may outlive this process"
                );
                Err(lost)
            }
        }
    }

    /// Why a call that got no answer got none.
    fn lost(&self, call: &'static str) -> AcquisitionError {
        if process_exists(self.pid) {
            AcquisitionError::Unresponsive {
                pid: self.pid,
                call,
                after: CALL_TIMEOUT,
            }
        } else {
            AcquisitionError::TargetExited { pid: self.pid }
        }
    }

    fn send_value(&self, command: Command) -> Result<Value> {
        match self.send(command)? {
            Reply::Value(v) => Ok(v),
            _ => Err(AcquisitionError::Protocol {
                call: "agent".into(),
                message: "unexpected reply shape".into(),
            }),
        }
    }

    /// Ask the agent's resolution ladder for a symbol. Used only when the
    /// host-side symbol index could not find it — for code with no readable file.
    pub(crate) fn resolve_in_target(&self, name: &str) -> Result<Option<u64>> {
        let value = self.send_value(Command::Resolve(name.to_string()))?;
        Ok(value
            .get("address")
            .and_then(Value::as_str)
            .and_then(parse_address))
    }

    /// Resolve a spec to a runtime address, using the host's symbol index first
    /// and falling back to the agent.
    ///
    /// Host first because M0's constraint is that resolution must reach *local*
    /// symbols; reading the Mach-O from disk sees the whole symbol table, and
    /// keeps the choice of function visible to the rest of Flambé rather than
    /// hidden inside the agent.
    pub fn resolve(&self, spec: &FunctionSpec, symbols: &mut SymbolIndex) -> Result<u64> {
        match spec {
            FunctionSpec::Address(address) => Ok(*address),
            FunctionSpec::ModuleOffset { module, offset } => symbols
                .modules()
                .iter()
                .find(|m| m.name == *module)
                .map(|m| m.base + offset)
                .ok_or_else(|| AcquisitionError::SymbolNotFound(module.to_string())),
            FunctionSpec::Name(name) => {
                if let Some(address) = symbols.find_function(name) {
                    return Ok(address);
                }
                match self.resolve_in_target(name)? {
                    Some(address) => {
                        tracing::debug!(
                            %name,
                            address,
                            "resolved through the agent, not from disk"
                        );
                        Ok(address)
                    }
                    None => Err(AcquisitionError::SymbolNotFound(name.to_string())),
                }
            }
        }
    }
}

impl Backend for FridaBackend {
    fn info(&self) -> &BackendInfo {
        &self.info
    }

    fn start(&mut self) -> Result<()> {
        if self.started {
            return Ok(());
        }
        // NOTE: probes stay in place between captures, so the ring holds calls
        // from before this one began. They are not part of it.
        if let Some(rings) = &mut self.rings {
            rings.events.skip_to_head();
            rings.deny_refreshed = Instant::now();
        }
        // NOTE: after the skip, so that a probe placed before it, whose
        // placement was skipped, is in the answer, and one placed since is in
        // the ring.
        self.catch_up_placements()?;
        if self.polling_requested {
            let micros = self.poll_interval.as_micros().min(u128::from(u32::MAX)) as u32;
            let reply = self.send_value(Command::StartPolling(micros))?;
            thread_names(&reply, &mut self.names);
            let denied = reply.get("denied").and_then(Value::as_u64).unwrap_or(0);
            info!(
                pid = self.pid,
                interval_us = micros,
                agent_threads_excluded = denied,
                "thread-state polling started"
            );
        }
        self.started = true;
        info!(
            pid = self.pid,
            probes = self.probes.len(),
            "recording started"
        );
        Ok(())
    }

    fn stop(&mut self) -> Result<()> {
        if !self.started {
            return Ok(());
        }
        if self.polling_requested {
            self.send_value(Command::StopPolling)?;
        }
        // One last look at the threads, so that a name given since the
        // last refresh is in the capture. The drain that follows hands it on.
        let reply = self.send_value(Command::RefreshDeny)?;
        thread_names(&reply, &mut self.names);
        self.started = false;
        info!(
            pid = self.pid,
            stacks_lost = self.stacks_lost,
            "recording stopped"
        );
        Ok(())
    }

    fn instrument(&mut self, spec: &FunctionSpec) -> Result<InstrumentedFunction> {
        // The caller resolves through `resolve` when it has a symbol index; a
        // bare name here goes to the agent's ladder.
        let address = match spec {
            FunctionSpec::Address(a) => *a,
            FunctionSpec::Name(name) => self
                .resolve_in_target(name)?
                .ok_or_else(|| AcquisitionError::SymbolNotFound(name.to_string()))?,
            FunctionSpec::ModuleOffset { .. } => {
                return Err(AcquisitionError::Unsupported(
                    "instrumenting by module offset without a symbol index".into(),
                ));
            }
        };
        self.instrument_at(spec.clone(), address, None)
    }

    fn instrument_when_loaded(&mut self, spec: &FunctionSpec) -> Result<ProbeId> {
        let FunctionSpec::ModuleOffset { module, offset } = spec else {
            return Err(AcquisitionError::Unsupported(format!(
                "waiting for the module of {spec}, which names none"
            )));
        };
        let label = spec.to_string();
        let reply = self.send_value(Command::InstrumentWhenLoaded {
            module: module.to_string(),
            offset: *offset,
            label: label.clone(),
        })?;
        if reply.get("ok").and_then(Value::as_bool) != Some(true) {
            return Err(AcquisitionError::Agent {
                call: "instrumentWhenLoaded".into(),
                message: agent_error(&reply),
            });
        }
        let index = reply.get("index").and_then(Value::as_u64).ok_or_else(|| {
            AcquisitionError::Protocol {
                call: "instrumentWhenLoaded".into(),
                message: "no probe index in reply".into(),
            }
        })? as u32;
        info!(pid = self.pid, probe = index, function = %label, "waiting for its module");
        self.waiting.push((ProbeId(index), spec.clone()));
        Ok(ProbeId(index))
    }

    fn waiting(&self) -> Vec<(ProbeId, FunctionSpec)> {
        self.waiting.clone()
    }

    fn uninstrument(&mut self, probe: ProbeId) -> Result<()> {
        if let Some(at) = self.waiting.iter().position(|(p, _)| *p == probe) {
            self.send_value(Command::Uninstrument { index: probe.0 })?;
            let (_, spec) = self.waiting.remove(at);
            info!(pid = self.pid, probe = probe.0, function = %spec, "no longer waiting");
            return Ok(());
        }
        let position = self
            .probes
            .iter()
            .position(|p| p.probe == probe)
            .ok_or(AcquisitionError::NoSuchProbe(probe))?;
        let reply = self.send_value(Command::Uninstrument { index: probe.0 })?;
        if reply.get("ok").and_then(Value::as_bool) != Some(true) {
            return Err(AcquisitionError::Agent {
                call: "uninstrument".into(),
                message: agent_error(&reply),
            });
        }
        let removed = self.probes.remove(position);
        info!(pid = self.pid, probe = probe.0, function = %removed.spec, "uninstrumented");
        Ok(())
    }

    fn instrumented(&self) -> Vec<InstrumentedFunction> {
        self.probes.clone()
    }

    fn events(&mut self, sink: &mut dyn EventSink) -> Result<DrainReport> {
        if self.rings.is_some() {
            self.events_shared(sink)
        } else {
            self.events_over_rpc(sink)
        }
    }

    /// A last read of the shared rings. A record the target never finished
    /// writing will not be finished now, so it counts as dropped.
    fn final_events(&mut self, sink: &mut dyn EventSink) -> DrainReport {
        give_names(&mut self.names, sink);
        match &mut self.rings {
            Some(rings) => {
                let (report, lost) = FridaBackend::read_shared(
                    rings,
                    &mut self.assembler,
                    sink,
                    Uncommitted::Drop,
                    &mut self.placed,
                );
                self.stacks_lost += lost;
                self.note_placed();
                report
            }
            None => DrainReport::default(),
        }
    }

    fn main_module(&self) -> Option<Module> {
        self.agent.main_module.clone()
    }

    fn kill(&mut self) -> Result<()> {
        if !self.launched {
            return Err(AcquisitionError::Unsupported(
                "killing a target it did not launch".into(),
            ));
        }
        // NOTE: SIGKILL rather than frida's `Device::kill`, whose error path in
        // frida-rust 0.17.2 frees memory it does not own.
        kill_process(self.pid);
        info!(pid = self.pid, "killed");
        Ok(())
    }

    fn alive(&mut self) -> Result<()> {
        self.send(Command::Alive).map(|_| ())
    }

    fn resume(&mut self) -> Result<()> {
        if !self.suspended {
            return Err(AcquisitionError::Unsupported(
                "resuming a target that is not suspended".into(),
            ));
        }
        self.send(Command::Resume)?;
        self.suspended = false;
        info!(pid = self.pid, "resumed");
        Ok(())
    }

    fn modules(&mut self) -> Result<ModuleMap> {
        match self.send(Command::Modules)? {
            Reply::Modules(modules) => Ok(ModuleMap::new(modules)),
            _ => Err(AcquisitionError::Protocol {
                call: "modules".into(),
                message: "unexpected reply shape".into(),
            }),
        }
    }

    fn symbolicate_remote(&mut self, addresses: &[u64]) -> Result<Vec<Option<ResolvedFrame>>> {
        if addresses.is_empty() {
            return Ok(Vec::new());
        }
        let value = self.send_value(Command::Symbolicate(addresses.to_vec()))?;
        let entries = value.as_array().ok_or_else(|| AcquisitionError::Protocol {
            call: "symbolicate".into(),
            message: "expected an array".into(),
        })?;
        Ok(entries
            .iter()
            .zip(addresses)
            .map(|(entry, &address)| {
                let module = entry.get("module").and_then(Value::as_str)?;
                // Frida returns an empty name for symbols it can see but cannot
                // name; that is "no name", not a function called "".
                let name = entry
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|n| !n.is_empty());
                let function_start = entry
                    .get("symbolAddress")
                    .and_then(Value::as_str)
                    .and_then(parse_address);
                Some(ResolvedFrame {
                    module: Arc::from(module),
                    raw_name: name.map(Arc::from),
                    name: name.map(|n| {
                        demangle(n)
                            .map(Arc::from)
                            .unwrap_or_else(|| Arc::from(n.trim_start_matches('_')))
                    }),
                    module_offset: 0,
                    offset_into_symbol: function_start.map(|s| address.saturating_sub(s)),
                    function_start,
                })
            })
            .collect())
    }

    fn resolve_symbol(&mut self, name: &str) -> Result<Option<u64>> {
        self.resolve_in_target(name)
    }

    fn set_polling_enabled(&mut self, enabled: bool) -> Result<()> {
        if self.started && self.polling_requested != enabled {
            if enabled {
                let micros = self.poll_interval.as_micros().min(u128::from(u32::MAX)) as u32;
                self.send_value(Command::StartPolling(micros))?;
            } else {
                self.send_value(Command::StopPolling)?;
            }
        }
        self.polling_requested = enabled;
        Ok(())
    }

    fn set_poll_interval(&mut self, interval: Duration) -> Result<Duration> {
        // The agent clamps to 50 us; report back what it will actually do.
        let clamped = interval.max(Duration::from_micros(50));
        self.poll_interval = clamped;
        if self.started && self.polling_requested {
            self.send_value(Command::StopPolling)?;
            let micros = clamped.as_micros().min(u128::from(u32::MAX)) as u32;
            self.send_value(Command::StartPolling(micros))?;
        }
        Ok(clamped)
    }
}

impl FridaBackend {
    /// Place a probe at an already-resolved address.
    /// Move the probes read as placed out of `waiting` and into the
    /// instrumented set.
    fn note_placed(&mut self) {
        for (probe, address) in std::mem::take(&mut self.placed) {
            let Some(at) = self.waiting.iter().position(|(p, _)| *p == probe) else {
                continue;
            };
            let (_, spec) = self.waiting.remove(at);
            info!(pid = self.pid, probe = probe.0, function = %spec, address, "placed as its module loaded");
            self.probes.push(InstrumentedFunction {
                probe,
                resolved: placed_frame(&spec, address),
                spec,
                address,
            });
        }
    }

    /// Ask the agent where the waiting probes went, for placements the host
    /// did not read from the ring.
    fn catch_up_placements(&mut self) -> Result<()> {
        if self.waiting.is_empty() {
            return Ok(());
        }
        let reply = self.send_value(Command::Placements)?;
        for placement in reply.as_array().into_iter().flatten() {
            let index = placement.get("index").and_then(Value::as_u64);
            let address = placement
                .get("address")
                .and_then(Value::as_str)
                .and_then(parse_address);
            if let (Some(index), Some(address)) = (index, address) {
                self.placed.push((ProbeId(index as u32), address));
            }
        }
        self.note_placed();
        Ok(())
    }

    pub fn instrument_at(
        &mut self,
        spec: FunctionSpec,
        address: u64,
        resolved: Option<ResolvedFrame>,
    ) -> Result<InstrumentedFunction> {
        if let Some(existing) = self.probes.iter().find(|p| p.address == address) {
            return Ok(existing.clone());
        }
        let label = spec.to_string();
        let reply = self.send_value(Command::Instrument {
            address,
            label: label.clone(),
        })?;
        if reply.get("ok").and_then(Value::as_bool) != Some(true) {
            return Err(AcquisitionError::ProbeFailed {
                spec,
                address,
                message: agent_error(&reply),
            });
        }
        let index = reply.get("index").and_then(Value::as_u64).ok_or_else(|| {
            AcquisitionError::Protocol {
                call: "instrument".into(),
                message: "no probe index in reply".into(),
            }
        })? as u32;

        let instrumented = InstrumentedFunction {
            probe: ProbeId(index),
            spec,
            address,
            resolved: resolved.unwrap_or(ResolvedFrame {
                module: "???".into(),
                name: Some(Arc::from(label.as_str())),
                raw_name: None,
                module_offset: 0,
                offset_into_symbol: None,
                function_start: Some(address),
            }),
        };
        info!(pid = self.pid, probe = index, function = %label, address, "instrumented");
        self.probes.push(instrumented.clone());
        Ok(instrumented)
    }

    /// Turn thread-state polling on or off for subsequent [`Backend::start`]
    /// calls.
    pub fn set_polling_enabled(&mut self, enabled: bool) {
        self.polling_requested = enabled;
    }
}

impl Drop for FridaBackend {
    fn drop(&mut self) {
        // Unload and detach explicitly rather than letting process exit do it:
        // M0 found that Frida leaks a helper process per session, and that
        // `std::process::exit` hangs in frida-core teardown.
        let _ = self.send(Command::Shutdown);
        // NOTE: a launched target that was never let run would stay suspended
        // for good once Frida lets go of it.
        if self.suspended {
            kill_process(self.pid);
        }
        let Some(worker) = self.worker.take() else {
            return;
        };
        // NOTE: never wait on the agent thread without a deadline (issue #1).
        // Dropping the handle of a thread still running leaves it parked; it
        // holds nothing this process needs.
        let deadline = Instant::now() + CALL_TIMEOUT;
        while !self.wedged.get() && !worker.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        if !worker.is_finished() {
            warn!(
                pid = self.pid,
                "the frida agent thread is stuck in a call into the target; leaving it parked"
            );
            return;
        }
        if worker.join().is_err() {
            error!(
                pid = self.pid,
                critical = true,
                "frida agent thread panicked"
            );
        }
        tracing::debug!(pid = self.pid, "detached");
    }
}

unsafe extern "C" {
    fn kill(pid: std::ffi::c_int, signal: std::ffi::c_int) -> std::ffi::c_int;
}

/// Kill `pid` outright. For a target Flambé launched and cannot use.
fn kill_process(pid: u32) {
    const SIGKILL: std::ffi::c_int = 9;
    let Ok(pid) = std::ffi::c_int::try_from(pid) else {
        return;
    };
    // SAFETY: `kill` is libSystem's, and takes any pid and signal.
    if unsafe { kill(pid, SIGKILL) } != 0 {
        warn!(
            pid,
            "could not kill a launched target: {}",
            std::io::Error::last_os_error()
        );
    }
}

/// Whether a process with this pid exists, by signal 0, which checks without
/// sending anything.
///
/// NOTE: a zombie still exists until its parent reaps it, so a target that has
/// exited but not been waited for counts as existing.
fn process_exists(pid: u32) -> bool {
    let Ok(pid) = std::ffi::c_int::try_from(pid) else {
        return false;
    };
    // SAFETY: `kill` is libSystem's; with signal 0 it only checks the pid.
    if unsafe { kill(pid, 0) } == 0 {
        return true;
    }
    const ESRCH: i32 = 3;
    // EPERM means it exists but is not ours to signal.
    std::io::Error::last_os_error().raw_os_error() != Some(ESRCH)
}

/// What a probe placed as its module loaded is known to be until the host has
/// read the module: its spec, at `address`.
fn placed_frame(spec: &FunctionSpec, address: u64) -> ResolvedFrame {
    let (module, offset) = match spec {
        FunctionSpec::ModuleOffset { module, offset } => (module.clone(), *offset),
        _ => (Arc::from("???"), 0),
    };
    ResolvedFrame {
        module,
        name: Some(Arc::from(spec.to_string().as_str())),
        raw_name: None,
        module_offset: offset,
        offset_into_symbol: None,
        function_start: Some(address),
    }
}

fn agent_error(value: &Value) -> String {
    value
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("agent reported failure with no message")
        .to_string()
}

fn parse_address(s: &str) -> Option<u64> {
    match s.strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16).ok(),
        None => s.parse().ok(),
    }
}

fn run_state(raw: u64) -> RunState {
    // <mach/thread_info.h>: 1 RUNNING, 2 STOPPED (suspended), 3 WAITING,
    // 4 UNINTERRUPTIBLE, 5 HALTED. The model has one variant for "not going to
    // run until something resumes it", so STOPPED and HALTED share it.
    match raw {
        1 => RunState::Running,
        2 => RunState::Halted,
        3 => RunState::Waiting,
        4 => RunState::Uninterruptible,
        5 => RunState::Halted,
        _ => RunState::Unknown,
    }
}

/// A message handler that does nothing, registered because the crate requires one.
///
/// `Exports::call` waits on a channel that is only fed from the callback
/// `handle_message` installs, so without a handler every RPC call blocks
/// forever — including `setup`. Registering one is therefore not optional.
///
/// It is deliberately zero-sized with an empty body. M0 found the crate's
/// message path is unsound in 0.17.2: for any *non-RPC* message the callback
/// hands the handler a `*mut CallbackHandler` reinterpreted as `*mut Self`. The
/// agent never calls `send()`, so that path should never be taken — and if it
/// is (an uncaught exception in the agent arrives as an error message), a
/// handler that reads neither `self` nor the message cannot act on the bad
/// pointer. The cost is that agent-side exceptions are invisible here; they
/// surface as the failed RPC call that caused them.
struct NoMessages;

impl frida::ScriptHandler for NoMessages {
    fn on_message(&mut self, _message: frida::Message, _data: Option<Vec<u8>>) {}
}

/// The process the agent thread is for.
enum Target {
    /// One already running.
    Attach(u32),
    /// One the agent thread starts, suspended.
    Launch(LaunchSpec),
}

/// The thread that owns everything frida-core.
///
/// Reports the target's pid with the agent's description of itself, because
/// a launched target has no pid until this thread has spawned it.
fn agent_thread(
    target: Target,
    layout: Value,
    requests: Receiver<Request>,
    ready: Sender<Result<(u32, AgentInfo)>>,
) {
    // NOTE: one target at a time, process-wide, from the device to a ready
    // agent. frida-core's darwin helper sometimes never hears from a
    // suspended process it is starting while other frida work runs in this
    // process, and gives up after 10 s: "Unexpectedly timed out while
    // initializing suspended process". Seen in about 1 in 100 launches made
    // side by side, never in one alone. frida 0.17.2 drops the message and
    // says only "Failed to attach".
    let connecting = CONNECTING.lock().unwrap_or_else(|e| e.into_inner());
    let mut device = match local_device() {
        Ok(device) => device,
        Err(e) => {
            let _ = ready.send(Err(no_device(&target, e)));
            return;
        }
    };
    let pid = match &target {
        Target::Attach(pid) => *pid,
        Target::Launch(spec) => match spawn(&mut device, spec) {
            Ok(pid) => pid,
            Err(e) => {
                let _ = ready.send(Err(e));
                return;
            }
        },
    };
    let launched = matches!(target, Target::Launch(_));
    let attach_failed = |message| {
        // NOTE: a launched target that could not be set up is still suspended
        // and would never run, so it goes rather than lingering.
        if launched {
            kill_process(pid);
        }
        let _ = ready.send(Err(AcquisitionError::Attach { pid, message }));
    };
    let started = Instant::now();
    // Bound to a variable rather than used inline: M0 found the crate's
    // lifetimes are strict enough that a temporary here does not outlive the
    // script created from it.
    let session = match device.attach(pid) {
        Ok(session) => session,
        Err(e) => return attach_failed(e.to_string()),
    };
    let attached = started.elapsed();
    let mut script = match load_agent(&session) {
        Ok(script) => script,
        Err(message) => {
            attach_failed(message);
            let _ = session.detach();
            return;
        }
    };

    match setup(&mut script, layout) {
        Ok(info) => {
            info!(
                pid,
                attach_us = attached.as_micros(),
                agent_us = (started.elapsed() - attached).as_micros(),
                "agent ready"
            );
            let epoch = info.epoch;
            drop(connecting);
            if ready.send(Ok((pid, info))).is_ok() {
                serve(&mut script, &session, &device, pid, epoch, &requests);
            }
        }
        Err(e) => {
            if launched {
                kill_process(pid);
            }
            let _ = ready.send(Err(e));
        }
    }
    teardown(&mut script, &session);
}

/// Why there is no session with `target`, when there is no device to ask.
fn no_device(target: &Target, reason: String) -> AcquisitionError {
    let message = format!("no local device: {reason}");
    match target {
        Target::Attach(pid) => AcquisitionError::Attach { pid: *pid, message },
        Target::Launch(spec) => AcquisitionError::Launch {
            program: spec.program.to_string(),
            message,
        },
    }
}

/// Start `spec`'s program suspended, before its first instruction, and
/// return its pid.
///
/// Its standard input, output and error are pipes Frida holds, so the target
/// can never write to the terminal Flambé's TUI owns.
fn spawn(device: &mut frida::Device<'_>, spec: &LaunchSpec) -> Result<u32> {
    let failed = |message: String| AcquisitionError::Launch {
        program: spec.program.to_string(),
        message,
    };
    let argv = std::iter::once(&spec.program).chain(spec.args.iter());
    let mut options = frida::SpawnOptions::new()
        .argv(argv.map(|arg| &**arg))
        .stdio(frida::SpawnStdio::Pipe);
    if !spec.env.is_empty() {
        // NOTE: `env` adds to the environment the program inherits; `envp`
        // would replace it.
        options = options.env(spec.env.iter().map(|(k, v)| (&**k, &**v)));
    }
    if let Some(cwd) = &spec.cwd {
        let cwd = std::ffi::CString::new(&**cwd).map_err(|e| failed(e.to_string()))?;
        options = options.cwd(cwd);
    }
    let started = Instant::now();
    let pid = device
        .spawn(&*spec.program, &options)
        .map_err(|e| failed(e.to_string()))?;
    info!(
        pid,
        program = %spec.program,
        spawn_us = started.elapsed().as_micros(),
        "launched, suspended"
    );
    Ok(pid)
}

/// This machine, as frida-core sees it, from the process-wide device manager.
fn local_device() -> std::result::Result<frida::Device<'static>, String> {
    let manager = device_manager()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .0
        .ok_or_else(|| "the process is exiting".to_string())?;
    // SAFETY: the pointer is from `Box::into_raw` and is only ever destroyed
    // by `close_device_manager`, at exit, after taking it out from under the
    // lock. While it is `Some` it is valid, and everything else only reads
    // through it.
    unsafe { &*manager }
        .get_local_device()
        .map_err(|e| e.to_string())
}

/// Create the agent script in `session` and load it, or say what failed.
fn load_agent<'a>(
    session: &'a frida::Session<'a>,
) -> std::result::Result<frida::Script<'a>, String> {
    let mut options = frida::ScriptOption::default();
    let mut script = session
        .create_script(&agent_script(), &mut options)
        .map_err(|e| format!("creating the agent script: {e}"))?;
    script
        .handle_message(NoMessages)
        .map_err(|e| format!("registering the agent message handler: {e}"))?;
    script
        .load()
        .map_err(|e| format!("loading the agent script: {e}"))?;
    Ok(script)
}

/// Call the agent's `setup` with the shared-memory `layout`, and read what it
/// says about itself.
fn setup(script: &mut frida::Script<'_>, layout: Value) -> Result<AgentInfo> {
    // No message handler is registered. That is deliberate: the crate's
    // streaming path is unsound in 0.17.2 (it reinterprets the handler pointer),
    // so the agent never calls send() and the host only ever pulls.
    match script.exports.call("setup", Some(json!([layout]))) {
        Ok(Some(value)) => parse_agent_info(&value),
        Ok(None) => Err(AcquisitionError::Protocol {
            call: "setup".into(),
            message: "agent returned nothing".into(),
        }),
        Err(e) => Err(AcquisitionError::Agent {
            call: "setup".into(),
            message: e.to_string(),
        }),
    }
}

/// Answer requests until a shutdown, or until the backend is dropped.
fn serve(
    script: &mut frida::Script<'_>,
    session: &frida::Session<'_>,
    device: &frida::Device<'_>,
    pid: u32,
    epoch: Nanos,
    requests: &Receiver<Request>,
) {
    while let Ok(Request { command, reply }) = requests.recv() {
        if matches!(command, Command::Shutdown) {
            let _ = reply.send(Ok(Reply::Done));
            return;
        }
        // NOTE: a call into a target that has gone may never return (see the
        // module docs), so check first. Checking after too turns a call that
        // failed because the target went mid-call into the reason it failed.
        let result = if session.is_detached() {
            Err(AcquisitionError::TargetExited { pid })
        } else if matches!(command, Command::Resume) {
            resume(device, pid)
        } else {
            handle(script, epoch, command).map_err(|e| {
                if session.is_detached() {
                    AcquisitionError::TargetExited { pid }
                } else {
                    e
                }
            })
        };
        // A dropped receiver means the caller gave up; that is not fatal.
        let _ = reply.send(result);
    }
}

/// Let the launched target `pid` run.
fn resume(device: &frida::Device<'_>, pid: u32) -> Result<Reply> {
    device
        .resume(pid)
        .map(|()| Reply::Done)
        .map_err(|e| AcquisitionError::Agent {
            call: "resume".into(),
            message: e.to_string(),
        })
}

/// Take the agent out of the target and let go of it.
fn teardown(script: &mut frida::Script<'_>, session: &frida::Session<'_>) {
    // NOTE: a target that has gone took the agent with it: frida-core has
    // destroyed the script, and an unload would only fail saying so.
    if session.is_detached() {
        debug!("the target has gone; nothing to unload");
        return;
    }
    if let Err(e) = script.unload() {
        warn!("unloading the agent script: {e}");
    }
    if let Err(e) = session.detach() {
        warn!("detaching: {e}");
    }
}

fn handle(script: &mut frida::Script<'_>, epoch: Nanos, command: Command) -> Result<Reply> {
    match command {
        Command::Shutdown => Ok(Reply::Done),
        Command::Instrument { address, label } => call(
            script,
            "instrument",
            Some(json!([format!("{address:#x}"), label])),
        )
        .map(Reply::Value),
        Command::Uninstrument { index } => {
            call(script, "uninstrument", Some(json!([index]))).map(Reply::Value)
        }
        Command::InstrumentWhenLoaded {
            module,
            offset,
            label,
        } => call(
            script,
            "instrumentWhenLoaded",
            Some(json!([module, offset, label])),
        )
        .map(Reply::Value),
        Command::Placements => call(script, "placements", None).map(Reply::Value),
        Command::Resolve(name) => call(script, "resolve", Some(json!([name]))).map(Reply::Value),
        Command::StartPolling(micros) => {
            call(script, "startPolling", Some(json!([micros]))).map(Reply::Value)
        }
        Command::StopPolling => call(script, "stopPolling", None).map(Reply::Value),
        Command::RefreshDeny => call(script, "refreshDeny", None).map(Reply::Value),
        Command::Alive => Ok(Reply::Done),
        // NOTE: `serve` answers it, with the device; it never reaches the agent.
        Command::Resume => Err(AcquisitionError::Unsupported(
            "resuming from the agent".into(),
        )),
        Command::Symbolicate(addresses) => {
            let hex: Vec<String> = addresses.iter().map(|a| format!("{a:#x}")).collect();
            call(script, "symbolicate", Some(json!([hex]))).map(Reply::Value)
        }
        Command::Modules => {
            let value = call(script, "modules", None)?;
            Ok(Reply::Modules(parse_modules(&value)?))
        }
        Command::Drain { limit, mut buffer } => {
            let value = call(script, "drain", Some(json!([limit])))?;
            buffer.clear();
            parse_drain(&value, epoch, &mut buffer)?;
            Ok(Reply::Batch(buffer))
        }
    }
}

fn call(script: &mut frida::Script<'_>, name: &str, args: Option<Value>) -> Result<Value> {
    match script.exports.call(name, args) {
        Ok(Some(value)) => Ok(value),
        Ok(None) => Ok(Value::Null),
        Err(e) => Err(AcquisitionError::Agent {
            call: name.to_string(),
            message: e.to_string(),
        }),
    }
}

fn parse_agent_info(value: &Value) -> Result<AgentInfo> {
    if let Some(error) = value.get("error").and_then(Value::as_str) {
        return Err(AcquisitionError::Agent {
            call: "setup".into(),
            message: error.to_string(),
        });
    }
    let epoch = value
        .get("t0")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(|| AcquisitionError::Protocol {
            call: "setup".into(),
            message: "no clock epoch in the agent's reply".into(),
        })?;
    Ok(AgentInfo {
        epoch,
        frida_version: value
            .get("fridaVersion")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string(),
        arch: value
            .get("arch")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string(),
        main_module: value.get("mainModule").and_then(parse_module),
        shared: value.get("transport").and_then(Value::as_str) == Some("shm"),
        fallback: value
            .get("fallback")
            .and_then(Value::as_str)
            .map(str::to_string),
        stack_walk: match value.get("walk").and_then(Value::as_str) {
            Some("assembled") => StackWalk::Assembled,
            _ => StackWalk::Compiled,
        },
        walk_fallback: value
            .get("walkFallback")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

/// Say why the probe walks stacks in C, when that was not asked for.
fn log_stack_walk(pid: u32, wanted: StackWalk, agent: &AgentInfo) {
    if wanted == StackWalk::Assembled && agent.stack_walk == StackWalk::Compiled {
        warn!(
            pid,
            reason = agent.walk_fallback.as_deref().unwrap_or("none given"),
            "the probe walks stacks in C, which is slower at depth"
        );
    }
}

fn parse_module(value: &Value) -> Option<Module> {
    Some(Module {
        name: Arc::from(value.get("name").and_then(Value::as_str)?),
        path: value
            .get("path")
            .and_then(Value::as_str)
            .map(|p| Arc::from(std::path::Path::new(p))),
        base: value
            .get("base")
            .and_then(Value::as_str)
            .and_then(parse_address)?,
        size: value.get("size").and_then(Value::as_u64)?,
    })
}

fn parse_modules(value: &Value) -> Result<Vec<Module>> {
    let array = value.as_array().ok_or_else(|| AcquisitionError::Protocol {
        call: "modules".into(),
        message: "expected an array".into(),
    })?;
    Ok(array.iter().filter_map(parse_module).collect())
}

/// Decode the agent's flat number arrays.
///
/// Flat rather than structured because the RPC boundary is JSON: an object per
/// record would multiply the cost of every drain by the number of records.
/// Timestamps arrive as deltas from the agent's epoch, which is what keeps them
/// inside a double's exact-integer range regardless of the machine's uptime.
/// The thread names in an agent reply, `{"threadNames": {"<port>": "<name>"}}`,
/// added to `into`. A reply without any adds nothing.
fn thread_names(value: &Value, into: &mut Vec<(ThreadId, String)>) {
    let Some(names) = value.get("threadNames").and_then(Value::as_object) else {
        return;
    };
    for (thread, name) in names {
        if let (Ok(thread), Some(name)) = (thread.parse::<u32>(), name.as_str()) {
            into.push((ThreadId(thread), name.to_string()));
        }
    }
}

/// Hand the sink every name waiting for it.
fn give_names(names: &mut Vec<(ThreadId, String)>, sink: &mut dyn EventSink) {
    for (thread, name) in names.drain(..) {
        sink.accept(RawEvent::ThreadName {
            thread,
            name: &name,
        });
    }
}

/// One record of the instrumentation ring, or of the RPC drain's copy of it.
///
/// `kind`'s bit 0 is 0 for an entry and 1 for a return. An entry's other bits
/// are the id of the stack it was made from, 0 for none: see [`stacks`].
/// An instrumentation record's kind for a probe placed as its module loaded,
/// which carries the probe's address where a call carries its time. Matches
/// `PLACED` in `probe.c` and the agent.
const PLACED: u32 = 3;

fn instrumentation_event(
    kind: u32,
    index: u32,
    thread: u32,
    timestamp: Nanos,
) -> RawEvent<'static> {
    let probe = ProbeId(index);
    let thread = ThreadId(thread);
    if kind == PLACED {
        return RawEvent::ProbePlaced {
            probe,
            address: timestamp,
        };
    }
    if kind & 1 == 0 {
        RawEvent::Enter {
            probe,
            thread,
            timestamp,
            stack: StackRef::new(kind >> 1),
        }
    } else {
        RawEvent::Exit {
            probe,
            thread,
            timestamp,
        }
    }
}

fn parse_drain(value: &Value, epoch: Nanos, batch: &mut DrainBatch) -> Result<()> {
    if let Some(names) = value.get("names").and_then(Value::as_array) {
        batch.names = names
            .iter()
            .map(|n| n.as_str().unwrap_or_default().to_string())
            .collect();
    }
    thread_names(value, &mut batch.thread_names);
    batch.events_dropped = count(value, "eventsDropped");
    batch.states_dropped = count(value, "statesDropped");
    batch.pending = count(value, "eventsPending") + count(value, "statesPending");
    parse_events(value, epoch, &mut batch.events)?;
    parse_states(value, epoch, &mut batch.states)?;
    parse_stacks(value, &mut batch.stacks)
}

/// A count in a drain reply, 0 if the agent left it out.
fn count(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or(0)
}

/// A drain reply that is not what the agent should have sent.
fn drain_protocol(message: &str) -> AcquisitionError {
    AcquisitionError::Protocol {
        call: "drain".into(),
        message: message.to_string(),
    }
}

/// The instrumentation events, as quads of kind, probe index, thread and time
/// since `epoch`.
fn parse_events(value: &Value, epoch: Nanos, into: &mut Vec<(u32, u32, u32, Nanos)>) -> Result<()> {
    let quads = value
        .get("quads")
        .and_then(Value::as_array)
        .ok_or_else(|| drain_protocol("no instrumentation events array"))?;
    if quads.len() % 4 != 0 {
        return Err(drain_protocol(
            "instrumentation events are not a multiple of four",
        ));
    }
    into.reserve(quads.len() / 4);
    for quad in quads.chunks_exact(4) {
        let field = |i: usize, what: &str| quad[i].as_u64().ok_or_else(|| drain_protocol(what));
        let kind = field(0, "bad event kind")? as u32;
        let index = field(1, "bad probe index")? as u32;
        let thread = field(2, "bad thread id")? as u32;
        let last = field(3, "bad timestamp")?;
        // NOTE: a placement's last field is an address, sent as it lies.
        let last = if kind == PLACED { last } else { epoch + last };
        into.push((kind, index, thread, last));
    }
    Ok(())
}

/// The thread states, as triples of time since `epoch`, thread and run state.
fn parse_states(value: &Value, epoch: Nanos, into: &mut Vec<StateRecord>) -> Result<()> {
    let flat = value
        .get("states")
        .and_then(Value::as_array)
        .ok_or_else(|| drain_protocol("no thread states array"))?;
    if flat.len() % 3 != 0 {
        return Err(drain_protocol("thread states are not a multiple of three"));
    }
    into.reserve(flat.len() / 3);
    for triple in flat.chunks_exact(3) {
        let delta = triple[0]
            .as_u64()
            .ok_or_else(|| drain_protocol("bad thread state time"))?;
        let thread = triple[1]
            .as_u64()
            .ok_or_else(|| drain_protocol("bad thread state thread"))? as u32;
        into.push(StateRecord {
            timestamp: epoch + delta,
            thread,
            state: run_state(triple[2].as_u64().unwrap_or(0)),
        });
    }
    Ok(())
}

/// The stacks ring's records, as quads.
fn parse_stacks(value: &Value, into: &mut Vec<Record>) -> Result<()> {
    // NOTE: quads of the stacks ring's records as they lie, with no epoch
    // added: a stack record's `ts` is an id or an address, not a time. An
    // agent from before stacks sends none.
    let stacks = value
        .get("stacks")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    if stacks.len() % 4 != 0 {
        return Err(drain_protocol("stack records are not a multiple of four"));
    }
    into.reserve(stacks.len() / 4);
    for quad in stacks.chunks_exact(4) {
        let field = |i: usize| {
            quad[i]
                .as_u64()
                .ok_or_else(|| drain_protocol("bad stack record"))
        };
        into.push(Record {
            tag: field(0)? as u32,
            value: field(1)? as u32,
            thread: field(2)? as u32,
            timestamp: field(3)?,
        });
    }
    Ok(())
}

/// The region for the agent's rings, set up empty, or `None` (and why, in the
/// log) if it cannot be had and events must come over RPC.
fn create_region(size: usize, layouts: [RingLayout; 3]) -> Option<SharedRegion> {
    shared_rings(size, layouts)
        .inspect_err(|e| {
            warn!("could not create the shared rings, so events come over RPC: {e}");
        })
        .ok()
}

/// What the agent's `setup` is told: where the rings are, if there is a region,
/// and how to walk stacks.
fn agent_layout(
    region: Option<&SharedRegion>,
    size: usize,
    [iring, pring, sring]: [RingLayout; 3],
    stack_walk: StackWalk,
) -> Value {
    json!({
        "name": region.map(SharedRegion::name),
        "size": size,
        "rings": [
            { "offset": iring.offset, "capacity": iring.capacity },
            { "offset": pring.offset, "capacity": pring.capacity },
            { "offset": sring.offset, "capacity": sring.capacity },
        ],
        "maxFrames": stacks::MAX_FRAMES,
        "walk": match stack_walk {
            StackWalk::Assembled => "assembled",
            StackWalk::Compiled => "compiled",
        },
    })
}

/// Start the agent thread, and wait for it to attach and set up the agent.
/// Returns the target's pid, where to send the thread requests, the thread,
/// and what the agent said about itself.
fn spawn_agent(
    target: Target,
    layout: Value,
) -> Result<(u32, Sender<Request>, JoinHandle<()>, AgentInfo)> {
    let (request_tx, request_rx) = channel::<Request>();
    let (ready_tx, ready_rx) = channel::<Result<(u32, AgentInfo)>>();
    let name = match &target {
        Target::Attach(pid) => format!("flambe-frida-{pid}"),
        Target::Launch(_) => "flambe-frida-launch".to_string(),
    };
    let lost = match &target {
        Target::Attach(pid) => AcquisitionError::Attach {
            pid: *pid,
            message: "agent thread died before reporting".into(),
        },
        Target::Launch(spec) => AcquisitionError::Launch {
            program: spec.program.to_string(),
            message: "agent thread died before reporting".into(),
        },
    };
    let worker = std::thread::Builder::new()
        .name(name)
        .spawn(move || agent_thread(target, layout, request_rx, ready_tx))
        .map_err(AcquisitionError::Io)?;
    let (pid, agent) = ready_rx.recv().map_err(|_| lost)??;
    Ok((pid, request_tx, worker, agent))
}

/// The host's view of the agent's rings in `region`, or `None` (and why, in the
/// log) if events must come over RPC after all.
fn host_rings(
    pid: u32,
    region: SharedRegion,
    layouts: [RingLayout; 3],
    agent: &AgentInfo,
) -> Option<SharedRings> {
    if !agent.shared {
        warn!(
            pid,
            reason = agent.fallback.as_deref().unwrap_or("none given"),
            "the agent could not map the shared rings, so events come over RPC"
        );
        return None;
    }
    // The agent's rings are where they were; only the host's view of them can
    // fail here, and `drain` reads them anyway.
    read_rings(region, layouts)
        .inspect_err(|e| {
            warn!(
                pid,
                "could not read the shared rings, so events come over RPC: {e}"
            );
        })
        .ok()
}

/// What the Frida backend can do, with the agent's engine version.
fn backend_info(agent: &AgentInfo) -> BackendInfo {
    BackendInfo {
        name: "frida".into(),
        engine_version: Some(Arc::from(agent.frida_version.as_str())),
        capabilities: Capabilities {
            thread_states: true,
            instrumentation: true,
            live_instrumented_set: true,
            remote_symbolication: true,
        },
        probe_cost: ProbeCost::FRIDA_CMODULE,
        scheduling_fidelity: SchedulingFidelity::Polled,
        raw_thread_id_space: ThreadIdSpace::MachPort,
        requires_root: false,
    }
}

/// A region holding rings laid out as `layout`, headers written.
fn shared_rings(size: usize, layout: [RingLayout; 3]) -> std::io::Result<SharedRegion> {
    let region = SharedRegion::create(size)?;
    for ring in layout {
        ring::init(&region, ring)?;
    }
    Ok(region)
}

/// Readers over the rings the agent has mapped. The name is removed first:
/// both processes have the region now, and nothing else should open it.
fn read_rings(
    mut region: SharedRegion,
    [iring, pring, sring]: [RingLayout; 3],
) -> std::io::Result<SharedRings> {
    region.unlink()?;
    let region = Arc::new(region);
    Ok(SharedRings {
        events: RingReader::new(region.clone(), iring)?,
        states: RingReader::new(region.clone(), pring)?,
        stacks: RingReader::new(region, sring)?,
        records: Vec::with_capacity(INSTRUMENTATION_CAPACITY as usize),
        deny_refreshed: Instant::now(),
    })
}

/// How many `frida-helper` processes are alive right now.
///
/// Flambé's own helper exits when this process does (see [`ManagerHandle`]),
/// but helpers orphaned by a killed Flambé, or by any other Frida user, are not
/// ours to reap. So this counts every helper and says so rather than hiding them.
pub fn helper_process_count() -> Option<usize> {
    let output = std::process::Command::new("/bin/ps")
        .args(["-Ao", "comm="])
        .output()
        .ok()?;
    Some(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| line.contains("frida-helper"))
            .count(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_is_named_for_the_agent_call_it_becomes() {
        let name = |command: &Command| -> &'static str { command.into() };
        assert_eq!(
            name(&Command::Drain {
                limit: 0,
                buffer: Box::default()
            }),
            "drain"
        );
        assert_eq!(
            name(&Command::InstrumentWhenLoaded {
                module: "m".into(),
                offset: 0,
                label: "f".into(),
            }),
            "instrumentWhenLoaded"
        );
        assert_eq!(name(&Command::StartPolling(1)), "startPolling");
        assert_eq!(name(&Command::RefreshDeny), "refreshDeny");
    }

    #[test]
    fn addresses_parse_in_both_forms() {
        assert_eq!(parse_address("0x1042920c0"), Some(0x1042920c0));
        assert_eq!(parse_address("4364771452"), Some(4364771452));
        assert_eq!(parse_address("not an address"), None);
    }

    #[test]
    fn mach_run_states_map_to_the_event_model() {
        assert_eq!(run_state(1), RunState::Running);
        assert!(run_state(1).is_on_cpu());
        assert_eq!(run_state(3), RunState::Waiting);
        assert_eq!(run_state(4), RunState::Uninterruptible);
        assert_eq!(run_state(0), RunState::Unknown);
        assert_eq!(run_state(99), RunState::Unknown);
    }

    #[test]
    fn a_drain_decodes_to_events_on_the_host_clock() {
        let epoch: Nanos = 408_005_876_266_291;
        let value = json!({
            "names": ["B", "C"],
            "quads": [0, 0, 259, 1000, 1, 0, 259, 5000],
            "eventsDropped": 3,
            "eventsPending": 0,
            "states": [2000, 259, 1, 3000, 7171, 3],
            "statesDropped": 0,
            "statesPending": 7
        });
        let mut batch = DrainBatch::default();
        parse_drain(&value, epoch, &mut batch).unwrap();

        assert_eq!(batch.events.len(), 2);
        assert_eq!(batch.events[0], (0, 0, 259, epoch + 1000));
        assert_eq!(batch.events[1], (1, 0, 259, epoch + 5000));
        assert_eq!(batch.events_dropped, 3);
        assert_eq!(batch.pending, 7);

        assert_eq!(
            batch.states,
            [
                StateRecord {
                    timestamp: epoch + 2000,
                    thread: 259,
                    state: RunState::Running,
                },
                StateRecord {
                    timestamp: epoch + 3000,
                    thread: 7171,
                    state: RunState::Waiting,
                },
            ]
        );
    }

    #[test]
    fn thread_names_are_read_from_any_reply_that_has_them() {
        let mut names = Vec::new();
        thread_names(
            &json!({ "denied": 3, "threadNames": { "259": "main", "7171": "worker" } }),
            &mut names,
        );
        names.sort();
        assert_eq!(
            names,
            [
                (ThreadId(259), "main".to_string()),
                (ThreadId(7171), "worker".to_string())
            ]
        );

        // NOTE: `names` in a drain reply are the probes' labels, not threads'.
        let mut batch = DrainBatch::default();
        let value = json!({
            "names": ["probe"], "quads": [], "states": [],
            "threadNames": { "259": "main" },
        });
        parse_drain(&value, 0, &mut batch).unwrap();
        assert_eq!(batch.thread_names, [(ThreadId(259), "main".to_string())]);

        let mut none = Vec::new();
        thread_names(&json!({ "denied": 0 }), &mut none);
        thread_names(&json!({ "threadNames": { "not a port": "x" } }), &mut none);
        assert!(none.is_empty());
    }

    #[test]
    fn a_malformed_drain_is_an_error_not_a_silent_truncation() {
        let mut batch = DrainBatch::default();
        // Thread states come in triples.
        let value = json!({ "quads": [], "states": [1000, 259, 1, 2000] });
        let err = parse_drain(&value, 0, &mut batch).unwrap_err();
        assert!(err.to_string().contains("multiple of three"), "{err}");

        // Instrumentation events must come in quads.
        let value = json!({ "quads": [0, 0, 259], "states": [] });
        let err = parse_drain(&value, 0, &mut DrainBatch::default()).unwrap_err();
        assert!(err.to_string().contains("multiple of four"), "{err}");
    }

    #[test]
    fn clearing_a_batch_keeps_its_capacity() {
        let mut batch = DrainBatch::default();
        batch.events.extend([(0, 0, 259, 1), (1, 0, 259, 2)]);
        let capacity = batch.events.capacity();
        batch.clear();
        assert!(batch.events.is_empty());
        assert_eq!(batch.events.capacity(), capacity, "buffers are reused");
    }
}

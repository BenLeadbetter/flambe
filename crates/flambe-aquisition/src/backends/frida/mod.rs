//! The Frida backend: instrumentation and thread states from one agent.
//!
//! M0 chose Frida as the primary backend — it clears the exit criterion
//! unprivileged, with SIP enabled — and this is its implementation behind
//! [`Backend`]. Both halves of the event stream come from the same agent
//! (`agent.js`), which is what makes "thread states and instrumentation are one
//! timeline" true by construction rather than by conversion: both stamp
//! `CLOCK_UPTIME_RAW` and both identify threads by Mach thread port.
//!
//! The agent polls thread run states; it never suspends a thread or walks a
//! stack, so this backend produces no [`RawEvent::Sample`]s. The stack-walking
//! sampler M1 built was removed on 2026-11-13, when the views became
//! instrumented-only (PLAN.md).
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

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use frida::{Frida, Message, ScriptHandler, ScriptOption};
use serde_json::{Value, json};
use tracing::{debug, error, info, warn};

use crate::backend::{
    AcquisitionError, Backend, BackendInfo, Capabilities, DrainReport, EventSink, FunctionSpec,
    InstrumentedFunction, ProbeId, RawEvent, Result, SchedulingFidelity,
};
use crate::clock::Nanos;
use crate::cost::ProbeCost;
use crate::event::RunState;
use crate::symbols::{Module, ModuleMap, ResolvedFrame, SymbolIndex};
use crate::thread::{ThreadId, ThreadIdSpace};

const AGENT: &str = include_str!("agent.js");

/// Default thread-state poll interval: 1 kHz per thread, the rate the agent's
/// C loop was measured holding to within 0.04% when it also walked stacks.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(1);

/// The longest the host waits on any one call into the target.
///
/// NOTE: the slowest call measured is a drain under a heavy instrumented set,
/// at a mean of 76 ms (`docs/m1-acquisition.md`), so this is over twenty times
/// that. It is also how long a quit can take when the target dies mid-call.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(2);

/// The process-wide Frida runtime.
///
/// Deliberately one per process: `Frida` is a unit struct whose real content is
/// frida-core's global state, and obtaining it repeatedly is what multiplies
/// `frida-helper` processes.
fn runtime() -> &'static Frida {
    static RUNTIME: OnceLock<Frida> = OnceLock::new();
    // SAFETY: `frida_init` is idempotent and documented as safe to call more
    // than once; `OnceLock` means we call it exactly once regardless.
    RUNTIME.get_or_init(|| unsafe { Frida::obtain() })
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

/// Set once any backend in this process has given up on a call into its target.
///
/// Closing the device manager detaches every session, and detaching waits on the
/// target, so with a call parked on a target that will never answer the close
/// never returns and the process never exits. Skipping it costs at most an
/// orphaned `frida-helper`; not skipping it costs the exit.
static GAVE_UP: AtomicBool = AtomicBool::new(false);

fn device_manager() -> &'static Mutex<ManagerHandle> {
    MANAGER.get_or_init(|| {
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
extern "C" fn close_device_manager() {
    let Some(mutex) = MANAGER.get() else {
        return;
    };
    if GAVE_UP.load(Ordering::Acquire) {
        // NOTE: no logging here. This runs after `main` has returned, and the
        // log file's writer thread may already be gone. The give-up itself
        // was logged when it happened.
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
    names: Vec<String>,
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
        self.names.clear();
        self.events_dropped = 0;
        self.states_dropped = 0;
        self.pending = 0;
    }
}

enum Command {
    Instrument { address: u64, label: String },
    Uninstrument { index: u32 },
    Resolve(String),
    Modules,
    Symbolicate(Vec<u64>),
    StartPolling(u32),
    StopPolling,
    Drain { limit: u32, buffer: Box<DrainBatch> },
    Shutdown,
}

impl Command {
    /// The agent call this becomes, for errors and logs.
    fn name(&self) -> &'static str {
        match self {
            Command::Instrument { .. } => "instrument",
            Command::Uninstrument { .. } => "uninstrument",
            Command::Resolve(_) => "resolve",
            Command::Modules => "modules",
            Command::Symbolicate(_) => "symbolicate",
            Command::StartPolling(_) => "startPolling",
            Command::StopPolling => "stopPolling",
            Command::Drain { .. } => "drain",
            Command::Shutdown => "shutdown",
        }
    }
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
    poll_interval: Duration,
    started: bool,
    polling_requested: bool,
    /// Set once a call has timed out. The agent thread is then parked in that
    /// call for good, so nothing is sent to it again and it is never joined.
    wedged: Cell<bool>,
}

impl FridaBackend {
    /// Attach to an already-running process.
    ///
    /// Attach, never spawn: "without relaunching the target" is the whole
    /// premise, and a spawn-based path would quietly weaken it.
    pub fn attach(pid: u32) -> Result<FridaBackend> {
        let (request_tx, request_rx) = channel::<Request>();
        let (ready_tx, ready_rx) = channel::<Result<AgentInfo>>();

        let worker = std::thread::Builder::new()
            .name(format!("flambe-frida-{pid}"))
            .spawn(move || agent_thread(pid, request_rx, ready_tx))
            .map_err(AcquisitionError::Io)?;

        let agent = match ready_rx.recv() {
            Ok(result) => result?,
            Err(_) => {
                return Err(AcquisitionError::Attach {
                    pid,
                    message: "agent thread died before reporting".into(),
                });
            }
        };

        info!(
            pid,
            frida = %agent.frida_version,
            arch = %agent.arch,
            "attached"
        );

        Ok(FridaBackend {
            pid,
            info: BackendInfo {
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
            },
            agent,
            requests: request_tx,
            worker: Some(worker),
            probes: Vec::new(),
            buffer: Some(Box::default()),
            poll_interval: DEFAULT_POLL_INTERVAL,
            started: false,
            polling_requested: true,
            wedged: Cell::new(false),
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// The agent's `CLOCK_UPTIME_RAW` reading at load. Every timestamp the agent
    /// reports is a delta from this, so adding it is the whole of the clock
    /// normalisation for this backend — there is no offset to calibrate,
    /// because the agent reads the same clock the host does.
    pub fn epoch(&self) -> Nanos {
        self.agent.epoch
    }

    pub fn main_module(&self) -> Option<&Module> {
        self.agent.main_module.as_ref()
    }

    fn send(&self, command: Command) -> Result<Reply> {
        let call = command.name();
        if self.wedged.get() {
            return Err(self.lost(call));
        }
        let (tx, rx) = channel();
        self.requests
            .send(Request { command, reply: tx })
            .map_err(|_| AcquisitionError::NotAttached)?;
        match rx.recv_timeout(CALL_TIMEOUT) {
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
                        debug!(%name, address, "resolved through the agent, not from disk");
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
        if self.polling_requested {
            let micros = self.poll_interval.as_micros().min(u128::from(u32::MAX)) as u32;
            let reply = self.send_value(Command::StartPolling(micros))?;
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
        self.started = false;
        info!(pid = self.pid, "recording stopped");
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

    fn uninstrument(&mut self, probe: ProbeId) -> Result<()> {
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

        let mut report = DrainReport {
            events: 0,
            dropped: batch.events_dropped + batch.states_dropped,
        };

        for &(kind, index, thread, timestamp) in &batch.events {
            let probe = ProbeId(index);
            let thread = ThreadId(thread);
            sink.accept(if kind == 0 {
                RawEvent::Enter {
                    probe,
                    thread,
                    timestamp,
                }
            } else {
                RawEvent::Exit {
                    probe,
                    thread,
                    timestamp,
                }
            });
            report.events += 1;
        }

        for record in &batch.states {
            sink.accept(RawEvent::ThreadState {
                thread: ThreadId(record.thread),
                timestamp: record.timestamp,
                state: record.state,
            });
            report.events += 1;
        }

        batch.clear();
        self.buffer = Some(batch);
        Ok(report)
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
                        crate::symbols::demangle(n)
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
        debug!(pid = self.pid, "detached");
    }
}

unsafe extern "C" {
    fn kill(pid: std::ffi::c_int, signal: std::ffi::c_int) -> std::ffi::c_int;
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
    // NOTE: EPERM means it exists but is not ours to signal.
    std::io::Error::last_os_error().raw_os_error() != Some(ESRCH)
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

impl ScriptHandler for NoMessages {
    fn on_message(&mut self, _message: Message, _data: Option<Vec<u8>>) {}
}

/// The thread that owns everything frida-core.
fn agent_thread(pid: u32, requests: Receiver<Request>, ready: Sender<Result<AgentInfo>>) {
    let device = match device_manager()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .0
        .ok_or_else(|| "the process is exiting".to_string())
        // SAFETY: the pointer is from `Box::into_raw` and is only ever destroyed
        // by `close_device_manager`, at exit, after taking it out from under
        // this lock. While it is `Some` it is valid, and everything else only
        // reads through it.
        .and_then(|manager| {
            unsafe { &*manager }
                .get_local_device()
                .map_err(|e| e.to_string())
        }) {
        Ok(device) => device,
        Err(e) => {
            let _ = ready.send(Err(AcquisitionError::Attach {
                pid,
                message: format!("no local device: {e}"),
            }));
            return;
        }
    };

    // Bound to a variable rather than used inline: M0 found the crate's
    // lifetimes are strict enough that a temporary here does not outlive the
    // script created from it.
    let session = match device.attach(pid) {
        Ok(session) => session,
        Err(e) => {
            let _ = ready.send(Err(AcquisitionError::Attach {
                pid,
                message: e.to_string(),
            }));
            return;
        }
    };

    let mut options = ScriptOption::default();
    let mut script = match session.create_script(AGENT, &mut options) {
        Ok(script) => script,
        Err(e) => {
            let _ = ready.send(Err(AcquisitionError::Attach {
                pid,
                message: format!("creating the agent script: {e}"),
            }));
            let _ = session.detach();
            return;
        }
    };
    if let Err(e) = script.handle_message(NoMessages) {
        let _ = ready.send(Err(AcquisitionError::Attach {
            pid,
            message: format!("registering the agent message handler: {e}"),
        }));
        let _ = session.detach();
        return;
    }
    if let Err(e) = script.load() {
        let _ = ready.send(Err(AcquisitionError::Attach {
            pid,
            message: format!("loading the agent script: {e}"),
        }));
        let _ = session.detach();
        return;
    }

    // No message handler is registered. That is deliberate: the crate's
    // streaming path is unsound in 0.17.2 (it reinterprets the handler pointer),
    // so the agent never calls send() and the host only ever pulls.
    let info = match script.exports.call("setup", None) {
        Ok(Some(value)) => match parse_agent_info(&value) {
            Ok(info) => info,
            Err(e) => {
                let _ = ready.send(Err(e));
                teardown(&mut script, &session);
                return;
            }
        },
        Ok(None) => {
            let _ = ready.send(Err(AcquisitionError::Protocol {
                call: "setup".into(),
                message: "agent returned nothing".into(),
            }));
            teardown(&mut script, &session);
            return;
        }
        Err(e) => {
            let _ = ready.send(Err(AcquisitionError::Agent {
                call: "setup".into(),
                message: e.to_string(),
            }));
            teardown(&mut script, &session);
            return;
        }
    };

    let epoch = info.epoch;
    if ready.send(Ok(info)).is_err() {
        teardown(&mut script, &session);
        return;
    }

    while let Ok(Request { command, reply }) = requests.recv() {
        if matches!(command, Command::Shutdown) {
            let _ = reply.send(Ok(Reply::Done));
            break;
        }
        // NOTE: a call into a target that has gone may never return (see the
        // module docs), so check first. Checking after too turns a call that
        // failed because the target went mid-call into the reason it failed.
        let result = if session.is_detached() {
            Err(AcquisitionError::TargetExited { pid })
        } else {
            handle(&mut script, epoch, command).map_err(|e| {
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

    teardown(&mut script, &session);
}

fn teardown(script: &mut frida::Script<'_>, session: &frida::Session<'_>) {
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
        Command::Resolve(name) => call(script, "resolve", Some(json!([name]))).map(Reply::Value),
        Command::StartPolling(micros) => {
            call(script, "startPolling", Some(json!([micros]))).map(Reply::Value)
        }
        Command::StopPolling => call(script, "stopPolling", None).map(Reply::Value),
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
    })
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
fn parse_drain(value: &Value, epoch: Nanos, batch: &mut DrainBatch) -> Result<()> {
    let protocol = |message: &str| AcquisitionError::Protocol {
        call: "drain".into(),
        message: message.to_string(),
    };

    if let Some(names) = value.get("names").and_then(Value::as_array) {
        batch.names = names
            .iter()
            .map(|n| n.as_str().unwrap_or_default().to_string())
            .collect();
    }
    batch.events_dropped = value
        .get("eventsDropped")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    batch.states_dropped = value
        .get("statesDropped")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    batch.pending = value
        .get("eventsPending")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        + value
            .get("statesPending")
            .and_then(Value::as_u64)
            .unwrap_or(0);

    let quads = value
        .get("quads")
        .and_then(Value::as_array)
        .ok_or_else(|| protocol("no instrumentation events array"))?;
    if quads.len() % 4 != 0 {
        return Err(protocol(
            "instrumentation events are not a multiple of four",
        ));
    }
    batch.events.reserve(quads.len() / 4);
    for quad in quads.chunks_exact(4) {
        let kind = quad[0].as_u64().ok_or_else(|| protocol("bad event kind"))? as u32;
        let index = quad[1]
            .as_u64()
            .ok_or_else(|| protocol("bad probe index"))? as u32;
        let thread = quad[2].as_u64().ok_or_else(|| protocol("bad thread id"))? as u32;
        let delta = quad[3].as_u64().ok_or_else(|| protocol("bad timestamp"))?;
        batch.events.push((kind, index, thread, epoch + delta));
    }

    let flat = value
        .get("states")
        .and_then(Value::as_array)
        .ok_or_else(|| protocol("no thread states array"))?;
    if flat.len() % 3 != 0 {
        return Err(protocol("thread states are not a multiple of three"));
    }
    batch.states.reserve(flat.len() / 3);
    for triple in flat.chunks_exact(3) {
        let delta = triple[0]
            .as_u64()
            .ok_or_else(|| protocol("bad thread state time"))?;
        let thread = triple[1]
            .as_u64()
            .ok_or_else(|| protocol("bad thread state thread"))? as u32;
        let state = run_state(triple[2].as_u64().unwrap_or(0));
        batch.states.push(StateRecord {
            timestamp: epoch + delta,
            thread,
            state,
        });
    }
    Ok(())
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

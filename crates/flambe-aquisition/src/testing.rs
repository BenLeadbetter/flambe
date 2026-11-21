//! A `Backend` made of scripted data.
//!
//! The point of putting the [`Backend`] trait where it is, is that everything
//! above it can be tested without a live process — no Frida, no `task_for_pid`,
//! no target to build. This is the demonstration: thirty lines of scripted
//! events standing in for a running program, so the session's ingest path and
//! every projection over a capture can be checked with exact, chosen inputs.
//!
//! The integration tests' live `Target` (in `tests/support`) is the other
//! half: the process they attach to. Use this one wherever the thing under test
//! is above the trait, including in the crates above this one.
//!
//! Only compiled with the `testing` feature. It is test support, not a backend
//! the application may choose, which is why it can be public when the real
//! backends are not.

use std::sync::{Arc, Mutex};

use crate::backend::{
    AcquisitionError, Backend, BackendInfo, Capabilities, DrainReport, EventSink, FunctionSpec,
    InstrumentedFunction, ProbeId, RawEvent, Result, SchedulingFidelity,
};
use crate::{
    Module, ModuleMap, ProbeCost, ResolvedFrame, RunState, Session, StackRef, ThreadId,
    ThreadIdSpace,
};

/// Base of the fake target's only module.
pub const BASE: u64 = 0x1_0000_0000;
/// An address in no module at all — a corrupt unwind, or Frida's hidden
/// trampoline memory.
pub const UNMAPPED: u64 = 0x9_9999_0000;
/// The pid [`session_with`] pretends to be attached to.
pub const PID: u32 = 4242;

#[derive(Debug, Clone)]
pub enum Scripted {
    Enter(u32, u32, u64),
    Exit(u32, u32, u64),
    /// An entry made from the stack the probe calls `stack`.
    EnterFrom {
        probe: u32,
        thread: u32,
        timestamp: u64,
        stack: u32,
    },
    /// A stack, as a probe sends it: return addresses leaf first, out to the
    /// stack `parent` if it is not 0. See [`RawEvent::Stack`].
    Stack {
        id: u32,
        parent: u32,
        thread: u32,
        frames: Vec<u64>,
    },
    Sample {
        thread: u32,
        timestamp: u64,
        frames: Vec<u64>,
    },
    /// A sample taken while the thread was in `state`. [`Scripted::Sample`] is
    /// always [`RunState::Running`].
    SampleIn {
        thread: u32,
        timestamp: u64,
        frames: Vec<u64>,
        state: RunState,
    },
    /// A sample on one of the instrumentation agent's own threads. Flagged the
    /// way a real backend flags them, so the agent-thread filter has something
    /// to filter.
    AgentSample {
        thread: u32,
        timestamp: u64,
        frames: Vec<u64>,
    },
    /// A polled thread state, as the Frida backend reports them.
    ThreadState {
        thread: u32,
        timestamp: u64,
        state: RunState,
    },
    /// The name a thread has given itself.
    ThreadName {
        thread: u32,
        name: String,
    },
    /// The target exits here. The drain that reaches this delivers what came
    /// before it and then fails, as does every call after, with
    /// [`AcquisitionError::TargetExited`].
    TargetExits,
}

pub struct FakeBackend {
    info: BackendInfo,
    script: Arc<Mutex<Vec<Scripted>>>,
    probes: Vec<InstrumentedFunction>,
    next_probe: u32,
    dropped: u64,
    started: bool,
    stopped: bool,
    exited: bool,
}

impl FakeBackend {
    pub fn new(script: Vec<Scripted>, dropped: u64) -> FakeBackend {
        FakeBackend {
            info: BackendInfo {
                name: "fake".into(),
                engine_version: None,
                capabilities: Capabilities {
                    thread_states: true,
                    instrumentation: true,
                    live_instrumented_set: true,
                    remote_symbolication: false,
                },
                probe_cost: ProbeCost::FRIDA_CMODULE,
                scheduling_fidelity: SchedulingFidelity::Polled,
                raw_thread_id_space: ThreadIdSpace::MachPort,
                requires_root: false,
            },
            script: Arc::new(Mutex::new(script)),
            probes: Vec::new(),
            next_probe: 0,
            dropped,
            started: false,
            stopped: false,
            exited: false,
        }
    }
}

impl FakeBackend {
    /// The script, to add to after the backend has gone into a session: the
    /// next drain delivers whatever is in it.
    pub fn script(&self) -> Arc<Mutex<Vec<Scripted>>> {
        Arc::clone(&self.script)
    }

    fn alive(&self) -> Result<()> {
        if self.exited {
            return Err(AcquisitionError::TargetExited { pid: PID });
        }
        Ok(())
    }
}

impl Backend for FakeBackend {
    fn info(&self) -> &BackendInfo {
        &self.info
    }

    fn start(&mut self) -> Result<()> {
        self.alive()?;
        self.started = true;
        Ok(())
    }

    fn stop(&mut self) -> Result<()> {
        self.alive()?;
        self.stopped = true;
        Ok(())
    }

    fn instrument(&mut self, spec: &FunctionSpec) -> Result<InstrumentedFunction> {
        let address = match spec {
            FunctionSpec::Address(a) => *a,
            _ => BASE + 0x1000,
        };
        let probe = ProbeId(self.next_probe);
        self.next_probe += 1;
        let instrumented = InstrumentedFunction {
            probe,
            spec: spec.clone(),
            address,
            resolved: ResolvedFrame {
                module: "fake".into(),
                name: None,
                raw_name: None,
                module_offset: address - BASE,
                offset_into_symbol: None,
                function_start: Some(address),
            },
        };
        self.probes.push(instrumented.clone());
        Ok(instrumented)
    }

    fn uninstrument(&mut self, probe: ProbeId) -> Result<()> {
        self.probes.retain(|p| p.probe != probe);
        Ok(())
    }

    fn instrumented(&self) -> Vec<InstrumentedFunction> {
        self.probes.clone()
    }

    fn events(&mut self, sink: &mut dyn EventSink) -> Result<DrainReport> {
        self.alive()?;
        let script = std::mem::take(&mut *self.script.lock().unwrap());
        let mut events = 0;
        for item in &script {
            match item {
                Scripted::Enter(probe, thread, timestamp) => sink.accept(RawEvent::Enter {
                    probe: ProbeId(*probe),
                    thread: ThreadId(*thread),
                    timestamp: *timestamp,
                    stack: None,
                }),
                Scripted::EnterFrom {
                    probe,
                    thread,
                    timestamp,
                    stack,
                } => sink.accept(RawEvent::Enter {
                    probe: ProbeId(*probe),
                    thread: ThreadId(*thread),
                    timestamp: *timestamp,
                    stack: StackRef::new(*stack),
                }),
                Scripted::Stack {
                    id,
                    parent,
                    thread,
                    frames,
                } => {
                    let Some(id) = StackRef::new(*id) else {
                        continue;
                    };
                    sink.accept(RawEvent::Stack {
                        id,
                        parent: StackRef::new(*parent),
                        thread: ThreadId(*thread),
                        frames,
                    });
                }
                Scripted::Exit(probe, thread, timestamp) => sink.accept(RawEvent::Exit {
                    probe: ProbeId(*probe),
                    thread: ThreadId(*thread),
                    timestamp: *timestamp,
                }),
                Scripted::Sample {
                    thread,
                    timestamp,
                    frames,
                } => sink.accept(RawEvent::Sample {
                    thread: ThreadId(*thread),
                    timestamp: *timestamp,
                    frames,
                    state: RunState::Running,
                    truncated: false,
                    agent_thread: false,
                }),
                Scripted::SampleIn {
                    thread,
                    timestamp,
                    frames,
                    state,
                } => sink.accept(RawEvent::Sample {
                    thread: ThreadId(*thread),
                    timestamp: *timestamp,
                    frames,
                    state: *state,
                    truncated: false,
                    agent_thread: false,
                }),
                Scripted::AgentSample {
                    thread,
                    timestamp,
                    frames,
                } => sink.accept(RawEvent::Sample {
                    thread: ThreadId(*thread),
                    timestamp: *timestamp,
                    frames,
                    state: RunState::Running,
                    truncated: false,
                    agent_thread: true,
                }),
                Scripted::ThreadState {
                    thread,
                    timestamp,
                    state,
                } => sink.accept(RawEvent::ThreadState {
                    thread: ThreadId(*thread),
                    timestamp: *timestamp,
                    state: *state,
                }),
                Scripted::ThreadName { thread, name } => sink.accept(RawEvent::ThreadName {
                    thread: ThreadId(*thread),
                    name,
                }),
                Scripted::TargetExits => {
                    self.exited = true;
                    return self.alive().map(|()| DrainReport::default());
                }
            }
            events += 1;
        }
        let dropped = std::mem::take(&mut self.dropped);
        Ok(DrainReport { events, dropped })
    }

    fn modules(&mut self) -> Result<ModuleMap> {
        Ok(ModuleMap::new(vec![Module {
            name: "fake".into(),
            // No path: the module's symbols cannot be read from disk, which is
            // the dyld-shared-cache case.
            path: None,
            base: BASE,
            size: 0x10000,
        }]))
    }
}

/// A session over a [`FakeBackend`], as [`PID`].
pub fn session_with(script: Vec<Scripted>, dropped: u64) -> Session {
    Session::with_backend(PID, Box::new(FakeBackend::new(script, dropped))).expect("session")
}

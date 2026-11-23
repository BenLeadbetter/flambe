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

use crate::{
    Module, ModuleMap, ProbeCost, ResolvedFrame, RunState, Session, StackRef, ThreadId,
    ThreadIdSpace,
    backend::{
        AcquisitionError, Backend, BackendInfo, Capabilities, DrainReport, EventSink, FunctionSpec,
        InstrumentedFunction, ProbeId, RawEvent, Result, SchedulingFidelity,
    },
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
    /// A waiting probe went on at `address` as its module loaded. See
    /// [`RawEvent::ProbePlaced`].
    ProbePlaced {
        probe: u32,
        address: u64,
    },
    /// The target exits here. The drain that reaches this delivers what came
    /// before it and then fails, as does every call after, with
    /// [`AcquisitionError::TargetExited`]. At the head of the script, a check
    /// that the target is [alive](Backend::alive) finds it gone.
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
    /// Whether it pretends to have been launched, rather than attached to.
    launched: bool,
    /// Whether it pretends to have been launched and not yet let run.
    suspended: bool,
    /// Probes waiting for a module other than the fake one.
    waiting: Vec<(ProbeId, FunctionSpec)>,
}

impl FakeBackend {
    /// A backend that pretends to have launched its target, suspended: it
    /// must be resumed, and it can be killed.
    pub fn launched(script: Vec<Scripted>, dropped: u64) -> FakeBackend {
        FakeBackend {
            launched: true,
            suspended: true,
            ..FakeBackend::new(script, dropped)
        }
    }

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
            launched: false,
            suspended: false,
            waiting: Vec::new(),
        }
    }
}

impl FakeBackend {
    /// The script, to add to after the backend has gone into a session: the
    /// next drain delivers whatever is in it.
    pub fn script(&self) -> Arc<Mutex<Vec<Scripted>>> {
        Arc::clone(&self.script)
    }

    fn still_there(&self) -> Result<()> {
        if self.exited {
            return Err(AcquisitionError::TargetExited { pid: PID });
        }
        Ok(())
    }

    /// Move a waiting probe placed at `address` into the instrumented set.
    fn place(&mut self, probe: ProbeId, address: u64) {
        let Some(at) = self.waiting.iter().position(|(p, _)| *p == probe) else {
            return;
        };
        let (_, spec) = self.waiting.remove(at);
        self.probes.push(InstrumentedFunction {
            probe,
            spec,
            address,
            resolved: ResolvedFrame {
                module: "???".into(),
                name: None,
                raw_name: None,
                module_offset: 0,
                offset_into_symbol: None,
                function_start: Some(address),
            },
        });
    }
}

impl Scripted {
    /// What a backend would report for this item. `None` for a stack whose id
    /// is 0, which no probe sends, and for the target exiting, which is no
    /// event.
    fn raw(&self) -> Option<RawEvent<'_>> {
        match self {
            Scripted::Enter(probe, thread, timestamp) => Some(RawEvent::Enter {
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
            } => Some(RawEvent::Enter {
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
            } => StackRef::new(*id).map(|id| RawEvent::Stack {
                id,
                parent: StackRef::new(*parent),
                thread: ThreadId(*thread),
                frames,
            }),
            Scripted::Exit(probe, thread, timestamp) => Some(RawEvent::Exit {
                probe: ProbeId(*probe),
                thread: ThreadId(*thread),
                timestamp: *timestamp,
            }),
            Scripted::Sample {
                thread,
                timestamp,
                frames,
            } => Some(RawEvent::Sample {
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
            } => Some(RawEvent::Sample {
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
            } => Some(RawEvent::Sample {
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
            } => Some(RawEvent::ThreadState {
                thread: ThreadId(*thread),
                timestamp: *timestamp,
                state: *state,
            }),
            Scripted::ThreadName { thread, name } => Some(RawEvent::ThreadName {
                thread: ThreadId(*thread),
                name,
            }),
            Scripted::ProbePlaced { probe, address } => Some(RawEvent::ProbePlaced {
                probe: ProbeId(*probe),
                address: *address,
            }),
            Scripted::TargetExits => None,
        }
    }
}

impl Backend for FakeBackend {
    fn info(&self) -> &BackendInfo {
        &self.info
    }

    fn start(&mut self) -> Result<()> {
        self.still_there()?;
        self.started = true;
        Ok(())
    }

    fn stop(&mut self) -> Result<()> {
        self.still_there()?;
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

    fn instrument_when_loaded(&mut self, spec: &FunctionSpec) -> Result<ProbeId> {
        let probe = ProbeId(self.next_probe);
        self.next_probe += 1;
        self.waiting.push((probe, spec.clone()));
        Ok(probe)
    }

    fn waiting(&self) -> Vec<(ProbeId, FunctionSpec)> {
        self.waiting.clone()
    }

    fn uninstrument(&mut self, probe: ProbeId) -> Result<()> {
        self.probes.retain(|p| p.probe != probe);
        self.waiting.retain(|(p, _)| *p != probe);
        Ok(())
    }

    fn resume(&mut self) -> Result<()> {
        if !self.suspended {
            return Err(AcquisitionError::Unsupported(
                "resuming a target that is not suspended".into(),
            ));
        }
        self.suspended = false;
        Ok(())
    }

    fn kill(&mut self) -> Result<()> {
        if !self.launched {
            return Err(AcquisitionError::Unsupported(
                "killing a target it did not launch".into(),
            ));
        }
        self.exited = true;
        Ok(())
    }

    fn alive(&mut self) -> Result<()> {
        let mut script = self.script.lock().unwrap();
        if matches!(script.first(), Some(Scripted::TargetExits)) {
            script.remove(0);
            self.exited = true;
        }
        drop(script);
        self.still_there()
    }

    fn instrumented(&self) -> Vec<InstrumentedFunction> {
        self.probes.clone()
    }

    fn events(&mut self, sink: &mut dyn EventSink) -> Result<DrainReport> {
        self.still_there()?;
        let script = std::mem::take(&mut *self.script.lock().unwrap());
        let mut events = 0;
        for item in &script {
            if let Scripted::TargetExits = item {
                self.exited = true;
                return self.still_there().map(|()| DrainReport::default());
            }
            if let Scripted::ProbePlaced { probe, address } = item {
                self.place(ProbeId(*probe), *address);
            }
            if let Some(event) = item.raw() {
                sink.accept(event);
                events += 1;
            }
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

/// A session over a [`FakeBackend::launched`], as [`PID`]: what
/// [`Session::launch`] gives, suspended until resumed.
///
/// ```
/// use flambe_acquisition::testing::{Scripted, launched_with};
///
/// let mut session = launched_with(vec![Scripted::TargetExits], 0);
/// session.resume()?;
/// assert!(session.resume().is_err(), "it runs already");
/// assert!(session.alive().unwrap_err().ends_session(), "it has exited");
/// # Ok::<_, flambe_acquisition::AcquisitionError>(())
/// ```
pub fn launched_with(script: Vec<Scripted>, dropped: u64) -> Session {
    Session::with_backend(PID, Box::new(FakeBackend::launched(script, dropped))).expect("session")
}

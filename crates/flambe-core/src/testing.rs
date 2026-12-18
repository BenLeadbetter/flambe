//! Fixture captures, made without a session.
//!
//! `flambe-acquisition`'s scripted backend is how a crate that can run a
//! `Session` makes a capture to test with. A crate that only sees the values
//! (the TUI's components, given props) cannot, so this writes one with the
//! [`Recorder`] directly, from the same kind of script.
//!
//! What it makes matches what a session over the scripted backend makes of the
//! same script: functions named for their offset in one module, `fake`, at
//! [`BASE`], so the function a probe at `0x20` is on is `fake+0x20`, and each
//! return address of a probe's stack is named a byte back (`fake+0x20f` for
//! `BASE + 0x210`), as a session names a caller. It does no more than that:
//! no symbols, no samples, no backend.
//!
//! Only compiled with the `testing` feature.

use std::sync::Arc;

use flambe_flat::FlatMap;

use crate::{
    BackendInfo, Capabilities, CaptureMeta, Event, EventKind, FuncId, Nanos, ProbeCost, Recorder,
    RunState, SchedulingFidelity, StackId, StackRef, ThreadId, ThreadIdSpace,
    capture::Capture,
    intern::Function,
    model::{Model, ModelInner, Phase, Target, TargetKind},
};

/// Base of the fake target's only module.
pub const BASE: u64 = 0x1_0000_0000;
/// Size of the fake target's only module: an address past it is in no module.
pub const MODULE_SIZE: u64 = 0x10000;
/// The pid the fixtures pretend to be attached to.
pub const PID: u32 = 4242;

/// One item of a script: what a backend would report, in a form a test can
/// write.
#[derive(Debug, Clone)]
pub enum Scripted {
    /// `Enter(probe, thread, timestamp)`: the function the `probe`th entry of
    /// the instrumented set is on was entered.
    Enter(u32, u32, u64),
    /// `Exit(probe, thread, timestamp)`: and returned.
    Exit(u32, u32, u64),
    /// An entry made from the stack the probe calls `stack`.
    EnterFrom {
        probe: u32,
        thread: u32,
        timestamp: u64,
        stack: u32,
    },
    /// A stack, as a probe sends it: return addresses nearest first, out to
    /// the stack `parent` if it is not 0.
    Stack {
        id: u32,
        parent: u32,
        thread: u32,
        frames: Vec<u64>,
    },
    /// A thread's scheduling state, polled.
    ThreadState {
        thread: u32,
        timestamp: u64,
        state: RunState,
    },
    /// The name a thread has given itself.
    ThreadName { thread: u32, name: String },
}

/// The backend the fixtures pretend to have recorded on.
pub fn backend_info() -> BackendInfo {
    BackendInfo {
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
    }
}

/// The attached target the fixtures pretend to be.
pub fn target() -> Target {
    Target {
        pid: PID,
        backend: backend_info(),
        kind: TargetKind::Attached,
    }
}

/// A capture of `script`, with the functions at these offsets in the fake
/// module instrumented first, in probe order, so `Scripted::Enter(0, ..)` is
/// a call of the first. Still recording, or frozen, as `frozen` says; frozen,
/// it knows each call's stack and how each function was reached.
pub fn capture(functions: &[u64], script: &[Scripted], dropped: u64, frozen: bool) -> Arc<Capture> {
    let mut writer = Writer::new(functions);
    for item in script {
        writer.write(item);
    }
    writer.recorder.record_dropped(dropped);
    if frozen {
        writer.freeze()
    } else {
        writer.recorder.snapshot()
    }
}

/// The application's model with `capture` recording or frozen, attached to
/// [`target`]: what the reducer makes of a recording on the scripted backend.
pub fn recording(capture: Arc<Capture>) -> Model {
    let phase = if capture.is_frozen() {
        Phase::Idle
    } else {
        Phase::Recording {
            capture: capture.id(),
        }
    };
    let viewport = if capture.is_frozen() {
        crate::viewport::Viewport::Fit
    } else {
        crate::viewport::Viewport::Follow {
            per_column: crate::viewport::DEFAULT,
        }
    };
    Model::new(ModelInner {
        phase,
        target: Some(target()),
        capture: Some(capture),
        viewport,
        ..ModelInner::default()
    })
}

/// Writes a script into a [`Recorder`], as a session ingests a backend's
/// events.
struct Writer {
    recorder: Recorder,
    /// The function each probe is on, by probe id.
    probes: Vec<FuncId>,
    /// The stacks probes sent, by id: the parent's id and the frames.
    stacks: FlatMap<u32, (u32, Vec<u64>)>,
    /// The function each return address names, as interned.
    frames: FlatMap<u64, FuncId>,
}

impl Writer {
    fn new(functions: &[u64]) -> Writer {
        let mut writer = Writer {
            recorder: Recorder::new(meta()),
            probes: Vec::new(),
            stacks: FlatMap::default(),
            frames: FlatMap::default(),
        };
        writer.probes = functions
            .iter()
            .map(|&offset| writer.probe_function(offset))
            .collect();
        writer.recorder.set_instrumented(writer.probes.clone());
        writer
    }

    fn write(&mut self, item: &Scripted) {
        match item {
            Scripted::Enter(probe, thread, timestamp) => {
                self.call(*probe, *thread, *timestamp, EventKind::FunctionEnter, None)
            }
            Scripted::EnterFrom {
                probe,
                thread,
                timestamp,
                stack,
            } => self.call(
                *probe,
                *thread,
                *timestamp,
                EventKind::FunctionEnter,
                StackRef::new(*stack),
            ),
            Scripted::Exit(probe, thread, timestamp) => {
                self.call(*probe, *thread, *timestamp, EventKind::FunctionExit, None)
            }
            Scripted::Stack {
                id, parent, frames, ..
            } => {
                self.stacks.insert(*id, (*parent, frames.clone()));
            }
            Scripted::ThreadState {
                thread,
                timestamp,
                state,
            } => self.recorder.push(Event {
                timestamp: *timestamp,
                thread: ThreadId(*thread),
                cpu: None,
                kind: EventKind::ThreadSwitch { state: *state },
            }),
            Scripted::ThreadName { thread, name } => {
                self.recorder.name_thread(ThreadId(*thread), name)
            }
        }
    }

    /// Record an entry or a return of the function `probe` is on. A probe
    /// that is not in the set is ignored, as a session ignores one.
    fn call(
        &mut self,
        probe: u32,
        thread: u32,
        timestamp: Nanos,
        kind: fn(FuncId) -> EventKind,
        stack: Option<StackRef>,
    ) {
        let Some(&function) = self.probes.get(probe as usize) else {
            return;
        };
        let event = Event {
            timestamp,
            thread: ThreadId(thread),
            cpu: None,
            kind: kind(function),
        };
        self.recorder.push_with_stack(event, stack);
    }

    /// Intern each call's stack and count how each function was reached, then
    /// freeze.
    fn freeze(mut self) -> Arc<Capture> {
        let counted = count_by_stack(&self.recorder);
        let mut interned = FlatMap::<StackRef, StackId>::default();
        let counted: Vec<_> = counted
            .into_iter()
            .map(|(func, stack, calls)| {
                let stack = stack.and_then(|stack| self.stack(stack, &mut interned));
                (func, stack, calls)
            })
            .collect();
        let stacks = interned.iter().map(|(&at, &id)| (at, id)).collect();
        self.recorder
            .set_stacks(stacks, crate::Callers::new(counted));
        let end = self.recorder.snapshot().span().map_or(0, |(_, end)| end);
        self.recorder.freeze(end)
    }

    /// Intern the stack a probe called `at`, and the ones it is nested in.
    /// `None` if it, or one it is nested in, never arrived.
    fn stack(
        &mut self,
        at: StackRef,
        interned: &mut FlatMap<StackRef, StackId>,
    ) -> Option<StackId> {
        if let Some(&id) = interned.get(&at) {
            return Some(id);
        }
        let (parent, frames) = self.stacks.get(&at.get())?.clone();
        let mut prefix = match StackRef::new(parent) {
            Some(parent) => Some(self.stack(parent, interned)?),
            None => None,
        };
        for &address in frames.iter().rev() {
            let frame = self.caller(address);
            prefix = Some(self.recorder.tables_mut().stacks.push(prefix, frame));
        }
        let id = prefix?;
        interned.insert(at, id);
        Some(id)
    }

    /// The function a probe at `offset` is on.
    fn probe_function(&mut self, offset: u64) -> FuncId {
        self.function(
            format!("fake+{offset:#x}"),
            "fake",
            Some(BASE + offset),
            Some(offset),
        )
    }

    /// The function a return address names: the one holding the call, a byte
    /// back. Where it starts is not known.
    fn caller(&mut self, address: u64) -> FuncId {
        if let Some(&id) = self.frames.get(&address) {
            return id;
        }
        let id = if (BASE..BASE + MODULE_SIZE).contains(&address) {
            let offset = address - 1 - BASE;
            self.function(format!("fake+{offset:#x}"), "fake", None, Some(offset))
        } else {
            self.function("<unmapped>".into(), "???", None, None)
        };
        self.frames.insert(address, id);
        id
    }

    fn function(
        &mut self,
        name: String,
        module: &str,
        address: Option<u64>,
        module_offset: Option<u64>,
    ) -> FuncId {
        let tables = self.recorder.tables_mut();
        let function = Function {
            name: tables.strings.intern(&name),
            raw_name: None,
            module: tables.strings.intern(module),
            address,
            module_offset,
        };
        tables.functions.intern(function)
    }
}

/// A capture's description, recording from time 0.
fn meta() -> CaptureMeta {
    CaptureMeta {
        pid: PID,
        backend: "fake".into(),
        started_at: 0,
        frozen_at: None,
        wall_clock_unix_nanos: None,
        probe_cost: ProbeCost::FRIDA_CMODULE,
        instrumented: rpds::VectorSync::new_sync(),
    }
}

/// How many calls of each function came from each stack. A call already
/// running when recording began was entered unseen, so has no stack to count.
fn count_by_stack(recorder: &Recorder) -> Vec<(FuncId, Option<StackRef>, u64)> {
    let calls = recorder.calls();
    let mut pairs: Vec<_> = calls
        .threads()
        .flat_map(|(_, thread)| thread.rows())
        .flat_map(|row| row.iter())
        .filter(|slot| !slot.open.left)
        .map(|slot| (slot.func, slot.stack))
        .collect();
    pairs.sort_unstable();
    pairs
        .chunk_by(|a, b| a == b)
        .map(|run| (run[0].0, run[0].1, run.len() as u64))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frozen_capture_knows_its_calls_and_how_they_were_reached() {
        let script = [
            Scripted::Stack {
                id: 1,
                parent: 0,
                thread: 259,
                frames: vec![BASE + 0x210, BASE + 0x310],
            },
            Scripted::EnterFrom {
                probe: 0,
                thread: 259,
                timestamp: 1_000,
                stack: 1,
            },
            Scripted::Exit(0, 259, 1_100),
            // A probe not in the set is ignored.
            Scripted::Enter(7, 259, 1_200),
        ];
        let capture = capture(&[0x20], &script, 3, true);
        assert!(capture.is_frozen());
        assert_eq!(capture.dropped(), 3);
        let func = capture.meta().instrumented[0];
        assert_eq!(capture.function_name(func), "fake+0x20");
        let callers = capture.callers(func);
        assert_eq!(callers.len(), 1);
        let names: Vec<_> = callers[0]
            .stack
            .map(|stack| {
                capture
                    .stack_frames(stack)
                    .map(|f| capture.function_name(f).to_string())
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(names, ["fake+0x20f", "fake+0x30f"]);
    }

    #[test]
    fn a_recording_is_attached_and_its_capture_grows() {
        let script = [Scripted::ThreadName {
            thread: 259,
            name: "main".into(),
        }];
        let model = recording(capture(&[], &script, 0, false));
        assert!(model.phase.is_recording());
        assert_eq!(model.target, Some(target()));
        assert!(!model.capture.as_ref().unwrap().is_frozen());
    }
}

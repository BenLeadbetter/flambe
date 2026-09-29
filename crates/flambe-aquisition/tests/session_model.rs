//! The session's ingest path, driven by a scripted backend.
//!
//! The point of putting the `Backend` trait where it is, is that everything
//! above it can be tested without a live process — no Frida, no `task_for_pid`,
//! no target to build. These tests are the demonstration that the boundary is
//! real: address resolution, interning, placeholder frames, the probe-to-
//! function mapping and the drop accounting are all checked here against a
//! backend that is thirty lines of scripted data.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use flambe_aquisition::backend::{
    Backend, BackendInfo, Capabilities, DrainReport, EventSink, FunctionSpec, InstrumentedFunction,
    ProbeId, RawEvent, Result, SchedulingFidelity,
};
use flambe_aquisition::{
    EventKind, Module, ModuleMap, ProbeCost, ResolvedFrame, RunState, Session, ThreadId,
    ThreadIdSpace, capture::function_stats,
};

/// Base of the fake target's only module.
const BASE: u64 = 0x1_0000_0000;
/// An address in no module at all — a corrupt unwind, or Frida's hidden
/// trampoline memory.
const UNMAPPED: u64 = 0x9_9999_0000;

#[derive(Debug, Clone)]
enum Scripted {
    Enter(u32, u32, u64),
    Exit(u32, u32, u64),
    Sample {
        thread: u32,
        timestamp: u64,
        frames: Vec<u64>,
    },
}

struct FakeBackend {
    info: BackendInfo,
    script: Arc<Mutex<Vec<Scripted>>>,
    probes: Vec<InstrumentedFunction>,
    next_probe: u32,
    dropped: u64,
    started: bool,
    stopped: bool,
}

impl FakeBackend {
    fn new(script: Vec<Scripted>, dropped: u64) -> FakeBackend {
        FakeBackend {
            info: BackendInfo {
                name: "fake".into(),
                engine_version: None,
                capabilities: Capabilities {
                    sampling: true,
                    instrumentation: true,
                    live_instrumented_set: true,
                    remote_symbolication: false,
                },
                probe_cost: ProbeCost::FRIDA_CMODULE,
                scheduling_fidelity: SchedulingFidelity::Sampled,
                raw_thread_id_space: ThreadIdSpace::MachPort,
                requires_root: false,
            },
            script: Arc::new(Mutex::new(script)),
            probes: Vec::new(),
            next_probe: 0,
            dropped,
            started: false,
            stopped: false,
        }
    }
}

impl Backend for FakeBackend {
    fn info(&self) -> &BackendInfo {
        &self.info
    }

    fn start(&mut self) -> Result<()> {
        self.started = true;
        Ok(())
    }

    fn stop(&mut self) -> Result<()> {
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
        let script = std::mem::take(&mut *self.script.lock().unwrap());
        let mut events = 0;
        for item in &script {
            match item {
                Scripted::Enter(probe, thread, timestamp) => sink.accept(RawEvent::Enter {
                    probe: ProbeId(*probe),
                    thread: ThreadId(*thread),
                    timestamp: *timestamp,
                }),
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

fn session_with(script: Vec<Scripted>, dropped: u64) -> Session {
    Session::with_backend(4242, Box::new(FakeBackend::new(script, dropped))).expect("session")
}

#[test]
fn instrumentation_events_become_a_capture_with_real_statistics() {
    let mut session = session_with(
        vec![
            Scripted::Enter(0, 259, 1_000),
            Scripted::Enter(0, 7171, 1_500),
            Scripted::Exit(0, 259, 3_000),
            Scripted::Exit(0, 7171, 5_500),
        ],
        0,
    );
    let probe = session
        .instrument(&FunctionSpec::Address(BASE + 0x1000))
        .expect("instrument");
    assert_eq!(probe.probe, ProbeId(0));

    session.start_capture().expect("start");
    let capture = session.freeze().expect("freeze");

    let counts = capture.counts();
    assert_eq!(counts.function_enters, 2);
    assert_eq!(counts.function_exits, 2);
    assert_eq!(capture.threads().count(), 2);

    let stats = function_stats(&capture);
    assert_eq!(stats.size(), 1);
    let (_, s) = stats.iter().next().unwrap();
    assert_eq!(s.calls, 2, "one call on each thread");
    assert_eq!(s.min, 2_000);
    assert_eq!(s.max, 4_000);
    assert_eq!(s.unclosed, 0);
}

#[test]
fn a_frame_in_no_module_is_named_rather_than_dropped() {
    let mut session = session_with(
        vec![Scripted::Sample {
            thread: 259,
            timestamp: 1_000,
            // leaf first: two real frames with an unmappable one between them
            frames: vec![BASE + 0x20, UNMAPPED, BASE + 0x80],
        }],
        0,
    );
    session.start_capture().expect("start");
    let capture = session.freeze().expect("freeze");

    let stack = capture
        .events()
        .find_map(|e| match e.kind {
            EventKind::Sample(s) => Some(s),
            _ => None,
        })
        .expect("a sample");
    let frames: Vec<&str> = capture
        .stack_frames(stack)
        .map(|f| capture.function_name(f))
        .collect();
    assert_eq!(
        frames.len(),
        3,
        "the bad frame must not be spliced out, joining unrelated frames: {frames:?}"
    );
    assert_eq!(frames[1], "<unmapped>");
    // The module is known even though the names are not, so the frame is still
    // worth something.
    assert_eq!(frames[0], "fake+0x20");
    assert_eq!(session.stats().unmapped_frames, 1);
    assert_eq!(
        session.stats().trampoline_frames,
        0,
        "nothing is instrumented, so this is not a trampoline"
    );
}

#[test]
fn stacks_sharing_a_prefix_share_their_interned_nodes() {
    let mut session = session_with(
        vec![
            Scripted::Sample {
                thread: 259,
                timestamp: 1_000,
                frames: vec![BASE + 0x20, BASE + 0x40, BASE + 0x60],
            },
            Scripted::Sample {
                thread: 259,
                timestamp: 2_000,
                frames: vec![BASE + 0x30, BASE + 0x40, BASE + 0x60],
            },
        ],
        0,
    );
    session.start_capture().expect("start");
    let capture = session.freeze().expect("freeze");

    // Three distinct functions in the shared prefix and the two leaves.
    assert_eq!(capture.tables().functions.len(), 4);
    // main <- 0x40 <- {0x20, 0x30}: four nodes, not six.
    assert_eq!(
        capture.tables().stacks.len(),
        4,
        "the shared prefix should be interned once"
    );
}

#[test]
fn an_event_for_an_unknown_probe_is_counted_not_attributed() {
    let mut session = session_with(vec![Scripted::Enter(7, 259, 1_000)], 0);
    session.start_capture().expect("start");
    let capture = session.freeze().expect("freeze");

    assert_eq!(capture.counts().function_enters, 0, "nothing was invented");
    assert_eq!(session.stats().orphan_probe_events, 1);
}

#[test]
fn dropped_events_reach_the_capture_so_it_can_say_it_is_incomplete() {
    let mut session = session_with(vec![Scripted::Enter(0, 259, 1_000)], 12);
    session
        .instrument(&FunctionSpec::Address(BASE + 0x1000))
        .expect("instrument");
    session.start_capture().expect("start");
    let capture = session.freeze().expect("freeze");
    assert_eq!(capture.dropped(), 12);
}

#[test]
fn polling_publishes_a_growing_capture_and_freezing_ends_it() {
    let mut session = session_with(vec![], 0);
    session.start_capture().expect("start");
    let first = session.poll().expect("poll");
    let second = session.poll().expect("poll");
    assert_eq!(first.id(), second.id(), "one capture, many snapshots");
    assert_ne!(first, second, "each snapshot is a new value");
    assert!(!second.is_frozen());

    let frozen = session.freeze().expect("freeze");
    assert!(frozen.is_frozen());
    assert!(!session.is_recording());
}

#[test]
fn the_capture_carries_the_backends_probe_cost_rather_than_a_constant() {
    let mut session = session_with(vec![], 0);
    session.start_capture().expect("start");
    let capture = session.freeze().expect("freeze");
    let cost = capture.meta().probe_cost;
    assert_eq!(cost, ProbeCost::FRIDA_CMODULE);
    // The number the UI would warn from, derived here and not assumed.
    let budget = cost.sustainable_calls_per_second(0.01).unwrap();
    assert!((budget - 59_000.0).abs() < 1_000.0, "{budget}");
    assert_eq!(&*capture.meta().backend, "fake");
    assert_eq!(capture.meta().pid, 4242);
}

#[test]
fn a_new_capture_starts_clean_but_keeps_the_instrumented_set() {
    let mut session = session_with(vec![Scripted::Enter(0, 259, 1_000)], 0);
    session
        .instrument(&FunctionSpec::Address(BASE + 0x1000))
        .expect("instrument");
    session.start_capture().expect("start");
    let first = session.freeze().expect("freeze");
    assert_eq!(first.counts().function_enters, 1);

    // Recording is a window, not a session: the probes survive.
    assert_eq!(session.instrumented().len(), 1);
    session.start_capture().expect("start again");
    let second = session.freeze().expect("freeze");
    assert_ne!(first.id(), second.id());
    assert_eq!(
        second.counts().function_enters,
        0,
        "no carry-over of events"
    );
    assert_eq!(
        second.meta().instrumented.len(),
        1,
        "the new capture still records what is instrumented"
    );
}

#[test]
fn sampling_interval_requests_are_reported_as_unsupported_by_a_backend_without_it() {
    // The default trait method exists so a caller can tell "this backend cannot
    // sample" from "sampling failed".
    let mut backend = FakeBackend::new(vec![], 0);
    let err = backend
        .set_sampling_interval(Duration::from_millis(1))
        .expect_err("the fake does not implement it");
    assert!(err.to_string().contains("not supported"), "{err}");
}

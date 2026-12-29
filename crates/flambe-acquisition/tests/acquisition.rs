//! M1 end to end, against a real process on this machine.
//!
//! These are the tests that decide whether the acquisition layer actually
//! works, as opposed to compiling. Each one builds a small target, launches it,
//! attaches to it while it is already running, and checks a claim the design
//! rests on:
//!
//! * the M0 exit criterion still holds when it goes through the `Backend` trait
//!   rather than through a spike script;
//! * thread states and instrumentation events really do land on one timeline —
//!   same clock, same thread identity — which is what lets the thread lanes and
//!   the instrumented calls be drawn against each other;
//! * the thread-state poll reads run state without disturbing the thread;
//! * the host resolves the target's own symbols from disk;
//! * the instrumented set can change while the target runs;
//! * each instrumented call carries the stack it was made from, uninstrumented
//!   callers included.
//!
//! The agent no longer samples stacks (docs/design.md, 2026-11-13), so no
//! capture here holds an `EventKind::Sample`. The stacks it takes are the
//! probe's, at each instrumented function's entry (docs/spike-call-stacks.md).

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use flambe_acquisition as acquisition;
use flambe_core as core;

use acquisition::frida::{AttachOptions, FridaBackend, StackWalk, Transport};
use acquisition::{FunctionSpec, Placement, Session, read_functions};
use core::{Capture, EventKind, FuncId, LaunchSpec, ProbeId, Window, capture::function_stats};

use support::Target;

/// frida-core keeps process-wide state and each session spawns a helper, so the
/// tests take turns rather than attaching half a dozen times at once.
fn serialised() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Record for `duration`, polling at UI rate as the application would.
fn record(session: &mut Session, duration: Duration) -> std::sync::Arc<Capture> {
    session.start_capture().expect("start capture");
    let deadline = std::time::Instant::now() + duration;
    while std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(33));
        session.poll().expect("poll");
    }
    session.freeze().expect("freeze")
}

fn names_of(capture: &Capture, kind: fn(&EventKind) -> bool) -> BTreeSet<String> {
    capture
        .events()
        .filter(|e| kind(&e.kind))
        .filter_map(|e| match e.kind {
            EventKind::FunctionEnter(f) | EventKind::FunctionExit(f) => {
                Some(capture.function_name(f).to_string())
            }
            _ => None,
        })
        .collect()
}

/// The function named `name` in `capture`.
fn function(capture: &Capture, name: &str) -> FuncId {
    capture
        .tables()
        .functions
        .iter()
        .find(|(id, _)| capture.function_name(*id) == name)
        .unwrap_or_else(|| panic!("no {name} in the capture"))
        .0
}

/// How `name` was reached: each stack's callers by name, leaf first, with its
/// count of calls, or `None` for calls whose stack was not captured.
fn callers(capture: &Capture, name: &str) -> Vec<(Option<Vec<String>>, u64)> {
    capture
        .callers(function(capture, name))
        .iter()
        .map(|caller| {
            let frames = caller.stack.map(|stack| {
                capture
                    .stack_frames(stack)
                    .map(|f| capture.function_name(f).to_string())
                    .collect()
            });
            (frames, caller.calls)
        })
        .collect()
}

/// The calls of `name` made from stacks whose callers begin with `leaf`.
fn calls_from(callers: &[(Option<Vec<String>>, u64)], leaf: &[&str]) -> u64 {
    callers
        .iter()
        .filter(|(frames, _)| {
            frames.as_ref().is_some_and(|f| {
                f.len() >= leaf.len() && f.iter().zip(leaf).all(|(frame, name)| frame == name)
            })
        })
        .map(|(_, calls)| calls)
        .sum()
}

fn is_instrumentation(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::FunctionEnter(_) | EventKind::FunctionExit(_)
    )
}

#[test]
fn the_m0_criterion_holds_through_the_backend_trait() {
    let _guard = serialised();
    let target = skip_if_unbuildable!(Target::launch());
    let mut session = Session::attach(target.pid).expect("attach");

    for name in ["flambe_probe_b", "flambe_probe_c"] {
        session
            .instrument(&FunctionSpec::Name(name.into()))
            .unwrap_or_else(|e| panic!("instrumenting {name}: {e}"));
    }

    let capture = record(&mut session, Duration::from_millis(600));

    // 1. Selectivity. An event for a function we did not ask for is a failure,
    //    not a curiosity: over-instrumenting is the easy way to fake a pass.
    let traced = names_of(&capture, is_instrumentation);
    assert_eq!(
        traced,
        BTreeSet::from(["flambe_probe_b".to_string(), "flambe_probe_c".to_string()]),
        "only the instrumented functions may produce events"
    );

    // 2. Per-thread stack discipline. A global stack would make two threads'
    //    interleaved calls look like recursion and hide a real ordering bug.
    let mut ordered: Vec<_> = capture
        .events()
        .filter(|e| is_instrumentation(&e.kind))
        .collect();
    ordered.sort_by_key(|e| e.timestamp);
    let mut stacks: BTreeMap<_, Vec<&str>> = BTreeMap::new();
    let mut problems = Vec::new();
    for event in &ordered {
        let stack = stacks.entry(event.thread).or_default();
        match event.kind {
            EventKind::FunctionEnter(f) => stack.push(capture.function_name(f)),
            EventKind::FunctionExit(f) => {
                let name = capture.function_name(f);
                match stack.pop() {
                    // A return whose entry predates the capture is expected at
                    // the very start and is not a nesting failure.
                    None => {}
                    Some(top) if top != name => problems.push(format!(
                        "thread {}: {name} returned but {top} was on top",
                        event.thread
                    )),
                    Some(_) => {}
                }
            }
            _ => {}
        }
    }
    assert!(problems.is_empty(), "nesting violations: {problems:#?}");

    // 3. Complete calls actually happened, on more than one thread.
    let stats = function_stats(&capture, &Window::all());
    let by_name: BTreeMap<&str, _> = stats
        .iter()
        .map(|(f, s)| (capture.function_name(*f), *s))
        .collect();
    let b = by_name["flambe_probe_b"];
    let c = by_name["flambe_probe_c"];
    assert!(b.calls > 10, "too few calls to b: {by_name:#?}");
    assert!(c.calls > 10, "too few calls to c: {by_name:#?}");
    assert!(
        b.total >= c.total,
        "b encloses c, so it cannot have taken less time: {by_name:#?}"
    );
    assert!(
        capture.threads().count() >= 2,
        "the target has a worker thread; only {} seen",
        capture.threads().count()
    );

    assert_eq!(capture.dropped(), 0, "events were lost during the capture");
}

#[test]
fn thread_states_and_instrumentation_land_on_one_timeline() {
    let _guard = serialised();
    let target = skip_if_unbuildable!(Target::launch());
    let mut session = Session::attach(target.pid).expect("attach");
    session
        .instrument(&FunctionSpec::Name("flambe_probe_c".into()))
        .expect("instrument");

    let capture = record(&mut session, Duration::from_millis(600));

    let mut state_threads = BTreeSet::new();
    let mut instrumentation_threads = BTreeSet::new();
    let mut state_times = Vec::new();
    let mut instrumentation_times = Vec::new();
    for event in capture.events() {
        match event.kind {
            EventKind::ThreadSwitch { .. } => {
                state_threads.insert(event.thread);
                state_times.push(event.timestamp);
            }
            EventKind::FunctionEnter(_) | EventKind::FunctionExit(_) => {
                instrumentation_threads.insert(event.thread);
                instrumentation_times.push(event.timestamp);
            }
            EventKind::Sample(_) => panic!("the agent no longer samples stacks"),
        }
    }
    assert!(!state_times.is_empty(), "the poller produced nothing");
    assert!(
        !instrumentation_times.is_empty(),
        "no instrumentation events"
    );

    // The claim: both kinds of evidence describe the same threads, in the same
    // identity space. If the poller reported pthread ids and the probe reported
    // Mach ports, these sets would be disjoint and no lane would line up with
    // the calls made on it.
    let shared: Vec<_> = state_threads
        .intersection(&instrumentation_threads)
        .collect();
    assert_eq!(
        shared.len(),
        instrumentation_threads.len(),
        "every thread that ran an instrumented function should also have been \
         polled — states: {state_threads:?}, instrumentation: {instrumentation_threads:?}"
    );

    // And the same clock: interleaved, not two disjoint runs of timestamps.
    let (state_lo, state_hi) = (
        *state_times.iter().min().unwrap(),
        *state_times.iter().max().unwrap(),
    );
    let (probe_lo, probe_hi) = (
        *instrumentation_times.iter().min().unwrap(),
        *instrumentation_times.iter().max().unwrap(),
    );
    let overlap = state_hi
        .min(probe_hi)
        .saturating_sub(state_lo.max(probe_lo));
    let span = capture.duration();
    assert!(
        overlap * 2 > span,
        "thread states ({state_lo}..{state_hi}) and instrumentation \
         ({probe_lo}..{probe_hi}) should cover the same window; \
         overlap {overlap} of {span} ns"
    );

    // Polling kept running through the capture. Loose on purpose: this is a
    // check that the poller is running, not a benchmark.
    // NOTE: a 1 ms sleep lasts about 4 ms on the hosted CI runner, a VM, so
    // the poller runs at about 240 Hz there.
    let per_thread = state_times.len() as f64 / state_threads.len().max(1) as f64;
    let seconds = span as f64 / 1e9;
    let rate = per_thread / seconds;
    assert!(
        rate > 100.0,
        "polled at only {rate:.0} Hz per thread; the default is 1 kHz"
    );
}

#[test]
fn the_host_resolves_the_targets_own_symbols_from_disk() {
    let _guard = serialised();
    let target = skip_if_unbuildable!(Target::launch());
    let mut session = Session::attach(target.pid).expect("attach");

    // Checked against the module map rather than merely for being `Some`. The
    // agent has its own symbol lookup that will happily name a function the
    // host got wrong, so a test that only looked at final names would pass
    // with the slide arithmetic broken — which is exactly what happened once.
    // `object` reports a Mach-O's relative address base as 0, and taking that
    // literally put every address 4 GiB out.
    let address = session
        .symbols()
        .find_function("flambe_probe_c")
        .expect("the host must resolve the target's own symbols from disk");
    let module = session
        .symbols()
        .modules()
        .find(address)
        .expect("the resolved address must land in a loaded module")
        .clone();
    assert!(
        module.name.contains("flambe-m1-target"),
        "flambe_probe_c resolved to {address:#x}, which is in {}",
        module.name
    );
    let resolved = session
        .symbols()
        .resolve(address)
        .expect("a mapped address resolves");
    assert_eq!(resolved.name.as_deref(), Some("flambe_probe_c"));
    assert_eq!(resolved.offset_into_symbol, Some(0));

    // The symbol browser's list: the main executable's functions, at the same
    // runtime addresses the host resolves names to.
    let main = session.main_module().expect("a main module");
    assert!(main.name.contains("flambe-m1-target"), "{}", main.name);
    let functions = read_functions(&main).expect("the executable is on disk");
    let probes: Vec<_> = functions
        .entries()
        .iter()
        .filter(|f| f.name.starts_with("flambe_probe_"))
        .map(|f| &*f.name)
        .collect();
    assert_eq!(
        probes,
        ["flambe_probe_a", "flambe_probe_b", "flambe_probe_c"]
    );
    let c = functions
        .entries()
        .iter()
        .find(|f| &*f.name == "flambe_probe_c")
        .unwrap();
    assert_eq!(c.address, address);
}

/// The call-stack tab's question: how was this function reached? Only c is
/// instrumented, and it is reached two ways, so its stacks must name the
/// callers nobody instrumented.
#[test]
fn each_call_carries_the_stack_it_was_made_from() {
    let _guard = serialised();
    let target = skip_if_unbuildable!(Target::launch_with(&["--detour"]));
    let mut session = Session::attach(target.pid).expect("attach");
    session
        .instrument(&FunctionSpec::Name("flambe_probe_c".into()))
        .expect("instrument c");

    // Twice, because a probe sends a stack once per thread and refers to
    // it by id from then on, so the second capture's calls name stacks that
    // were sent during the first.
    for n in 0..2 {
        let capture = record(&mut session, Duration::from_millis(600));
        let capture = capture.as_ref();
        let c = callers(capture, "flambe_probe_c");

        for (frames, calls) in &c {
            assert!(
                frames.is_some(),
                "capture {n}: {calls} calls without a stack: {c:#?}"
            );
        }
        assert_eq!(session.stats().calls_without_stack, 0, "capture {n}");
        let through_b = calls_from(&c, &["flambe_probe_b", "flambe_probe_a"]);
        let through_detour = calls_from(&c, &["flambe_detour"]);
        assert!(through_b > 10, "capture {n}: through b: {c:#?}");
        assert!(
            through_detour > 10,
            "capture {n}: through the detour: {c:#?}"
        );
        // The loops take each way once, so the two are about even.
        assert!(
            through_b.abs_diff(through_detour) * 4 < through_b + through_detour,
            "capture {n}: {through_b} through b, {through_detour} through the detour"
        );
        let total: u64 = c.iter().map(|(_, calls)| calls).sum();
        assert_eq!(
            total,
            through_b + through_detour,
            "capture {n}: no other way to c: {c:#?}"
        );

        let named: BTreeSet<&str> = c
            .iter()
            .flat_map(|(frames, _)| frames.iter().flatten())
            .map(String::as_str)
            .collect();
        for placeholder in ["<unmapped>", "<probe trampoline>", "<unknown>"] {
            assert!(
                !named.contains(placeholder),
                "capture {n}: {placeholder} in {named:?}"
            );
        }
        assert_eq!(session.stats().unmapped_frames, 0, "capture {n}");

        // Every whole call of c names its stack.
        let index = capture.calls();
        for (thread, calls) in index.threads() {
            for slot in calls.rows().flat_map(|row| row.iter()) {
                if slot.open.left {
                    continue;
                }
                let stack = slot
                    .stack
                    .expect("a call entered in the capture has a stack");
                assert!(
                    capture.stack(stack).is_some(),
                    "capture {n}: thread {thread}: {stack:?} was not interned"
                );
            }
        }

        // A frame is a function the symbol browser lists, at the address it
        // instruments: the tab instruments a caller by it.
        let main = session.main_module().expect("a main module");
        let listed = read_functions(&main).expect("the executable is on disk");
        let detour = function(capture, "flambe_detour");
        let address = capture.function(detour).and_then(|f| f.address);
        let entry = listed
            .entries()
            .iter()
            .find(|f| &*f.name == "flambe_detour")
            .expect("the browser lists the detour");
        assert_eq!(address, Some(entry.address), "capture {n}");
    }
}

/// With b instrumented as well as c, the probe stops c's walk at b: past b,
/// Frida swapped the return address for its trampoline. c's stack is then b
/// joined to b's own, and must read as if the walk had gone straight through.
#[test]
fn a_stack_stopped_at_an_instrumented_caller_is_joined_to_its_stack() {
    let _guard = serialised();
    let target = skip_if_unbuildable!(Target::launch_with(&["--detour"]));
    let mut session = Session::attach(target.pid).expect("attach");
    for name in ["flambe_probe_b", "flambe_probe_c"] {
        session
            .instrument(&FunctionSpec::Name(name.into()))
            .unwrap_or_else(|e| panic!("instrumenting {name}: {e}"));
    }
    let capture = record(&mut session, Duration::from_millis(600));

    let b = callers(&capture, "flambe_probe_b");
    let c = callers(&capture, "flambe_probe_c");
    for (frames, _) in b.iter().chain(&c) {
        let frames = frames.as_ref().expect("every stack is captured");
        for frame in frames {
            assert!(
                !frame.starts_with('<'),
                "placeholder frame {frame} in {frames:?}"
            );
        }
    }
    assert!(calls_from(&c, &["flambe_detour"]) > 10, "{c:#?}");

    // c through b is b, then exactly one of b's own stacks.
    let b_stacks: Vec<&Vec<String>> = b.iter().filter_map(|(f, _)| f.as_ref()).collect();
    let mut joined = 0;
    for (frames, calls) in &c {
        let frames = frames.as_ref().expect("captured");
        if frames.first().map(String::as_str) != Some("flambe_probe_b") {
            continue;
        }
        assert!(
            b_stacks.iter().any(|s| s[..] == frames[1..]),
            "c's stack {frames:?} is b and one of b's stacks: {b_stacks:#?}"
        );
        joined += calls;
    }
    assert!(joined > 10, "c was reached through b: {c:#?}");
    assert_eq!(session.stats().calls_without_stack, 0);
}

/// The stacks of c in `target` by `stack_walk`, with c instrumented alone, so
/// that the walk goes all the way to the thread's entry.
fn stacks_of_c(target: &Target, stack_walk: StackWalk) -> BTreeMap<Vec<String>, u64> {
    let options = AttachOptions {
        stack_walk,
        ..AttachOptions::default()
    };
    let backend = FridaBackend::attach_with_options(target.pid, options).expect("attach");
    assert_eq!(backend.stack_walk(), stack_walk, "the walk asked for");
    let mut session = Session::with_backend(target.pid, Box::new(backend)).expect("session");
    session
        .instrument(&FunctionSpec::Name("flambe_probe_c".into()))
        .expect("instrument c");
    let capture = record(&mut session, Duration::from_millis(600));
    assert_eq!(session.stats().calls_without_stack, 0, "{stack_walk:?}");
    callers(&capture, "flambe_probe_c")
        .into_iter()
        .map(|(frames, calls)| (frames.expect("every stack is captured"), calls))
        .collect()
}

/// The probe's assembled walk (issue #35) is the one in use, and finds what
/// the C walk finds, every frame of a deep stack.
#[test]
fn the_assembled_walk_finds_what_the_c_walk_finds() {
    let _guard = serialised();
    let deep = ["--depth", "20"];
    let assembled = stacks_of_c(
        &skip_if_unbuildable!(Target::launch_with(&deep)),
        StackWalk::Assembled,
    );
    let compiled = stacks_of_c(
        &skip_if_unbuildable!(Target::launch_with(&deep)),
        StackWalk::Compiled,
    );

    let stacks = |by: &BTreeMap<Vec<String>, u64>| by.keys().cloned().collect::<BTreeSet<_>>();
    assert_eq!(stacks(&assembled), stacks(&compiled));
    for frames in assembled.keys() {
        let descents = frames.iter().filter(|f| *f == "flambe_descend").count();
        assert_eq!(descents, 20, "{frames:?}");
        for frame in frames {
            assert!(
                !frame.starts_with('<'),
                "placeholder frame {frame} in {frames:?}"
            );
        }
    }
}

#[test]
fn a_spinning_thread_polls_as_running() {
    let _guard = serialised();
    let target = skip_if_unbuildable!(Target::launch());
    let mut session = Session::attach(target.pid).expect("attach");
    let capture = record(&mut session, Duration::from_millis(600));

    // Both target threads spin and never block. The M1 sampler once read the
    // state after suspending the thread, which reports every thread as
    // stopped (by us); the poller never suspends, and this pins that.
    let mut states: BTreeMap<String, usize> = BTreeMap::new();
    for event in capture.events() {
        if let EventKind::ThreadSwitch { state } = event.kind {
            *states.entry(format!("{state:?}")).or_default() += 1;
        }
    }

    let total: usize = states.values().sum();
    let running = states.get("Running").copied().unwrap_or(0);
    assert!(total >= 200, "too few thread states: {states:?}");
    assert!(
        running * 10 >= total * 9,
        "a spinning thread should poll as running: {states:?}"
    );
}

#[test]
fn the_instrumented_set_can_change_while_the_target_runs() {
    let _guard = serialised();
    let target = skip_if_unbuildable!(Target::launch());
    let mut session = Session::attach(target.pid).expect("attach");

    // Phase 1: b and c.
    let b = session
        .instrument(&FunctionSpec::Name("flambe_probe_b".into()))
        .expect("instrument b");
    session
        .instrument(&FunctionSpec::Name("flambe_probe_c".into()))
        .expect("instrument c");
    let first = record(&mut session, Duration::from_millis(400));
    assert_eq!(
        names_of(&first, is_instrumentation),
        BTreeSet::from(["flambe_probe_b".to_string(), "flambe_probe_c".to_string()])
    );

    // Phase 2: add a, remove b — on the same still-running process.
    session
        .instrument(&FunctionSpec::Name("flambe_probe_a".into()))
        .expect("instrument a");
    session.uninstrument(b.probe).expect("uninstrument b");
    let second = record(&mut session, Duration::from_millis(400));
    assert_eq!(
        names_of(&second, is_instrumentation),
        BTreeSet::from(["flambe_probe_a".to_string(), "flambe_probe_c".to_string()]),
        "b should have stopped reporting and a should have started"
    );

    // Phase 3: put b back.
    session
        .instrument(&FunctionSpec::Name("flambe_probe_b".into()))
        .expect("re-instrument b");
    let third = record(&mut session, Duration::from_millis(400));
    assert_eq!(names_of(&third, is_instrumentation).len(), 3);

    assert!(
        session.uninstrument(ProbeId(999)).is_err(),
        "removing a probe that does not exist should fail, not silently pass"
    );
}

/// Issue #32: removing probes from functions that two threads call millions of
/// times a second, and putting them straight back, must leave the target alive.
#[test]
fn churning_probes_on_a_hot_target_does_not_crash_it() {
    let _guard = serialised();
    let mut target = skip_if_unbuildable!(Target::launch_with(&["--fast"]));
    let mut session = Session::attach(target.pid).expect("attach");
    session.start_capture().expect("start capture");

    for cycle in 0..150 {
        let churned = churn_once(&mut session);
        if let Some(status) = target.exited() {
            panic!("cycle {cycle}: the target died ({status}): {churned:?}");
        }
        churned.unwrap_or_else(|e| panic!("cycle {cycle}: {e}"));
    }
}

/// Letting go of a session mid-recording, probes still in and the poller still
/// running, unloads the agent from a busy target. The target must outlive it.
#[test]
fn dropping_a_recording_session_leaves_the_target_running() {
    let _guard = serialised();
    let mut target = skip_if_unbuildable!(Target::launch_with(&["--fast"]));
    for _ in 0..5 {
        let mut session = attach_and_instrument_all(&target, Transport::SharedMemory);
        session.start_capture().expect("start capture");
        std::thread::sleep(Duration::from_millis(50));
        session.poll().expect("poll");
        drop(session);
        // A thread left running in freed agent code takes a moment to
        // get there.
        std::thread::sleep(Duration::from_millis(100));
        if let Some(status) = target.exited() {
            panic!("the target died ({status}) when the session was dropped");
        }
    }
}

/// Instrument b and c, let them report briefly, then remove both probes.
fn churn_once(session: &mut Session) -> acquisition::Result<()> {
    let mut probes = Vec::new();
    for name in ["flambe_probe_b", "flambe_probe_c"] {
        probes.push(session.instrument(&FunctionSpec::Name(name.into()))?.probe);
    }
    std::thread::sleep(Duration::from_millis(10));
    session.poll()?;
    for probe in probes {
        session.uninstrument(probe)?;
    }
    Ok(())
}

#[test]
fn a_symbol_the_target_does_not_have_is_an_error_not_a_silent_no_op() {
    let _guard = serialised();
    let target = skip_if_unbuildable!(Target::launch());
    let mut session = Session::attach(target.pid).expect("attach");
    let err = session
        .instrument(&FunctionSpec::Name("no_such_function_anywhere".into()))
        .expect_err("should not resolve");
    assert!(
        err.to_string().contains("no_such_function_anywhere"),
        "{err}"
    );
    assert!(session.instrumented().is_empty());
}

/// Attach over `transport` and instrument a, b and c.
fn attach_and_instrument_all(target: &Target, transport: Transport) -> Session {
    let backend = FridaBackend::attach_with(target.pid, transport).expect("attach");
    assert_eq!(backend.transport(), transport, "the transport asked for");
    let mut session = Session::with_backend(target.pid, Box::new(backend)).expect("session");
    for name in ["flambe_probe_a", "flambe_probe_b", "flambe_probe_c"] {
        session
            .instrument(&FunctionSpec::Name(name.into()))
            .unwrap_or_else(|e| panic!("instrumenting {name}: {e}"));
    }
    session
}

/// The JSON drain topped out at ~230k events/s (docs/design.md §9 Q12). This target
/// produces several times that, and the shared rings must carry all of it.
#[test]
fn shared_rings_carry_a_busy_target_without_dropping_anything() {
    let _guard = serialised();
    let target = skip_if_unbuildable!(Target::launch_with(&["--work", "6000"]));
    let mut session = attach_and_instrument_all(&target, Transport::SharedMemory);

    let capture = record(&mut session, Duration::from_secs(2));
    let counts = session.counters().events;
    let seconds = capture.duration() as f64 / 1e9;
    let rate = (counts.function_enters + counts.function_exits) as f64 / seconds;
    eprintln!(
        "{} enters, {} exits, {} dropped in {seconds:.2} s: {rate:.0} events/s",
        counts.function_enters,
        counts.function_exits,
        capture.dropped()
    );

    // NOTE: the rate is a claim about a developer's Mac. The hosted CI runner,
    // a VM, runs the debug build at about 470k events/s, so CI checks only
    // that nothing is dropped. GitHub Actions sets CI.
    if std::env::var_os("CI").is_some() {
        eprintln!("SKIPPED: the rate check, on CI");
    } else {
        assert!(
            rate > 3.0 * 230_000.0,
            "the target should outrun the old JSON drain several times over, \
             but only {rate:.0} events/s were recorded"
        );
    }
    assert_eq!(capture.dropped(), 0, "nothing may be dropped");
    // Calls cut by the capture's edges are the only unmatched ones: one per
    // function per thread at each end.
    let unmatched = counts.function_enters.abs_diff(counts.function_exits);
    assert!(unmatched <= 12, "{unmatched} unmatched enters and exits");
}

#[test]
fn without_shared_memory_events_still_arrive_over_rpc() {
    let _guard = serialised();
    let target = skip_if_unbuildable!(Target::launch());
    let mut session = attach_and_instrument_all(&target, Transport::Rpc);

    let capture = record(&mut session, Duration::from_millis(400));
    assert_eq!(
        names_of(&capture, is_instrumentation).len(),
        3,
        "all three functions arrive over RPC"
    );
    let c = callers(&capture, "flambe_probe_c");
    assert!(
        calls_from(&c, &["flambe_probe_b", "flambe_probe_a"]) > 10,
        "stacks arrive over RPC too: {c:#?}"
    );
    for (frames, calls) in &c {
        assert!(frames.is_some(), "{calls} calls without a stack: {c:#?}");
    }
}

/// A thread's own name (`pthread_setname_np`) reaches the capture, by either
/// transport, while an unnamed one stays unnamed.
#[test]
fn a_thread_that_names_itself_is_named_in_the_capture() {
    let _guard = serialised();
    let target = skip_if_unbuildable!(Target::launch());
    for transport in [Transport::SharedMemory, Transport::Rpc] {
        let mut session = attach_and_instrument_all(&target, transport);
        let capture = record(&mut session, Duration::from_millis(400));
        let names: BTreeSet<&str> = capture
            .threads()
            .filter(|t| !t.is_agent)
            .filter_map(|t| t.name.and_then(|s| capture.string(s)))
            .collect();
        assert!(
            names.contains("flambe-worker"),
            "{transport:?}: thread names {names:?}"
        );
    }
}

/// The host's mapping outlives the target, so a capture whose target died
/// keeps what was still in the rings, not only what was drained before.
#[test]
fn a_target_that_dies_leaves_its_last_events_readable() {
    let _guard = serialised();
    let mut target = skip_if_unbuildable!(Target::launch());
    let mut session = attach_and_instrument_all(&target, Transport::SharedMemory);

    session.start_capture().expect("start capture");
    for _ in 0..3 {
        std::thread::sleep(Duration::from_millis(33));
        session.poll().expect("poll");
    }
    let drained = session.counters().events.function_enters;

    // Events keep landing in the rings with nobody draining them, then the
    // target goes.
    std::thread::sleep(Duration::from_millis(200));
    target.kill();

    let capture = session.freeze_drained();
    let enters = capture
        .events()
        .filter(|e| matches!(e.kind, EventKind::FunctionEnter(_)))
        .count() as u64;
    // NOTE: any events past those drained came from the rings after the
    // target died. How many is the machine's speed: on the hosted CI runner,
    // a VM, the 200 ms added fewer than the first 100 ms drained.
    assert!(
        enters > drained,
        "the last read should add the ~200 ms nobody drained: {drained} \
         enters drained before, {enters} after"
    );
}

/// A launched program is instrumented before its first instruction, so its
/// capture holds every call it made, from the first statement of `main` to
/// its exit (docs/launch-mode.md).
#[test]
fn a_launched_target_is_traced_from_its_first_call_to_its_exit() {
    let _guard = serialised();
    let binary = skip_if_unbuildable!(support::build());
    let report = support::scratch_dir()
        .expect("scratch")
        .join("launched.txt");
    let spec = LaunchSpec::new(
        binary.to_str().expect("a UTF-8 path"),
        [
            "--calls",
            "1000",
            "--exit",
            "return",
            "--report",
            report.to_str().expect("a UTF-8 path"),
        ],
    );

    let mut session = Session::launch(&spec).expect("launch");
    for name in ["flambe_probe_a", "flambe_probe_b", "flambe_probe_c"] {
        session
            .instrument(&FunctionSpec::Name(name.into()))
            .unwrap_or_else(|e| panic!("instrument {name}: {e}"));
    }
    session.start_capture().expect("start capture");
    session.resume().expect("resume");
    let capture = run_to_exit(&mut session);

    let loops = loops_reported(&report);
    let stats = function_stats(&capture, &Window::all());
    for name in ["flambe_probe_a", "flambe_probe_b", "flambe_probe_c"] {
        let calls = stats
            .iter()
            .find(|(f, _)| capture.function_name(**f) == name)
            .map_or(0, |(_, s)| s.calls);
        assert_eq!(calls, loops, "{name}: the target made {loops} calls");
    }
}

/// Poll at UI rate until the target has gone, then freeze what it left.
fn run_to_exit(session: &mut Session) -> std::sync::Arc<Capture> {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(33));
        match session.poll() {
            Ok(_) => {}
            Err(e) if e.ends_session() => return session.freeze_drained(),
            Err(e) => panic!("poll: {e}"),
        }
    }
    panic!("the launched target did not exit within 10 s");
}

/// The calls the bounded target's threads made between them, from the file
/// it writes as it exits.
fn loops_reported(report: &std::path::Path) -> u64 {
    let text = std::fs::read_to_string(report).expect("the target's report");
    let field = |key: &str| -> u64 {
        text.split_whitespace()
            .find_map(|word| word.strip_prefix(key))
            .and_then(|value| value.parse().ok())
            .unwrap_or_else(|| panic!("no {key} in {text:?}"))
    };
    field("main=") + field("worker=")
}

/// A launched target that is never let run would stay suspended for good once
/// Frida let go of it, so dropping its session kills it.
#[test]
fn a_launched_target_dropped_before_it_runs_is_not_left_suspended() {
    let _guard = serialised();
    let binary = skip_if_unbuildable!(support::build());
    let spec = LaunchSpec::new(binary.to_str().expect("a UTF-8 path"), ["--calls", "1"]);

    let session = Session::launch(&spec).expect("launch");
    let pid = session.pid();
    drop(session);

    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while is_live(pid) {
        assert!(
            std::time::Instant::now() < deadline,
            "pid {pid} is still there"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Whether `pid` is a process that has not ended. A zombie has ended: its
/// parent is frida-helper, which reaps it when it gets round to it.
fn is_live(pid: u32) -> bool {
    let output = std::process::Command::new("/bin/ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .expect("ps");
    let stat = String::from_utf8_lossy(&output.stdout);
    !stat.trim().is_empty() && !stat.trim().starts_with('Z')
}

/// A function in a library the target opens after it has started is chosen
/// before the target runs. Its probe waits for the library and goes on as it
/// loads, before its initialisers run, so every call into it is traced, the
/// constructor's included (issue #18).
#[test]
fn a_probe_waits_for_its_library_and_traces_it_from_its_load() {
    let _guard = serialised();
    let binary = skip_if_unbuildable!(support::build());
    let library = support::build_library().expect("build the library");
    let report = support::scratch_dir().expect("scratch").join("waits.txt");
    let spec = library_spec(&binary, &library, &report, 0);

    let mut session = Session::launch(&spec).expect("launch");
    let probe = match session.instrument_when_loaded(&library_probe(&library)) {
        Ok(Placement::Waiting(probe)) => probe,
        other => panic!("the library is not loaded yet, so the probe waits: {other:?}"),
    };
    assert_eq!(waiting_probes(&session), [probe]);
    session.start_capture().expect("start capture");
    session.resume().expect("resume");
    let capture = run_to_exit(&mut session);

    assert!(session.waiting().is_empty(), "placed as the library loaded");
    let made = reported(&report, "library=");
    assert_eq!(enters(&capture), made, "every call, the constructor's too");
}

/// A probe placed as its library loads while nothing is recording is on the
/// live target when a capture starts, though no drain read its placement.
#[test]
fn a_probe_placed_while_idle_traces_the_next_capture() {
    let _guard = serialised();
    let binary = skip_if_unbuildable!(support::build());
    let library = support::build_library().expect("build the library");
    let report = support::scratch_dir().expect("scratch").join("idle.txt");
    // The library loads, then the target waits 500 ms before calling into it.
    let spec = library_spec(&binary, &library, &report, 500);

    let mut session = Session::launch(&spec).expect("launch");
    let placement = session
        .instrument_when_loaded(&library_probe(&library))
        .expect("instrument when loaded");
    assert!(matches!(placement, Placement::Waiting(_)), "{placement:?}");
    session.resume().expect("resume");
    wait_for_module(&mut session, "libflambe-library.dylib");
    session.start_capture().expect("start capture");
    assert!(session.waiting().is_empty(), "placed before the capture");
    let capture = run_to_exit(&mut session);

    // The constructor's call came before the capture.
    let made = reported(&report, "library=");
    assert_eq!(
        enters(&capture),
        made - 1,
        "every call made while recording"
    );
}

/// Wait until `module` has loaded in the target.
///
/// NOTE: a library compiled for the test is new to the system, and its first
/// load takes ~250 ms while macOS checks its signature.
fn wait_for_module(session: &mut Session, module: &str) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        session.refresh_modules().expect("read the module map");
        if session
            .symbols()
            .modules()
            .iter()
            .any(|m| &*m.name == module)
        {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{module} did not load within 5 s"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A waiting probe that is removed before its library loads never goes on.
#[test]
fn a_waiting_probe_that_is_removed_never_goes_on() {
    let _guard = serialised();
    let binary = skip_if_unbuildable!(support::build());
    let library = support::build_library().expect("build the library");
    let report = support::scratch_dir().expect("scratch").join("removed.txt");
    let spec = library_spec(&binary, &library, &report, 0);

    let mut session = Session::launch(&spec).expect("launch");
    let Ok(Placement::Waiting(probe)) = session.instrument_when_loaded(&library_probe(&library))
    else {
        panic!("the library is not loaded yet, so the probe waits");
    };
    session.uninstrument(probe).expect("uninstrument");
    assert!(session.waiting().is_empty());
    session.start_capture().expect("start capture");
    session.resume().expect("resume");
    let capture = run_to_exit(&mut session);

    assert!(reported(&report, "library=") > 0, "the library was called");
    assert_eq!(enters(&capture), 0);
    assert!(session.instrumented().is_empty());
}

/// A launch that opens `library` once its calls are done, waits `delay_ms`,
/// then calls into it 1,000 times.
fn library_spec(
    binary: &std::path::Path,
    library: &std::path::Path,
    report: &std::path::Path,
    delay_ms: u32,
) -> LaunchSpec {
    let path = |p: &std::path::Path| p.to_str().expect("a UTF-8 path").to_string();
    LaunchSpec::new(
        &path(binary),
        [
            "--calls".to_string(),
            "10".to_string(),
            "--dlopen".to_string(),
            path(library),
            "--library-calls".to_string(),
            "1000".to_string(),
            "--library-delay".to_string(),
            delay_ms.to_string(),
            "--report".to_string(),
            path(report),
        ],
    )
}

/// `flambe_library_probe` in the library, by module and offset as a saved
/// instrumented set holds it, read from the file on disk.
fn library_probe(library: &std::path::Path) -> FunctionSpec {
    let module = acquisition::Module {
        name: "libflambe-library.dylib".into(),
        path: Some(library.into()),
        // NOTE: at a base of 0, a function's address is its offset.
        base: 0,
        size: 0,
    };
    let functions = read_functions(&module).expect("read the library's symbols");
    let offset = functions
        .entries()
        .iter()
        .find(|f| &*f.name == "flambe_library_probe")
        .expect("flambe_library_probe in the library")
        .address;
    FunctionSpec::ModuleOffset {
        module: module.name,
        offset,
    }
}

fn waiting_probes(session: &Session) -> Vec<ProbeId> {
    session.waiting().into_iter().map(|(p, _)| p).collect()
}

fn enters(capture: &Capture) -> u64 {
    capture
        .events()
        .filter(|e| matches!(e.kind, EventKind::FunctionEnter(_)))
        .count() as u64
}

/// The number after `key` in the report the target wrote.
fn reported(report: &std::path::Path, key: &str) -> u64 {
    let text = std::fs::read_to_string(report).expect("the target's report");
    text.split_whitespace()
        .find_map(|word| word.strip_prefix(key))
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| panic!("no {key} in {text:?}"))
}

/// A launched program gets the extra environment its spec names, on top of
/// the environment it inherits.
#[test]
fn a_launched_target_gets_the_extra_environment() {
    let _guard = serialised();
    let binary = skip_if_unbuildable!(support::build());
    let report = support::scratch_dir().expect("scratch").join("env.txt");
    let path = |p: &std::path::Path| p.to_str().expect("a UTF-8 path").to_string();
    let spec = LaunchSpec::new(
        &path(&binary),
        [
            "--calls".to_string(),
            "1".to_string(),
            "--report-env".to_string(),
            "FLAMBE_TEST_ENV".to_string(),
            "--report".to_string(),
            path(&report),
        ],
    )
    .with_env("FLAMBE_TEST_ENV", "launched");

    let mut session = Session::launch(&spec).expect("launch");
    session.start_capture().expect("start capture");
    session.resume().expect("resume");
    run_to_exit(&mut session);

    assert_eq!(reported_text(&report, "env="), "launched");
}

/// A string no program can be given is refused before anything is spawned.
#[test]
fn a_launch_with_a_nul_is_refused() {
    let spec = LaunchSpec::new("/bin/echo", ["a\0b"]);
    match Session::launch(&spec) {
        Err(acquisition::AcquisitionError::Launch { message, .. }) => {
            assert!(message.contains("NUL"), "{message}");
        }
        Err(other) => panic!("not a launch error: {other}"),
        Ok(_) => panic!("launched a program with a NUL in an argument"),
    }
}

/// A launched program's output goes to pipes Frida holds and Flambé does not
/// read. Writing far more than a pipe holds must not block it: it runs to its
/// exit, and every call is traced.
#[test]
fn a_chatty_launched_target_is_not_blocked_by_its_output() {
    let _guard = serialised();
    let binary = skip_if_unbuildable!(support::build());
    let report = support::scratch_dir().expect("scratch").join("chatty.txt");
    let path = |p: &std::path::Path| p.to_str().expect("a UTF-8 path").to_string();
    let spec = LaunchSpec::new(
        &path(&binary),
        [
            "--calls".to_string(),
            "1000".to_string(),
            // 1 MiB to each of stdout and stderr: sixteen times a pipe's 64 KiB.
            "--chatter".to_string(),
            "1048576".to_string(),
            "--report".to_string(),
            path(&report),
        ],
    );

    let mut session = Session::launch(&spec).expect("launch");
    session
        .instrument(&FunctionSpec::Name("flambe_probe_a".into()))
        .expect("instrument");
    session.start_capture().expect("start capture");
    session.resume().expect("resume");
    let capture = run_to_exit(&mut session);

    assert_eq!(enters(&capture), loops_reported(&report));
}

/// The text after `key` in the report the target wrote.
fn reported_text(report: &std::path::Path, key: &str) -> String {
    let text = std::fs::read_to_string(report).expect("the target's report");
    text.split_whitespace()
        .find_map(|word| word.strip_prefix(key))
        .unwrap_or_else(|| panic!("no {key} in {text:?}"))
        .to_string()
}

/// A launched target can be killed mid-run, and checking it is alive, which
/// asks it nothing, then says it has gone. What it recorded is kept.
#[test]
fn a_killed_launched_target_is_seen_to_be_gone() {
    let _guard = serialised();
    let binary = skip_if_unbuildable!(support::build());
    // About fifty seconds of calls: it is killed long before.
    let spec = LaunchSpec::new(
        binary.to_str().expect("a UTF-8 path"),
        ["--calls", "1000000"],
    );

    let mut session = Session::launch(&spec).expect("launch");
    session
        .instrument(&FunctionSpec::Name("flambe_probe_a".into()))
        .expect("instrument");
    session.start_capture().expect("start capture");
    session.resume().expect("resume");
    std::thread::sleep(Duration::from_millis(200));
    session.alive().expect("still running");

    session.kill().expect("kill");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let gone = loop {
        match session.alive() {
            Err(e) => break e,
            Ok(()) => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "still alive after 5 s"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    };
    assert!(gone.ends_session(), "{gone}");
    let capture = session.freeze_drained();
    assert!(enters(&capture) > 0, "the calls before the kill are kept");
}

/// Only a target Flambé launched is Flambé's to kill.
#[test]
fn an_attached_target_cannot_be_killed() {
    let _guard = serialised();
    let target = skip_if_unbuildable!(Target::launch());
    let mut session = Session::attach(target.pid).expect("attach");
    assert!(session.kill().is_err());
    session.alive().expect("still running");
}

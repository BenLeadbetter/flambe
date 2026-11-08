//! M1 end to end, against a real process on this machine.
//!
//! These are the tests that decide whether the acquisition layer actually
//! works, as opposed to compiling. Each one builds a small target, launches it,
//! attaches to it while it is already running, and checks a claim the design
//! rests on:
//!
//! * the M0 exit criterion still holds when it goes through the `Backend` trait
//!   rather than through a spike script;
//! * samples and instrumentation events really do land on one timeline — same
//!   clock, same thread identity — which is the load-bearing claim of the whole
//!   project and the one thing M0 could not check, since it ran no sampler;
//! * sampled stacks unwind and symbolicate to the real call chain;
//! * the instrumented set can change while the target runs.

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use flambe_aquisition::{
    Capture, EventKind, FunctionSpec, ProbeId, Session, Window, capture::function_stats,
};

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
    assert!(b.calls > 10 && c.calls > 10, "too few calls: {by_name:#?}");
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
fn samples_and_instrumentation_land_on_one_timeline() {
    let _guard = serialised();
    let target = skip_if_unbuildable!(Target::launch());
    let mut session = Session::attach(target.pid).expect("attach");
    session
        .instrument(&FunctionSpec::Name("flambe_probe_c".into()))
        .expect("instrument");

    let capture = record(&mut session, Duration::from_millis(600));

    let mut sample_threads = BTreeSet::new();
    let mut instrumentation_threads = BTreeSet::new();
    let mut sample_times = Vec::new();
    let mut instrumentation_times = Vec::new();
    for event in capture.events() {
        match event.kind {
            EventKind::Sample(_) => {
                sample_threads.insert(event.thread);
                sample_times.push(event.timestamp);
            }
            EventKind::FunctionEnter(_) | EventKind::FunctionExit(_) => {
                instrumentation_threads.insert(event.thread);
                instrumentation_times.push(event.timestamp);
            }
            _ => {}
        }
    }
    assert!(!sample_times.is_empty(), "the sampler produced nothing");
    assert!(
        !instrumentation_times.is_empty(),
        "no instrumentation events"
    );

    // The claim: both kinds of evidence describe the same threads, in the same
    // identity space. If the sampler reported pthread ids and the probe reported
    // Mach ports, these sets would be disjoint and every correlation Flambé ever
    // draws would be wrong.
    let shared: Vec<_> = sample_threads
        .intersection(&instrumentation_threads)
        .collect();
    assert_eq!(
        shared.len(),
        instrumentation_threads.len(),
        "every thread that ran an instrumented function should also have been \
         sampled — samples: {sample_threads:?}, instrumentation: {instrumentation_threads:?}"
    );

    // And the same clock: interleaved, not two disjoint runs of timestamps.
    let (sample_lo, sample_hi) = (
        *sample_times.iter().min().unwrap(),
        *sample_times.iter().max().unwrap(),
    );
    let (probe_lo, probe_hi) = (
        *instrumentation_times.iter().min().unwrap(),
        *instrumentation_times.iter().max().unwrap(),
    );
    let overlap = sample_hi
        .min(probe_hi)
        .saturating_sub(sample_lo.max(probe_lo));
    let span = capture.duration();
    assert!(
        overlap * 2 > span,
        "samples ({sample_lo}..{sample_hi}) and instrumentation \
         ({probe_lo}..{probe_hi}) should cover the same window; \
         overlap {overlap} of {span} ns"
    );

    // Sampling ran at roughly the rate we asked for. Loose on purpose: this is
    // a check that the sampler is running, not a benchmark.
    let per_thread = sample_times.len() as f64 / sample_threads.len().max(1) as f64;
    let seconds = span as f64 / 1e9;
    let rate = per_thread / seconds;
    assert!(
        rate > 300.0,
        "sampled at only {rate:.0} Hz per thread; the default is 1 kHz"
    );
}

#[test]
fn sampled_stacks_unwind_and_symbolicate_to_the_real_call_chain() {
    let _guard = serialised();
    let target = skip_if_unbuildable!(Target::launch());
    // Nothing instrumented: this is the sampler on its own.
    let mut session = Session::attach(target.pid).expect("attach");

    // Host-side resolution first, and checked against the module map rather
    // than merely for being `Some`. The agent has its own symbol lookup that
    // will happily name a frame the host got wrong, so a test that only looked
    // at the final names would pass with the slide arithmetic broken — which is
    // exactly what happened once. `object` reports a Mach-O's relative address
    // base as 0, and taking that literally put every address 4 GiB out.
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

    let capture = record(&mut session, Duration::from_millis(600));

    let mut found_chain = false;
    let mut deepest = 0usize;
    for event in capture.events() {
        let EventKind::Sample(stack) = event.kind else {
            continue;
        };
        let frames: Vec<&str> = capture
            .stack_frames(stack)
            .map(|f| capture.function_name(f))
            .collect();
        deepest = deepest.max(frames.len());

        // Leaf first, so c must appear before b, and b before a.
        let position = |name: &str| frames.iter().position(|f| *f == name);
        if let (Some(c), Some(b), Some(a)) = (
            position("flambe_probe_c"),
            position("flambe_probe_b"),
            position("flambe_probe_a"),
        ) {
            assert!(
                c < b && b < a,
                "the unwind produced the chain in the wrong order: {frames:?}"
            );
            // And it reached all the way out to the program's entry point.
            assert!(
                frames.iter().any(|f| *f == "main" || f.contains("worker")),
                "the unwind stopped before the thread's outermost frame: {frames:?}"
            );
            found_chain = true;
            break;
        }
    }
    assert!(
        found_chain,
        "no sample showed c <- b <- a; deepest stack was {deepest} frames"
    );

    let stats = session.stats();
    assert!(stats.frames > 0);
    // Nothing is instrumented, so no probe trampolines should appear.
    assert_eq!(
        stats.trampoline_frames, 0,
        "trampoline frames with no probes attached"
    );
}

#[test]
fn a_thread_spinning_in_its_leaf_samples_as_running() {
    let _guard = serialised();
    let target = skip_if_unbuildable!(Target::launch());
    let mut session = Session::attach(target.pid).expect("attach");
    let capture = record(&mut session, Duration::from_millis(600));

    // Each sample is followed by the state read alongside it, on the same
    // thread at the same timestamp. Both target threads spin in
    // `flambe_probe_c` and never block there, so a sample whose leaf is `c`
    // was taken from a thread that was on a core.
    //
    // NOTE: the sampler has to suspend a thread to read its registers. Reading
    // the state after that reports every thread as stopped (by us), which is
    // the bug this test exists for.
    let mut states: BTreeMap<String, usize> = BTreeMap::new();
    let mut in_leaf = None;
    for event in capture.events() {
        match event.kind {
            EventKind::Sample(stack) => {
                let leaf = capture.stack_frames(stack).next();
                in_leaf = leaf
                    .filter(|&f| capture.function_name(f) == "flambe_probe_c")
                    .map(|_| (event.timestamp, event.thread));
            }
            EventKind::ThreadSwitch { state } => {
                if in_leaf.take() == Some((event.timestamp, event.thread)) {
                    *states.entry(format!("{state:?}")).or_default() += 1;
                }
            }
            _ => in_leaf = None,
        }
    }

    let total: usize = states.values().sum();
    let running = states.get("Running").copied().unwrap_or(0);
    assert!(
        total >= 50,
        "too few samples landed in the leaf: {states:?}"
    );
    assert!(
        running * 10 >= total * 9,
        "a spinning thread should sample as running: {states:?}"
    );
}

#[test]
fn instrumenting_a_function_puts_a_trampoline_in_stacks_sampled_through_it() {
    let _guard = serialised();
    let target = skip_if_unbuildable!(Target::launch());
    let mut session = Session::attach(target.pid).expect("attach");
    session
        .instrument(&FunctionSpec::Name("flambe_probe_b".into()))
        .expect("instrument");
    let capture = record(&mut session, Duration::from_millis(600));

    // This pins a real interaction between the two acquisition modes rather
    // than papering over it: Gum replaces the return address in an instrumented
    // function's frame with a pointer into its own trampoline, and hides that
    // memory from range enumeration, so the caller's frame is genuinely not
    // recoverable from the stack while the probe is attached. Naming it is the
    // honest treatment; silently dropping it would join two unrelated frames.
    let stats = session.stats();
    assert!(
        stats.trampoline_frames > 0,
        "expected trampoline frames while flambe_probe_b is instrumented"
    );

    let mut saw_trampoline_above_b = false;
    for event in capture.events() {
        let EventKind::Sample(stack) = event.kind else {
            continue;
        };
        let frames: Vec<&str> = capture
            .stack_frames(stack)
            .map(|f| capture.function_name(f))
            .collect();
        if let Some(i) = frames.iter().position(|f| *f == "flambe_probe_b") {
            if frames.get(i + 1) == Some(&"<probe trampoline>") {
                saw_trampoline_above_b = true;
                break;
            }
        }
    }
    assert!(
        saw_trampoline_above_b,
        "the trampoline frame should sit exactly where the instrumented \
         function's caller would be"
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

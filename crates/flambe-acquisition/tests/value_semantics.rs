//! The model-facing types in this crate must behave like values.
//!
//! `flambe-app` is a uniflow store: the model is cloned to be read, compared with
//! `PartialEq` to decide whether a `Reader` fires, and passed between tokio worker
//! threads. Anything from this crate that ends up in it therefore has to be cheap
//! to clone, cheap to compare, and `Send + Sync`. Those are easy properties to
//! break by accident — one `String` field added to [`CaptureMeta`] and every
//! published capture allocates — so they are asserted here rather than trusted.
//!
//! The load-bearing test is [`cloning_a_capture_allocates_nothing`]: it counts
//! real allocations through a wrapping global allocator, so it fails if a `Vec`,
//! a `String` or a `BTreeMap` reappears anywhere inside a [`Capture`].

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use flambe_acquisition as acquisition;

use acquisition::capture::{Tables, ThreadInfo};
use acquisition::{
    Call, CallIndex, CallMatch, CallRow, CallTree, CallTreeNode, Capabilities, Capture, CaptureId,
    CaptureMeta, ClockOffset, CoreId, CostVerdict, DrainReport, Event, EventKind, EventLog,
    FlameChart, FuncId, Function, FunctionSpec, FunctionStats, IngestStats, InstrumentedFunction,
    Interval, Intervals, Nanos, NodeId, Open, ProbeCost, ProbeId, Recorder, ResolvedFrame,
    RunState, SchedulingFidelity, Slot, Span, StackId, Symbol, ThreadCalls, ThreadId,
    ThreadIdSpace, Unclosed, UnclosedReason, Window, intervals,
};

// -- an allocation counter -----------------------------------------------------

// Counts allocations on the calling thread only: `cargo test` runs tests in
// parallel in one process, so a global count would pick up other tests' work.
// `Cell<usize>` with a `const` initialiser needs no allocation and no TLS
// destructor, which is what makes it safe to touch from inside the allocator.
thread_local! {
    static LOCAL_ALLOCS: Cell<usize> = const { Cell::new(0) };
}

/// A backstop for the case where the thread-local is unavailable (TLS teardown).
/// If this moves during a measurement the measurement is void.
static UNCOUNTED: AtomicUsize = AtomicUsize::new(0);

struct Counting;

// SAFETY: every method forwards to the system allocator unchanged, so it keeps
// `System`'s guarantees. Counting touches only atomics and a thread-local
// counter, and never allocates.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note_allocation();
        // SAFETY: forwarded unchanged to the system allocator.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: forwarded unchanged to the system allocator.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note_allocation();
        // SAFETY: forwarded unchanged to the system allocator.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

fn note_allocation() {
    if LOCAL_ALLOCS.try_with(|c| c.set(c.get() + 1)).is_err() {
        UNCOUNTED.fetch_add(1, Ordering::Relaxed);
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Allocations made by `f`, on this thread.
fn allocations(f: impl FnOnce()) -> usize {
    let uncounted_before = UNCOUNTED.load(Ordering::Relaxed);
    let before = LOCAL_ALLOCS.with(Cell::get);
    f();
    let after = LOCAL_ALLOCS.with(Cell::get);
    assert_eq!(
        UNCOUNTED.load(Ordering::Relaxed),
        uncounted_before,
        "an allocation escaped the counter; the measurement is void"
    );
    after - before
}

// -- trait-bound assertions ----------------------------------------------------

/// What the model may hold: cloneable, shareable across tokio workers, and with
/// no borrowed lifetime.
fn assert_model_value<T: Clone + Send + Sync + 'static>() {}

/// What an event-rate type must be: no allocation, no destructor.
fn assert_plain_old_data<T: Copy + Send + Sync + std::fmt::Debug + 'static>() {}

/// Detects `PartialEq` without requiring it: the inherent const wins when `T:
/// PartialEq` holds, and the blanket trait const is used otherwise.
struct Probe<T>(PhantomData<T>);

trait MaybeEq {
    const HAS_PARTIAL_EQ: bool = false;
}

impl<T> MaybeEq for Probe<T> {}

impl<T: PartialEq> Probe<T> {
    const HAS_PARTIAL_EQ: bool = true;
}

macro_rules! has_partial_eq {
    ($t:ty) => {
        Probe::<$t>::HAS_PARTIAL_EQ
    };
}

#[test]
fn everything_the_model_can_hold_is_a_value() {
    assert_model_value::<Capture>();
    assert_model_value::<Arc<Capture>>();
    assert_model_value::<CaptureMeta>();
    assert_model_value::<Tables>();
    assert_model_value::<ThreadInfo>();
    assert_model_value::<Function>();
    assert_model_value::<FunctionSpec>();
    assert_model_value::<InstrumentedFunction>();
    assert_model_value::<ResolvedFrame>();
    assert_model_value::<rpds::VectorSync<FuncId>>();
    // The projections, which the app model holds next to the capture they came
    // from.
    assert_model_value::<Window>();
    assert_model_value::<CallTree>();
    assert_model_value::<CallTreeNode>();
    assert_model_value::<CallMatch>();
    assert_model_value::<Intervals>();
    assert_model_value::<FlameChart>();
    // The call index, which a capture carries.
    assert_model_value::<CallIndex>();
    assert_model_value::<ThreadCalls>();
    assert_model_value::<CallRow>();
}

#[test]
fn everything_on_the_event_path_is_plain_old_data() {
    assert_plain_old_data::<Event>();
    assert_plain_old_data::<EventKind>();
    assert_plain_old_data::<RunState>();
    assert_plain_old_data::<CoreId>();
    assert_plain_old_data::<ThreadId>();
    assert_plain_old_data::<ThreadIdSpace>();
    assert_plain_old_data::<Symbol>();
    assert_plain_old_data::<FuncId>();
    assert_plain_old_data::<StackId>();
    assert_plain_old_data::<CaptureId>();
    assert_plain_old_data::<ProbeId>();
    assert_plain_old_data::<Nanos>();
    assert_plain_old_data::<ClockOffset>();
    assert_plain_old_data::<ProbeCost>();
    assert_plain_old_data::<CostVerdict>();
    assert_plain_old_data::<Capabilities>();
    assert_plain_old_data::<SchedulingFidelity>();
    assert_plain_old_data::<DrainReport>();
    assert_plain_old_data::<FunctionStats>();
    assert_plain_old_data::<IngestStats>();
    assert_plain_old_data::<Call>();
    assert_plain_old_data::<Unclosed>();
    assert_plain_old_data::<UnclosedReason>();
    assert_plain_old_data::<NodeId>();
    assert_plain_old_data::<Interval>();
    assert_plain_old_data::<Open>();
    assert_plain_old_data::<Span>();
    assert_plain_old_data::<Slot>();
}

#[test]
fn a_capture_compares_by_identity_and_its_contents_cannot_be_compared_at_all() {
    // uniflow dedupes `Reader` updates with `PartialEq`. `Capture` has one, and
    // it is `(id, generation)`. The types holding the event arrays deliberately
    // have none, so nobody can write the deep comparison by accident.
    const { assert!(has_partial_eq!(Capture)) };
    const {
        assert!(
            !has_partial_eq!(EventLog),
            "EventLog must not be comparable: a derived PartialEq here would turn \
             every UI tick into a scan of millions of rows"
        )
    };
    const {
        assert!(
            !has_partial_eq!(Tables),
            "Tables must not be comparable: comparing interners is never what a \
             caller meant"
        )
    };
    // A `CallTree` is watched by a `Reader` too, and for the same reason its
    // comparison is provenance and not contents — but unlike `Capture` it is
    // rebuilt rather than snapshotted, so it must still *have* one.
    const { assert!(has_partial_eq!(CallTree)) };
    // So are a capture's intervals, which the timeline holds as props.
    const { assert!(has_partial_eq!(Intervals)) };
    // A capture's call index holds every call, and is compared through the
    // capture.
    const {
        assert!(
            !has_partial_eq!(CallIndex),
            "CallIndex must not be comparable: it holds every call"
        )
    };
}

#[test]
fn a_call_tree_compares_by_provenance_rather_than_by_walking_its_nodes() {
    // The cheap way to be sure the comparison is not structural: build a tree
    // whose nodes are expensive to compare, and check that two trees from
    // different snapshots differ even though their contents are identical.
    let mut recorder = Recorder::new(meta());
    let stack = {
        let tables = recorder.tables_mut();
        let module = tables.strings.intern("target");
        let name = tables.strings.intern("hot");
        let func = tables.functions.intern(Function {
            name,
            raw_name: None,
            module,
            address: Some(0x1_0000_0000),
            module_offset: Some(0),
        });
        tables.stacks.intern_leaf_first(&[func]).unwrap()
    };
    recorder.push(Event {
        timestamp: 1_000,
        thread: ThreadId(1),
        cpu: None,
        kind: EventKind::Sample(stack),
    });

    let first = recorder.snapshot();
    let second = recorder.snapshot();
    let window = Window::all();
    let a = CallTree::build(&first, &window);
    let b = CallTree::build(&second, &window);

    assert_eq!(a.len(), b.len());
    assert_eq!(a.total_samples(), b.total_samples());
    assert_ne!(
        a, b,
        "identical contents from different snapshots must still compare unequal"
    );
    assert_eq!(a, CallTree::build(&first, &window));
}

// -- the allocation test -------------------------------------------------------

fn meta() -> CaptureMeta {
    CaptureMeta {
        pid: 4321,
        backend: Arc::from("test"),
        started_at: 1_000,
        frozen_at: None,
        wall_clock_unix_nanos: None,
        probe_cost: ProbeCost::UNKNOWN,
        instrumented: rpds::VectorSync::new_sync(),
    }
}

/// A capture with several sealed chunks, several threads and a populated set of
/// interning tables — i.e. one where every collection inside it is non-trivial.
fn populated_capture() -> Arc<Capture> {
    let mut recorder = Recorder::new(meta());
    let mut funcs = Vec::new();
    for i in 0..64u64 {
        let tables = recorder.tables_mut();
        let module = tables.strings.intern("target");
        let name = tables.strings.intern(&format!("fn_{i}"));
        funcs.push(tables.functions.intern(Function {
            name,
            raw_name: None,
            module,
            address: Some(0x1_0000_0000 + i * 0x40),
            module_offset: Some(i * 0x40),
        }));
    }
    recorder.set_instrumented(funcs.iter().copied());
    for thread in 0..4u32 {
        recorder.see_thread(ThreadId(259 + thread), 1_000, Some("worker"), false);
    }
    // Enough events to seal several chunks, so `chunks` is not a one-element
    // vector that a `Vec` would get away with. They are entries, so the call
    // index has open calls on every thread too.
    for i in 0..200_000u64 {
        recorder.push(Event {
            timestamp: 2_000 + i,
            thread: ThreadId(259 + (i % 4) as u32),
            cpu: None,
            kind: EventKind::FunctionEnter(funcs[(i % 64) as usize]),
        });
    }
    recorder.freeze(1_000_000)
}

#[test]
fn cloning_a_capture_allocates_nothing() {
    let capture = populated_capture();
    assert!(capture.len() > 3 * 64 * 1024, "several sealed chunks");
    assert_eq!(capture.threads().count(), 4);

    // Warm anything lazy, then measure the clone on its own.
    let warmup = (*capture).clone();
    drop(warmup);

    let mut clone = None;
    let allocations = allocations(|| clone = Some((*capture).clone()));
    let clone = clone.unwrap();

    assert_eq!(
        allocations, 0,
        "cloning a Capture must be pointer copies only — a Vec, String or \
         BTreeMap has been added to it, or to something it holds"
    );
    assert_eq!(clone, *capture, "and the clone is the same value");
    assert_eq!(clone.len(), capture.len());
}

#[test]
fn cloning_a_captures_intervals_allocates_nothing() {
    // The timeline holds these as props, cloned on every read.
    let found = intervals(&populated_capture(), &Window::all().between(0, 1_000_000));
    let warmup = found.clone();
    drop(warmup);

    let mut clone = None;
    let allocations = allocations(|| clone = Some(found.clone()));
    assert_eq!(
        allocations, 0,
        "cloning Intervals must be pointer copies only"
    );
    assert_eq!(clone.unwrap(), found);
}

#[test]
fn publishing_a_capture_does_not_copy_the_tables_it_shares() {
    let mut recorder = Recorder::new(meta());
    let module = recorder.tables_mut().strings.intern("target");
    let intern = |recorder: &mut Recorder, name: &str, offset: u64| {
        let tables = recorder.tables_mut();
        let n = tables.strings.intern(name);
        tables.functions.intern(Function {
            name: n,
            raw_name: None,
            module,
            address: Some(0x1_0000_0000 + offset),
            module_offset: Some(offset),
        })
    };
    for i in 0..1_000u64 {
        intern(&mut recorder, &format!("fn_{i}"), i * 0x40);
    }

    let first = recorder.snapshot();
    // Interning after a snapshot is the copy-on-write case. With persistent
    // tables it touches the path to the new entry and shares the rest, so the
    // already-published capture is untouched — that is the property the model
    // depends on, and it is what makes a `HashMap` here wrong.
    intern(&mut recorder, "added_later", 0x9_9999);
    let second = recorder.snapshot();

    assert_eq!(first.tables().functions.len(), 1_000);
    assert_eq!(second.tables().functions.len(), 1_001);
    assert_eq!(first.function_name(FuncId(0)), "fn_0");
    assert_eq!(second.function_name(FuncId(1_000)), "added_later");
    assert!(
        first.function(FuncId(1_000)).is_none(),
        "a published capture is immutable"
    );
}

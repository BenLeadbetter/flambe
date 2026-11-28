//! The model is a value: cloning it allocates nothing, and comparing it never
//! looks at events.
//!
//! The same counting allocator as `flambe-acquisition/tests/value_semantics.rs`,
//! one level up. If a `String` or a `Vec` lands in [`Model`], this fails.

mod support;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

use flambe_acquisition as acquisition;
use flambe_app as app;

use app::{Action, Model, Notice, reduce};

// Counts allocations on the calling thread only, since tests run in parallel.
thread_local! {
    static LOCAL_ALLOCS: Cell<usize> = const { Cell::new(0) };
}

/// A backstop for the case where the thread-local is unavailable (TLS teardown).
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

fn assert_store_value<T: uniflow::Value>() {}

#[test]
fn the_model_is_a_uniflow_value() {
    assert_store_value::<Model>();
}

/// A model with every field populated, so no field escapes the measurement.
fn full_model() -> Model {
    let (session, snapshot) = support::recording();
    let (model, _) = reduce(Model::default(), Action::Attach(session.pid()));
    let (model, _) = reduce(model, Action::Attached(support::target(&session)));
    let (model, _) = reduce(model, Action::ToggleRecording);
    let (model, _) = reduce(model, Action::RecordingStarted(snapshot.id()));
    let (mut model, _) = reduce(model, Action::CaptureAdvanced(snapshot));
    let inner = std::sync::Arc::make_mut(&mut model);
    inner.selected = Some(acquisition::CallRef {
        thread: acquisition::ThreadId(259),
        depth: 1,
        index: 2,
    });
    inner.focus = app::Pane::Timeline;
    inner.notice = Some(Notice::warning("a notice"));
    assert!(model.target.is_some());
    assert!(model.capture.is_some());
    model
}

#[test]
fn cloning_the_model_allocates_nothing() {
    let model = full_model();
    let mut copy = None;
    let n = allocations(|| copy = Some(model.clone()));
    assert_eq!(n, 0, "cloning a Model allocated {n} times");
    assert_eq!(copy.as_ref(), Some(&model));
}

#[test]
fn comparing_the_model_allocates_nothing() {
    let model = full_model();
    let copy = model.clone();
    let mut equal = false;
    let n = allocations(|| equal = model == copy);
    assert!(equal);
    assert_eq!(n, 0, "comparing two Models allocated {n} times");
}

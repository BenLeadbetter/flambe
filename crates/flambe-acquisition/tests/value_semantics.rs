//! The model-facing types acquisition still owns must behave like values.
//!
//! The capture model and its allocation test live in `flambe-core`'s
//! `tests/value_semantics.rs`. What is asserted here is the rest: the types a
//! backend reports and the projections built in this crate, which the model may
//! also come to hold.

use std::sync::Arc;

use flambe_acquisition as acquisition;
use flambe_core as core;

use acquisition::{
    CallTree, CallTreeNode, ClockOffset, DrainReport, FunctionSpec, IngestStats,
    InstrumentedFunction, NodeId, ResolvedFrame,
};
use core::{CaptureMeta, Event, EventKind, Function, ProbeCost, Recorder, ThreadId, Window};

/// What the model may hold: cloneable, shareable across tokio workers, and with
/// no borrowed lifetime.
fn assert_model_value<T: Clone + Send + Sync + 'static>() {}

/// What an event-rate type must be: no allocation, no destructor.
fn assert_plain_old_data<T: Copy + Send + Sync + std::fmt::Debug + 'static>() {}

/// Compiles only for a type with a `PartialEq`.
fn assert_comparable<T: PartialEq>() {}

#[test]
fn everything_the_model_can_hold_is_a_value() {
    assert_model_value::<FunctionSpec>();
    assert_model_value::<InstrumentedFunction>();
    assert_model_value::<ResolvedFrame>();
    assert_model_value::<CallTree>();
    assert_model_value::<CallTreeNode>();
}

#[test]
fn everything_on_the_event_path_is_plain_old_data() {
    assert_plain_old_data::<ClockOffset>();
    assert_plain_old_data::<DrainReport>();
    assert_plain_old_data::<IngestStats>();
    assert_plain_old_data::<NodeId>();
}

#[test]
fn a_call_tree_compares_by_provenance_rather_than_by_walking_its_nodes() {
    // A `CallTree` is watched by a `Reader` too, and for the same reason as a
    // capture its comparison is provenance and not contents. Unlike `Capture`
    // it is rebuilt rather than snapshotted, so it must still *have* one.
    assert_comparable::<CallTree>();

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

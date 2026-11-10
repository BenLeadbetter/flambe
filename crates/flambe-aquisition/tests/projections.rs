//! Projections over a capture: windows, call matching, the call tree.
//!
//! Every input here is scripted, so every expected figure is arithmetic rather
//! than something that looked about right. That is the point: a call tree is
//! easy to make *plausible* and hard to check by eye, so the cases that matter
//! are the ones where a wrong implementation still produces a believable
//! picture — two threads merged that should be separate, a percentage taken
//! against the wrong denominator, a sample counted at every frame instead of
//! the innermost one.

use flambe_aquisition::backend::FunctionSpec;
use flambe_aquisition::{
    CallTree, CallTreeNode, Capture, Lanes, NodeId, RenderOptions, RunState, Session, ThreadId,
    Window, calls, function_stats, render,
};

mod support;

use support::fake_backend::{BASE, Scripted, session_with};

/// `main` at the root, one middle frame, two leaves — the smallest tree with a
/// shared prefix and a branch.
fn sampled(thread: u32, timestamp: u64, leaf: u64) -> Scripted {
    Scripted::Sample {
        thread,
        timestamp,
        frames: vec![BASE + leaf, BASE + 0x40, BASE + 0x60],
    }
}

fn frozen(script: Vec<Scripted>) -> (Session, std::sync::Arc<Capture>) {
    let mut session = session_with(script, 0);
    session.start_capture().expect("start");
    let capture = session.freeze().expect("freeze");
    (session, capture)
}

/// The id of the node for the function at `offset` in the fake module.
fn node_at(tree: &CallTree, capture: &Capture, offset: u64) -> NodeId {
    let want = name_of(offset);
    tree.depth_first()
        .into_iter()
        .find(|&id| {
            tree.node(id)
                .is_some_and(|n| capture.function_name(n.func) == want)
        })
        .unwrap_or_else(|| panic!("no node named {want}"))
}

fn node_at_ref<'a>(tree: &'a CallTree, capture: &Capture, offset: u64) -> &'a CallTreeNode {
    tree.node(node_at(tree, capture, offset)).expect("node")
}

/// The fake module has no file on disk, so frames resolve to module+offset —
/// which is exactly what a dyld-shared-cache frame does on a real target.
fn name_of(offset: u64) -> String {
    format!("fake+{offset:#x}")
}

#[test]
fn a_sample_counts_once_at_its_leaf_and_once_through_every_caller() {
    let (_s, capture) = frozen(vec![
        sampled(259, 1_000, 0x20),
        sampled(259, 2_000, 0x20),
        sampled(259, 3_000, 0x30),
    ]);
    let tree = CallTree::build(&capture, &Window::all());

    let root = node_at_ref(&tree, &capture, 0x60);
    let middle = node_at_ref(&tree, &capture, 0x40);
    let hot = node_at_ref(&tree, &capture, 0x20);
    let cold = node_at_ref(&tree, &capture, 0x30);

    assert_eq!(tree.total_samples(), 3);
    // Every sample passed through the root, but the thread was never *in* it.
    assert_eq!(root.total_samples, 3);
    assert_eq!(
        root.self_samples, 0,
        "a caller is not where the time is spent"
    );
    assert_eq!(middle.total_samples, 3);
    assert_eq!(middle.self_samples, 0);
    assert_eq!((hot.total_samples, hot.self_samples), (2, 2));
    assert_eq!((cold.total_samples, cold.self_samples), (1, 1));

    assert_eq!(root.depth, 0);
    assert_eq!(hot.depth, 2);
    assert_eq!(tree.len(), 4, "the shared prefix is one node, not two");
}

#[test]
fn a_fraction_is_taken_against_the_whole_tree() {
    let (_s, capture) = frozen(vec![
        sampled(259, 1_000, 0x20),
        sampled(259, 2_000, 0x20),
        sampled(259, 3_000, 0x30),
    ]);
    let tree = CallTree::build(&capture, &Window::all());

    let ids: Vec<_> = tree.depth_first();
    let fractions: Vec<String> = ids
        .iter()
        .map(|&id| format!("{:.1}", tree.fraction(id) * 100.0))
        .collect();
    // Depth-first with the heaviest child first: root, middle, hot leaf, cold leaf.
    assert_eq!(fractions, vec!["100.0", "100.0", "66.7", "33.3"]);
}

#[test]
fn merging_two_threads_is_not_the_same_as_looking_at_each() {
    let (_s, capture) = frozen(vec![
        sampled(259, 1_000, 0x20),
        sampled(259, 2_000, 0x20),
        sampled(7171, 2_500, 0x30),
    ]);

    let merged = CallTree::build(&capture, &Window::all());
    assert_eq!(merged.total_samples(), 3);
    assert_eq!(merged.thread(), None);
    assert_eq!(merged.len(), 4, "both threads share the prefix nodes");

    let per_thread = CallTree::per_thread(&capture, &Window::all());
    assert_eq!(per_thread.size(), 2);
    let main = &per_thread[&ThreadId(259)];
    let worker = &per_thread[&ThreadId(7171)];
    assert_eq!(main.total_samples(), 2);
    assert_eq!(worker.total_samples(), 1);
    assert_eq!(main.thread(), Some(ThreadId(259)));

    // The worker never touched 0x20, and its own tree must not show it.
    assert_eq!(main.len(), 3);
    assert_eq!(worker.len(), 3);
    // Each thread's own leaf is all of its time, which the merged tree splits.
    let worker_leaf = node_at(worker, &capture, 0x30);
    assert_eq!(worker.fraction(worker_leaf), 1.0);
}

#[test]
fn a_window_narrows_the_tree_to_the_samples_inside_it() {
    let (_s, capture) = frozen(vec![
        sampled(259, 1_000, 0x20),
        sampled(259, 50_000, 0x30),
        sampled(259, 90_000, 0x30),
    ]);

    let all = CallTree::build(&capture, &Window::all());
    assert_eq!(all.total_samples(), 3);

    let early = CallTree::build(&capture, &Window::all().between(0, 10_000));
    assert_eq!(early.total_samples(), 1);
    assert_eq!(early.len(), 3, "only the path the one sample took");

    let late = CallTree::build(&capture, &Window::all().between(40_000, 100_000));
    assert_eq!(late.total_samples(), 2);
    let leaf = node_at_ref(&late, &capture, 0x30);
    assert_eq!(leaf.self_samples, 2);
}

#[test]
fn the_profilers_own_threads_are_off_by_default_and_available_on_request() {
    let (_s, capture) = frozen(vec![
        sampled(259, 1_000, 0x20),
        Scripted::AgentSample {
            thread: 999,
            timestamp: 1_500,
            frames: vec![BASE + 0x80, BASE + 0x60],
        },
    ]);

    let default = CallTree::build(&capture, &Window::all());
    assert_eq!(
        default.total_samples(),
        1,
        "the user asked to profile their program, not ours"
    );

    let with_agent = CallTree::build(&capture, &Window::all().with_agent_threads());
    assert_eq!(
        with_agent.total_samples(),
        2,
        "but the profiler's own overhead must be showable"
    );

    // And the thread is recorded either way — flagged, not dropped at the source.
    assert_eq!(capture.threads().count(), 2);
    assert!(capture.thread(ThreadId(999)).unwrap().is_agent);
}

#[test]
fn only_an_instrumented_function_carries_exact_evidence() {
    let mut session = session_with(
        vec![
            sampled(259, 1_000, 0x20),
            Scripted::Enter(0, 259, 1_100),
            Scripted::Exit(0, 259, 1_300),
        ],
        0,
    );
    // The probe lands on 0x20, the leaf the sampler also saw.
    session
        .instrument(&FunctionSpec::Address(BASE + 0x20))
        .expect("instrument");
    session.start_capture().expect("start");
    let capture = session.freeze().expect("freeze");

    let tree = CallTree::build(&capture, &Window::all());
    let instrumented = node_at_ref(&tree, &capture, 0x20);
    let not = node_at_ref(&tree, &capture, 0x40);

    let exact = instrumented
        .exact
        .expect("the instrumented node has measurements");
    assert_eq!(exact.calls, 1);
    assert_eq!(exact.total, 200);
    assert_eq!(
        not.exact, None,
        "no evidence is not the same as measuring zero"
    );

    // And the sampled and exact halves agree about which function this is.
    let stats = function_stats(&capture, &Window::all());
    assert_eq!(stats[&instrumented.func].calls, 1);
    assert_eq!(calls(&capture, &Window::all()).calls.len(), 1);
}

#[test]
fn a_per_thread_tree_carries_that_threads_calls_and_not_the_programs() {
    let mut session = session_with(
        vec![
            sampled(1, 1_000, 0x20),
            sampled(2, 1_100, 0x20),
            // One call on thread 1, two on thread 2.
            Scripted::Enter(0, 1, 1_000),
            Scripted::Exit(0, 1, 1_100),
            Scripted::Enter(0, 2, 1_200),
            Scripted::Exit(0, 2, 1_300),
            Scripted::Enter(0, 2, 1_400),
            Scripted::Exit(0, 2, 1_500),
        ],
        0,
    );
    session
        .instrument(&FunctionSpec::Address(BASE + 0x20))
        .expect("instrument");
    session.start_capture().expect("start");
    let capture = session.freeze().expect("freeze");

    let merged = node_at_ref(&CallTree::build(&capture, &Window::all()), &capture, 0x20)
        .exact
        .expect("instrumented");
    assert_eq!(merged.calls, 3, "the merged tree counts the whole program");

    let per_thread = CallTree::per_thread(&capture, &Window::all());
    let one = node_at_ref(&per_thread[&ThreadId(1)], &capture, 0x20)
        .exact
        .expect("instrumented");
    let two = node_at_ref(&per_thread[&ThreadId(2)], &capture, 0x20)
        .exact
        .expect("instrumented");
    assert_eq!(one.calls, 1);
    assert_eq!(
        two.calls, 2,
        "otherwise one thread's total is shown on another thread's node"
    );
}

#[test]
fn a_tree_compares_by_what_it_was_built_from_not_by_its_contents() {
    let mut session = session_with(vec![sampled(259, 1_000, 0x20)], 0);
    session.start_capture().expect("start");
    let first = session.poll().expect("poll");

    let window = Window::all();
    let a = CallTree::build(&first, &window);
    let b = CallTree::build(&first, &window);
    assert_eq!(a, b, "same snapshot, same window, same tree");

    let narrowed = CallTree::build(&first, &Window::all().between(0, 500));
    assert_ne!(a, narrowed, "a different window is a different projection");

    let second = session.poll().expect("poll");
    let later = CallTree::build(&second, &window);
    assert_ne!(
        a, later,
        "a new capture generation is a new tree, even with identical contents"
    );
}

#[test]
fn the_rendered_tree_is_readable_and_deterministic() {
    let (_s, capture) = frozen(vec![
        sampled(259, 1_000, 0x20),
        sampled(259, 2_000, 0x20),
        sampled(259, 3_000, 0x30),
    ]);
    let tree = CallTree::build(&capture, &Window::all());
    let text = render(&tree, &capture, &RenderOptions::default());

    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 4);
    assert!(lines[0].starts_with("> fake+0x60()"), "{:?}", lines[0]);
    assert!(lines[1].starts_with("  > fake+0x40()"), "{:?}", lines[1]);
    // The heavier branch is listed first, so the expensive path reads top-down.
    assert!(lines[2].contains("fake+0x20()") && lines[2].contains("66.7%"));
    assert!(lines[3].contains("fake+0x30()") && lines[3].contains("33.3%"));
    assert_eq!(
        text,
        render(&tree, &capture, &RenderOptions::default()),
        "rendering is a pure function of the tree"
    );
}

#[test]
fn rendering_can_be_cut_off_by_depth_and_by_weight() {
    let (_s, capture) = frozen(vec![
        sampled(259, 1_000, 0x20),
        sampled(259, 2_000, 0x20),
        sampled(259, 3_000, 0x30),
    ]);
    let tree = CallTree::build(&capture, &Window::all());

    let shallow = render(
        &tree,
        &capture,
        &RenderOptions {
            max_depth: Some(1),
            ..RenderOptions::default()
        },
    );
    assert_eq!(shallow.lines().count(), 2);

    let heavy = render(
        &tree,
        &capture,
        &RenderOptions {
            min_fraction: 0.5,
            ..RenderOptions::default()
        },
    );
    assert!(!heavy.contains("fake+0x30()"), "{heavy}");
    assert!(heavy.contains("fake+0x20()"));
}

#[test]
fn an_empty_capture_renders_as_nothing_rather_than_panicking() {
    let (_s, capture) = frozen(vec![]);
    let tree = CallTree::build(&capture, &Window::all());
    assert!(tree.is_empty());
    assert_eq!(tree.total_samples(), 0);
    assert_eq!(
        render(&tree, &capture, &RenderOptions::default()),
        "(no samples)\n"
    );
}

fn sampled_in(thread: u32, timestamp: u64, state: RunState) -> Scripted {
    Scripted::SampleIn {
        thread,
        timestamp,
        frames: vec![BASE + 0x20],
        state,
    }
}

/// The run states in each column of `thread`'s lane, as `(running, waiting)`.
fn lane_counts(lanes: &Lanes, thread: u32) -> Vec<(u32, u32)> {
    lanes
        .lanes()
        .find(|l| l.thread == ThreadId(thread))
        .expect("lane")
        .buckets
        .iter()
        .map(|b| (b.count(RunState::Running), b.count(RunState::Waiting)))
        .collect()
}

#[test]
fn a_lane_counts_each_sampled_state_in_the_column_it_fell_in() {
    // 0..=999 across 10 columns: column c covers [100c, 100c + 99].
    let (_s, capture) = frozen(vec![
        sampled_in(259, 0, RunState::Running),
        sampled_in(259, 50, RunState::Running),
        sampled_in(259, 99, RunState::Waiting),
        sampled_in(259, 100, RunState::Waiting),
        sampled_in(259, 999, RunState::Running),
        sampled_in(515, 450, RunState::Waiting),
    ]);
    let lanes = Lanes::build(&capture, &Window::all(), 10).expect("lanes");

    assert_eq!(lanes.len(), 2);
    assert_eq!(
        lane_counts(&lanes, 259),
        [
            (2, 1),
            (0, 1),
            (0, 0),
            (0, 0),
            (0, 0),
            (0, 0),
            (0, 0),
            (0, 0),
            (0, 0),
            (1, 0),
        ]
    );
    // A thread that was only seen once is one observation, not a filled lane:
    // the columns either side of it are no evidence, not "waiting".
    let other = lane_counts(&lanes, 515);
    assert_eq!(other[4], (0, 1));
    assert_eq!(other.iter().filter(|c| **c != (0, 0)).count(), 1);
}

#[test]
fn lanes_cover_the_window_and_leave_out_the_agent() {
    let (_s, capture) = frozen(vec![
        sampled_in(259, 0, RunState::Running),
        sampled_in(259, 500, RunState::Running),
        sampled_in(259, 999, RunState::Running),
        Scripted::AgentSample {
            thread: 777,
            timestamp: 500,
            frames: vec![BASE + 0x20],
        },
    ]);

    let all = Lanes::build(&capture, &Window::all(), 10).expect("lanes");
    assert_eq!(all.len(), 1, "the agent's thread is not the user's program");

    // A window over the middle: its range becomes the scale, and the samples
    // outside it are not counted at the clamped ends.
    let middle = Lanes::build(&capture, &Window::all().between(400, 599), 2).expect("lanes");
    assert_eq!(middle.scale().range(), (400, 599));
    assert_eq!(lane_counts(&middle, 259), [(0, 0), (1, 0)]);
}

#[test]
fn an_empty_capture_has_no_lanes() {
    let (_s, capture) = frozen(vec![]);
    assert!(Lanes::build(&capture, &Window::all(), 10).is_none());
}

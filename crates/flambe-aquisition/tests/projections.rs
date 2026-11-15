//! Projections over a capture: windows, call matching, the call tree, the
//! lanes and the flame chart.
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
    CallTree, CallTreeNode, Capture, FlameChart, Lanes, NodeId, Open, RenderOptions, RunState,
    Session, Span, ThreadId, TimeScale, Window, calls, function_stats, intervals, render,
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

// ── The flame chart ──────────────────────────────────────────────────────────

/// A session with `functions` instrumented, in probe order, over `script`.
fn instrumented(functions: &[u64], script: Vec<Scripted>) -> std::sync::Arc<Capture> {
    let mut session = session_with(script, 0);
    for &offset in functions {
        session
            .instrument(&FunctionSpec::Address(BASE + offset))
            .expect("instrument");
    }
    session.start_capture().expect("start");
    session.freeze().expect("freeze")
}

/// The chart from the call index, checked against the one laid out from every
/// interval.
fn chart(capture: &Capture, columns: u16) -> FlameChart {
    let scale = TimeScale::new(capture.span().expect("span"), columns).expect("scale");
    let chart = FlameChart::build(capture, &Window::all(), scale);
    let reference = FlameChart::from_intervals(&intervals(capture, &Window::all()), scale);
    assert_eq!(chart, reference);
    chart
}

fn row(chart: &FlameChart, band: usize, depth: usize) -> Vec<Span> {
    let band = chart.bands().nth(band).expect("band");
    band.rows
        .get(depth)
        .expect("row")
        .spans
        .iter()
        .copied()
        .collect()
}

#[test]
fn a_band_per_thread_with_calls_in_the_lanes_order() {
    let capture = instrumented(
        &[0x20],
        vec![
            sampled_in(259, 0, RunState::Running),
            sampled_in(260, 0, RunState::Running),
            sampled_in(261, 0, RunState::Running),
            Scripted::Enter(0, 261, 100),
            Scripted::Exit(0, 261, 600),
            Scripted::Enter(0, 259, 200),
            Scripted::Exit(0, 259, 700),
            sampled_in(259, 999, RunState::Running),
        ],
    );
    let chart = chart(&capture, 10);
    let lanes = Lanes::build(&capture, &Window::all(), 10).expect("lanes");
    let lane_order: Vec<ThreadId> = lanes.lanes().map(|l| l.thread).collect();
    let band_order: Vec<ThreadId> = chart.bands().map(|b| b.thread).collect();

    assert_eq!(
        band_order,
        [ThreadId(259), ThreadId(261)],
        "thread 260 made no calls, so it has no band"
    );
    assert!(
        lane_order
            .iter()
            .filter(|t| band_order.contains(t))
            .eq(band_order.iter()),
        "the bands keep the lanes' order: {lane_order:?}"
    );
}

#[test]
fn nesting_is_rows_and_a_cut_call_is_open_where_it_was_cut() {
    // 0x20 is open when the capture starts and 0x40 runs inside it; 0x60 is
    // still running when it freezes.
    let capture = instrumented(
        &[0x20, 0x40, 0x60],
        vec![
            sampled_in(259, 0, RunState::Running),
            Scripted::Enter(1, 259, 100),
            Scripted::Exit(1, 259, 300),
            Scripted::Exit(0, 259, 400),
            Scripted::Enter(2, 259, 800),
            sampled_in(259, 999, RunState::Running),
        ],
    );
    let chart = chart(&capture, 10);
    let [outer, inner, last] = [0x20, 0x40, 0x60].map(|o| {
        capture
            .tables()
            .functions
            .iter()
            .find(|(_, f)| f.address == Some(BASE + o))
            .map(|(id, _)| id)
            .expect("function")
    });

    assert_eq!(
        row(&chart, 0, 0),
        [
            Span::Call {
                func: outer,
                from: 0,
                to: 4,
                open: Open {
                    left: true,
                    right: false
                },
                clipped: Open::default(),
            },
            Span::Call {
                func: last,
                from: 8,
                to: 9,
                open: Open {
                    left: false,
                    right: true
                },
                clipped: Open::default(),
            },
        ]
    );
    assert_eq!(
        row(&chart, 0, 1),
        [Span::Call {
            func: inner,
            from: 1,
            to: 3,
            open: Open::default(),
            clipped: Open::default(),
        }]
    );

    // A view of 200..=349 in three columns cuts the inner call's start and the
    // outer call's end. The outer one stays open on the left, where the
    // capture cut it, and is clipped only on the right, where the view did.
    let view = TimeScale::new((200, 349), 3).expect("scale");
    let zoomed = FlameChart::build(&capture, &Window::all(), view);
    assert_eq!(
        zoomed,
        FlameChart::from_intervals(&intervals(&capture, &Window::all()), view)
    );
    let ends = |depth| match row(&zoomed, 0, depth)[0] {
        Span::Call { open, clipped, .. } => (open, clipped),
        other => panic!("{other:?}"),
    };
    let (left, right) = (
        Open {
            left: true,
            right: false,
        },
        Open {
            left: false,
            right: true,
        },
    );
    assert_eq!(ends(0), (left, right), "outer: open left, clipped right");
    assert_eq!(ends(1), (Open::default(), left), "inner: clipped left");
}

#[test]
fn calls_inside_one_column_merge_into_runs_of_adjacent_columns() {
    // Ten columns of 100 ns. Short calls in columns 1, 2 and 4 (twice): two
    // runs, since column 3 holds none.
    let capture = instrumented(
        &[0x20],
        vec![
            sampled_in(259, 0, RunState::Running),
            Scripted::Enter(0, 259, 110),
            Scripted::Exit(0, 259, 120),
            Scripted::Enter(0, 259, 210),
            Scripted::Exit(0, 259, 220),
            Scripted::Enter(0, 259, 410),
            Scripted::Exit(0, 259, 420),
            Scripted::Enter(0, 259, 450),
            Scripted::Exit(0, 259, 460),
            sampled_in(259, 999, RunState::Running),
        ],
    );
    assert_eq!(
        row(&chart(&capture, 10), 0, 0),
        [
            Span::Dense {
                from: 1,
                to: 2,
                calls: 2
            },
            Span::Dense {
                from: 4,
                to: 4,
                calls: 2
            },
        ]
    );
}

#[test]
fn a_call_is_bucketed_with_the_lanes_scale() {
    // At 7 columns over 0..=999 the boundaries are not round numbers; a call
    // from the first instant of column 2 to the last of column 4 must land in
    // exactly those columns.
    let scale = TimeScale::new((0, 999), 7).expect("scale");
    let (start, end) = (scale.start_of(2), scale.end_of(4));
    let capture = instrumented(
        &[0x20],
        vec![
            sampled_in(259, 0, RunState::Running),
            Scripted::Enter(0, 259, start),
            Scripted::Exit(0, 259, end),
            sampled_in(259, 999, RunState::Running),
        ],
    );
    assert!(matches!(
        row(&chart(&capture, 7), 0, 0)[..],
        [Span::Call { from: 2, to: 4, .. }]
    ));
}

#[test]
fn a_call_shorter_than_two_columns_is_dense_across_the_columns_it_touched() {
    // Ten columns of 100 ns. 180–260 is under a column but crosses into the
    // next; 400–550 is one and a half columns, which is still too narrow for a
    // name and its brackets.
    let capture = instrumented(
        &[0x20],
        vec![
            sampled_in(259, 0, RunState::Running),
            Scripted::Enter(0, 259, 180),
            Scripted::Exit(0, 259, 260),
            Scripted::Enter(0, 259, 400),
            Scripted::Exit(0, 259, 550),
            sampled_in(259, 999, RunState::Running),
        ],
    );
    assert_eq!(
        row(&chart(&capture, 10), 0, 0),
        [
            Span::Dense {
                from: 1,
                to: 2,
                calls: 1
            },
            Span::Dense {
                from: 4,
                to: 5,
                calls: 1
            },
        ]
    );
}

#[test]
fn back_to_back_calls_never_share_a_column() {
    // 100–350 returns in column 3, and 380–700 is entered in it.
    let capture = instrumented(
        &[0x20],
        vec![
            sampled_in(259, 0, RunState::Running),
            Scripted::Enter(0, 259, 100),
            Scripted::Exit(0, 259, 350),
            Scripted::Enter(0, 259, 380),
            Scripted::Exit(0, 259, 700),
            sampled_in(259, 999, RunState::Running),
        ],
    );
    let columns: Vec<(u16, u16)> = row(&chart(&capture, 10), 0, 0)
        .iter()
        .map(Span::columns)
        .collect();
    assert_eq!(
        columns,
        [(1, 3), (4, 7)],
        "the later call starts a column on"
    );
}

#[test]
fn a_capture_with_no_calls_has_no_bands() {
    let (_s, capture) = frozen(vec![sampled_in(259, 0, RunState::Running)]);
    assert!(chart(&capture, 10).is_empty());
}

// ── The call index against the plain definition ─────────────────────────────

/// A small, deterministic pseudo-random generator, so the scripts below are
/// the same on every run.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, below: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % below
    }
}

/// A recorder over `threads` threads with three functions, fed a random walk
/// of entries and returns: nesting, recursion, returns with no entry,
/// abandoned calls, calls still open, and gaps from zero to far wider than a
/// column. Unless `wild`, only nesting and returns, which keeps the stack
/// shallow and its rows long.
fn random_capture(
    seed: u64,
    threads: u32,
    events: usize,
    freeze: bool,
    wild: bool,
) -> std::sync::Arc<Capture> {
    use flambe_aquisition::{CaptureMeta, Event, EventKind, Function, ProbeCost, Recorder};
    let mut r = Recorder::new(CaptureMeta {
        pid: 1,
        backend: std::sync::Arc::from("test"),
        started_at: 0,
        frozen_at: None,
        wall_clock_unix_nanos: None,
        probe_cost: ProbeCost::UNKNOWN,
        instrumented: rpds::VectorSync::new_sync(),
    });
    let funcs: Vec<_> = ["a", "b", "c"]
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let t = r.tables_mut();
            let (module, name) = (t.strings.intern("target"), t.strings.intern(name));
            t.functions.intern(Function {
                name,
                raw_name: None,
                module,
                address: Some(0x10 * (i as u64 + 1)),
                module_offset: Some(0x10 * (i as u64 + 1)),
            })
        })
        .collect();
    let mut rng = Lcg(seed);
    let mut stacks: Vec<Vec<usize>> = vec![Vec::new(); threads as usize];
    let mut clocks = vec![0u64; threads as usize];
    for _ in 0..events {
        let t = rng.next(u64::from(threads)) as usize;
        clocks[t] += [0, 1, 7, 150, 5_000][rng.next(5) as usize];
        let stack = &mut stacks[t];
        let (roll, enter) = if wild {
            (rng.next(20), 9)
        } else {
            (rng.next(17), 8)
        };
        let kind = if roll < enter || stack.is_empty() && roll < 17 {
            let f = rng.next(3) as usize;
            stack.push(f);
            EventKind::FunctionEnter(funcs[f])
        } else if roll < 17 {
            EventKind::FunctionExit(funcs[stack.pop().expect("not empty")])
        } else if roll < 19 && !stack.is_empty() {
            // A return from further down the stack abandons what is above.
            let at = rng.next(stack.len() as u64) as usize;
            let f = stack[at];
            stack.truncate(at);
            EventKind::FunctionExit(funcs[f])
        } else {
            // A return from a function not open: entered before recording.
            let f = rng.next(3) as usize;
            if stack.contains(&f) {
                continue;
            }
            EventKind::FunctionExit(funcs[f])
        };
        r.push(Event {
            timestamp: clocks[t],
            thread: ThreadId(t as u32 + 1),
            cpu: None,
            kind,
        });
    }
    if freeze {
        let end = clocks.iter().copied().max().unwrap_or(0);
        r.freeze(end)
    } else {
        r.snapshot()
    }
}

#[test]
fn the_index_lays_out_the_same_chart_as_every_interval_at_every_width() {
    let mut checked = 0;
    for seed in 0..40 {
        let freeze = seed % 2 == 0;
        let capture = random_capture(
            seed,
            1 + (seed % 3) as u32,
            400 + 50 * seed as usize,
            freeze,
            true,
        );
        let Some(span) = capture.span() else {
            continue;
        };
        let reference = intervals(&capture, &Window::all());
        // NOTE: the whole capture, then views into it as a zoom would draw:
        // a middle slice, one cut at the start, and one running past the end.
        let (first, last) = span;
        let third = (last - first) / 3;
        let ranges = [
            span,
            (first + third, last - third),
            (first, first + third),
            (last - third, last + 2 * third),
        ];
        for range in ranges {
            for columns in [1, 2, 3, 7, 10, 57, 100, 300, 2_000] {
                let scale = TimeScale::new(range, columns).expect("scale");
                assert_eq!(
                    FlameChart::build(&capture, &Window::all(), scale),
                    FlameChart::from_intervals(&reference, scale),
                    "seed {seed}, {range:?}, {columns} columns"
                );
                checked += 1;
            }
        }
    }
    assert!(checked > 1_200, "{checked}");
}

#[test]
fn rows_longer_than_a_block_are_searched_across_blocks() {
    // Enough calls that each row of the index spans several sealed blocks,
    // and a live snapshot, so the last block holds the calls still open.
    for (seed, freeze) in [(101, false), (102, true)] {
        let capture = random_capture(seed, 1, 100_000, freeze, false);
        let row = capture.calls().thread(ThreadId(1)).expect("thread");
        let longest = row.rows().map(|r| r.len()).max().unwrap_or(0);
        assert!(longest > 2 * 1024, "several blocks: {longest}");
        let span = capture.span().expect("span");
        let reference = intervals(&capture, &Window::all());
        for columns in [1, 10, 100, 1_000, 30_000] {
            let scale = TimeScale::new(span, columns).expect("scale");
            assert_eq!(
                FlameChart::build(&capture, &Window::all(), scale),
                FlameChart::from_intervals(&reference, scale),
                "seed {seed}, {columns} columns"
            );
        }
    }
}

#[test]
fn a_column_of_many_short_calls_is_counted_exactly() {
    // Long runs of tiny calls exercise the bulk count rather than the step.
    use flambe_aquisition::{CaptureMeta, Event, EventKind, Function, ProbeCost, Recorder};
    let mut r = Recorder::new(CaptureMeta {
        pid: 1,
        backend: std::sync::Arc::from("test"),
        started_at: 0,
        frozen_at: None,
        wall_clock_unix_nanos: None,
        probe_cost: ProbeCost::UNKNOWN,
        instrumented: rpds::VectorSync::new_sync(),
    });
    let t = r.tables_mut();
    let (module, name) = (t.strings.intern("target"), t.strings.intern("f"));
    let f = t.functions.intern(Function {
        name,
        raw_name: None,
        module,
        address: Some(0x10),
        module_offset: Some(0x10),
    });
    let at = |timestamp, kind| Event {
        timestamp,
        thread: ThreadId(1),
        cpu: None,
        kind,
    };
    // Bursts of 3 ns calls, a burst every 1000 ns, then one abandoned call in
    // the middle of a burst, which must still be drawn by name.
    let mut clock = 0;
    for burst in 0..50u64 {
        clock = burst * 1_000;
        for _ in 0..(burst * 7) % 40 {
            r.push(at(clock, EventKind::FunctionEnter(f)));
            r.push(at(clock + 3, EventKind::FunctionExit(f)));
            clock += 4;
        }
    }
    r.push(at(clock + 10, EventKind::FunctionEnter(f)));
    let capture = r.freeze(clock + 20);
    let span = capture.span().expect("span");
    let reference = intervals(&capture, &Window::all());
    for columns in [1, 5, 50, 49, 333] {
        let scale = TimeScale::new(span, columns).expect("scale");
        assert_eq!(
            FlameChart::build(&capture, &Window::all(), scale),
            FlameChart::from_intervals(&reference, scale),
            "{columns} columns"
        );
    }
}

#[test]
fn the_state_index_lays_out_the_same_lanes_as_every_event() {
    use flambe_aquisition::{CaptureMeta, Event, EventKind, Function, ProbeCost, Recorder};
    let states = [
        RunState::Running,
        RunState::Waiting,
        RunState::Uninterruptible,
        RunState::Halted,
        RunState::Unknown,
    ];
    let mut checked = 0;
    for seed in 0..12 {
        let mut r = Recorder::new(CaptureMeta {
            pid: 1,
            backend: std::sync::Arc::from("test"),
            started_at: 0,
            frozen_at: None,
            wall_clock_unix_nanos: None,
            probe_cost: ProbeCost::UNKNOWN,
            instrumented: rpds::VectorSync::new_sync(),
        });
        let t = r.tables_mut();
        let (module, name) = (t.strings.intern("target"), t.strings.intern("f"));
        let f = t.functions.intern(Function {
            name,
            raw_name: None,
            module,
            address: Some(0x10),
            module_offset: Some(0x10),
        });
        // NOTE: calls between the states, so the walk has events to skip, and
        // several thousand states a thread, so a row spans sealed blocks.
        let mut rng = Lcg(seed);
        let threads = 1 + seed % 3;
        let mut clocks = vec![0u64; threads as usize];
        for _ in 0..6_000 + 1_000 * seed {
            let t = rng.next(threads) as usize;
            clocks[t] += [0, 1, 40, 1_000][rng.next(4) as usize];
            let kind = match rng.next(4) {
                0 => EventKind::FunctionEnter(f),
                1 => EventKind::FunctionExit(f),
                _ => EventKind::ThreadSwitch {
                    state: states[rng.next(5) as usize],
                },
            };
            r.push(Event {
                timestamp: clocks[t],
                thread: ThreadId(t as u32 + 1),
                cpu: None,
                kind,
            });
        }
        let capture = if seed % 2 == 0 {
            r.freeze(clocks.iter().copied().max().unwrap_or(0))
        } else {
            r.snapshot()
        };
        let (first, last) = capture.span().expect("span");
        let third = (last - first) / 3;
        let windows = [
            Window::all(),
            Window::all().between(first + third, last - third),
            Window::all().between(last - third, last + 2 * third),
            Window::all().between(first, first),
        ];
        for window in &windows {
            for columns in [1, 3, 10, 100, 2_000] {
                assert_eq!(
                    Lanes::build(&capture, window, columns),
                    Lanes::from_events(&capture, window, columns),
                    "seed {seed}, {:?}, {columns} columns",
                    window.range()
                );
                checked += 1;
            }
        }
    }
    assert_eq!(checked, 12 * 4 * 5);
}

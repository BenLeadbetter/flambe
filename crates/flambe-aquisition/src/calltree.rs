//! Per-thread aggregation: sampled stacks folded into a call tree.
//!
//! This is the projection behind the *Call tree* panel, and the shape the flame
//! graph will lay out. It answers "where did the time go" from the cheap,
//! always-on half of the evidence — the samples — and then, for the functions
//! the user chose to instrument, annotates the answer with the exact half.
//!
//! # Two kinds of evidence, one tree
//!
//! A node's `self_samples`/`total_samples` are *statistical*: a count of times a
//! ~1 kHz sampler caught the thread there. A node's [`exact`](CallTreeNode::exact)
//! is *measured*: real call counts and durations from entry/exit events. They
//! are not two numbers for the same thing and the renderer does not average
//! them — the point of the workbench is that you can see a sampled estimate and
//! an exact measurement side by side and notice when they disagree.
//!
//! A node carries `exact` only when its function was in the capture's
//! instrumented set. An uninstrumented function has no exact evidence, which is
//! different from having measured zero.
//!
//! # Why comparison is by provenance
//!
//! A [`CallTree`] can be held in the application model, and `uniflow` dedupes
//! `Reader` updates with `PartialEq`. A derived comparison here would walk the
//! node array on every UI tick — the same mistake
//! [`Capture`](crate::capture::Capture) avoids, for the same reason. So a tree
//! compares by the `(capture id, generation, window)` it was built from: two
//! trees built from the same capture snapshot through the same window are the
//! same tree, and nothing else needs to be established.

use std::collections::HashMap;
use std::fmt::Write as _;

use rpds::{RedBlackTreeMapSync, VectorSync};

use crate::capture::{Capture, CaptureId, FunctionStats, function_stats};
use crate::clock::DurationNanos;
use crate::event::EventKind;
use crate::intern::FuncId;
use crate::thread::ThreadId;
use crate::window::Window;

/// Index into a [`CallTree`]'s nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(pub u32);

/// One function at one position in the tree.
///
/// The same function appearing under two different callers is two nodes; that
/// is what makes this a call tree rather than a flat profile.
#[derive(Debug, Clone, PartialEq)]
pub struct CallTreeNode {
    pub func: FuncId,
    pub parent: Option<NodeId>,
    pub depth: u16,
    /// Samples caught with this node as the innermost frame.
    pub self_samples: u64,
    /// Samples caught anywhere in this node's subtree, including itself.
    pub total_samples: u64,
    pub children: VectorSync<NodeId>,
    /// Exact statistics from instrumentation, when this node's function was
    /// instrumented. `None` means "not instrumented", never "measured nothing".
    ///
    /// **Per function, not per node.** Instrumentation records that `foo` was
    /// entered, not which caller it was entered from, so two nodes for the same
    /// function in a merged tree carry identical figures — they are not a split
    /// of the total between the two call paths. Attributing exact time to a
    /// call path needs the entry event's stack, which is M4's problem.
    ///
    /// The tree's scope does narrow it, though: a tree built by
    /// [`per_thread`](CallTree::per_thread) carries that thread's calls only.
    pub exact: Option<FunctionStats>,
}

/// A call tree built from the samples a window selects.
#[derive(Debug, Clone)]
pub struct CallTree {
    nodes: VectorSync<CallTreeNode>,
    roots: VectorSync<NodeId>,
    total_samples: u64,
    /// What this tree is a projection of. See the module docs.
    provenance: Provenance,
}

/// The capture snapshot and selection a tree was built from.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Provenance {
    capture: CaptureId,
    generation: u64,
    window: Window,
    thread: Option<ThreadId>,
}

/// Identity comparison, on purpose. See the module docs.
impl PartialEq for CallTree {
    fn eq(&self, other: &Self) -> bool {
        self.provenance == other.provenance
    }
}

impl Eq for CallTree {}

impl CallTree {
    /// Build one tree over every thread the window selects.
    pub fn build(capture: &Capture, window: &Window) -> CallTree {
        Builder::new(capture, window, None).run()
    }

    /// Build one tree per thread.
    ///
    /// Not the same as [`build`](CallTree::build) split up: a merged tree adds
    /// two threads' time in the same node, which is the right answer for "where
    /// does this program spend its time" and the wrong one for "what is this
    /// thread doing".
    pub fn per_thread(
        capture: &Capture,
        window: &Window,
    ) -> RedBlackTreeMapSync<ThreadId, CallTree> {
        window
            .threads(capture)
            .map(|id| (id, Builder::new(capture, window, Some(id)).run()))
            .collect()
    }

    pub fn node(&self, id: NodeId) -> Option<&CallTreeNode> {
        self.nodes.get(id.0 as usize)
    }

    pub fn roots(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.roots.iter().copied()
    }

    pub fn children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.node(id)
            .into_iter()
            .flat_map(|n| n.children.iter().copied())
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Samples in the whole tree — the denominator for [`fraction`](CallTree::fraction).
    pub fn total_samples(&self) -> u64 {
        self.total_samples
    }

    /// The thread this tree covers, or `None` if it merges several.
    pub fn thread(&self) -> Option<ThreadId> {
        self.provenance.thread
    }

    /// The fraction of the tree's samples in a node's subtree, in `0.0..=1.0`.
    pub fn fraction(&self, id: NodeId) -> f64 {
        match (self.node(id), self.total_samples) {
            (Some(node), total) if total > 0 => node.total_samples as f64 / total as f64,
            _ => 0.0,
        }
    }

    /// Nodes in depth-first order, deepest-last, with each node's children
    /// ordered by descending sample count so the expensive path reads first.
    pub fn depth_first(&self) -> Vec<NodeId> {
        let mut out = Vec::with_capacity(self.nodes.len());
        let mut stack: Vec<NodeId> = self.sorted(self.roots.iter().copied());
        stack.reverse();
        while let Some(id) = stack.pop() {
            out.push(id);
            let mut kids = self.sorted(self.children(id));
            kids.reverse();
            stack.extend(kids);
        }
        out
    }

    fn sorted(&self, ids: impl Iterator<Item = NodeId>) -> Vec<NodeId> {
        let mut v: Vec<NodeId> = ids.collect();
        // Ties broken by node id so the order is deterministic, which is what
        // lets a rendered tree be compared byte for byte in a test.
        v.sort_by_key(|&id| {
            let total = self.node(id).map_or(0, |n| n.total_samples);
            (std::cmp::Reverse(total), id)
        });
        v
    }
}

/// Accumulates one tree. A local, so `std`'s collections are the right choice.
struct Builder<'a> {
    capture: &'a Capture,
    window: &'a Window,
    thread: Option<ThreadId>,
    nodes: Vec<CallTreeNode>,
    roots: Vec<NodeId>,
    /// `(parent, func)` to the node that pair already has.
    ///
    /// NOTE: a hash map, not a flat one. A tree of an offline sampled profile
    /// reaches 10^5 nodes, they are added one at a time in no order, and every
    /// frame of every sample looks one up, so a sorted `Vec` would make each
    /// added node an O(n) move.
    index: HashMap<(Option<NodeId>, FuncId), NodeId>,
    frames: Vec<FuncId>,
    total_samples: u64,
}

impl<'a> Builder<'a> {
    fn new(capture: &'a Capture, window: &'a Window, thread: Option<ThreadId>) -> Builder<'a> {
        Builder {
            capture,
            window,
            thread,
            nodes: Vec::new(),
            roots: Vec::new(),
            index: HashMap::new(),
            frames: Vec::new(),
            total_samples: 0,
        }
    }

    fn run(mut self) -> CallTree {
        // Copied out of `self` so the iterator below borrows the capture and
        // the window rather than the builder we are about to mutate.
        let capture = self.capture;
        let window = self.window;

        for event in window.events(capture) {
            let EventKind::Sample(stack) = event.kind else {
                continue;
            };
            if self.thread.is_some_and(|want| want != event.thread) {
                continue;
            }
            // Frames come leaf first; the tree grows from the root, so collect
            // them and walk back. The buffer is reused — a fresh `Vec` per
            // sample would be an allocation on a path that sees every sample in
            // the capture.
            self.frames.clear();
            self.frames.extend(capture.stack_frames(stack));
            if self.frames.is_empty() {
                continue;
            }
            self.total_samples += 1;

            let mut parent = None;
            for i in (0..self.frames.len()).rev() {
                let func = self.frames[i];
                let id = self.node_for(parent, func);
                let node = &mut self.nodes[id.0 as usize];
                node.total_samples += 1;
                // `frames` is leaf first, so index 0 is the innermost frame —
                // the only one the thread was actually executing.
                if i == 0 {
                    node.self_samples += 1;
                }
                parent = Some(id);
            }
        }

        self.annotate_exact();

        CallTree {
            nodes: self.nodes.into_iter().collect(),
            roots: self.roots.into_iter().collect(),
            total_samples: self.total_samples,
            provenance: Provenance {
                capture: capture.id(),
                generation: capture.generation(),
                window: window.clone(),
                thread: self.thread,
            },
        }
    }

    fn node_for(&mut self, parent: Option<NodeId>, func: FuncId) -> NodeId {
        if let Some(&id) = self.index.get(&(parent, func)) {
            return id;
        }
        let id = NodeId(self.nodes.len() as u32);
        let depth = match parent {
            Some(p) => self.nodes[p.0 as usize].depth.saturating_add(1),
            None => 0,
        };
        self.nodes.push(CallTreeNode {
            func,
            parent,
            depth,
            self_samples: 0,
            total_samples: 0,
            children: VectorSync::new_sync(),
            exact: None,
        });
        match parent {
            Some(p) => self.nodes[p.0 as usize].children.push_back_mut(id),
            None => self.roots.push(id),
        }
        self.index.insert((parent, func), id);
        id
    }

    /// Hang the exact evidence on the nodes it belongs to.
    ///
    /// Only functions in the capture's instrumented set get it. A function that
    /// was never instrumented has no exact evidence at all, and leaving `exact`
    /// as `None` says that; filling in a zeroed `FunctionStats` would say the
    /// opposite.
    fn annotate_exact(&mut self) {
        let instrumented = &self.capture.meta().instrumented;
        if instrumented.is_empty() {
            return;
        }
        let instrumented: flambe_flat::FlatSet<FuncId> = instrumented.iter().copied().collect();
        // A per-thread tree gets that thread's calls, not the program's. Using
        // the whole capture's figures here would put one thread's total on
        // another thread's node — the same class of error that makes call
        // matching per thread in the first place.
        let scoped;
        let window = match self.thread {
            Some(thread) => {
                scoped = self.window.clone().on_threads([thread]);
                &scoped
            }
            None => self.window,
        };
        let stats = function_stats(self.capture, window);
        for node in &mut self.nodes {
            if instrumented.contains(&node.func) {
                node.exact = Some(stats.get(&node.func).copied().unwrap_or_default());
            }
        }
    }
}

/// How to render a tree as text.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderOptions {
    /// Stop below this depth. `None` renders the whole tree.
    pub max_depth: Option<u16>,
    /// Omit nodes holding less than this fraction of the tree's samples.
    pub min_fraction: f64,
    /// Column at which the percentage is printed.
    pub width: usize,
    /// Whether to append the exact instrumentation figures where there are any.
    pub show_exact: bool,
}

impl Default for RenderOptions {
    fn default() -> Self {
        RenderOptions {
            max_depth: None,
            min_fraction: 0.0,
            width: 44,
            show_exact: true,
        }
    }
}

/// Render a call tree as plain text.
///
/// Returns a `String` and does not print it: the TUI owns the terminal, and
/// nothing in this crate may write to stdout or stderr. Callers that want it on
/// a terminal print it themselves.
pub fn render(tree: &CallTree, capture: &Capture, opts: &RenderOptions) -> String {
    let mut out = String::new();
    if tree.is_empty() {
        out.push_str("(no samples)\n");
        return out;
    }
    for id in tree.depth_first() {
        let Some(node) = tree.node(id) else { continue };
        if opts.max_depth.is_some_and(|max| node.depth > max) {
            continue;
        }
        let fraction = tree.fraction(id);
        if fraction < opts.min_fraction {
            continue;
        }
        let indent = "  ".repeat(node.depth as usize);
        let label = format!("{indent}> {}()", capture.function_name(node.func));
        let _ = write!(
            out,
            "{label:<width$}{:>6.1}%",
            fraction * 100.0,
            width = opts.width
        );
        if opts.show_exact {
            if let Some(exact) = node.exact {
                let _ = write!(out, "  [exact: {}]", describe(&exact));
            }
        }
        out.push('\n');
    }
    out
}

fn describe(stats: &FunctionStats) -> String {
    let mut s = format!("{} calls, {}", stats.calls, duration(stats.total));
    if let Some(mean) = stats.mean() {
        let _ = write!(s, ", mean {}", duration(mean));
    }
    if stats.unclosed > 0 {
        let _ = write!(s, ", {} unclosed", stats.unclosed);
    }
    s
}

/// A duration at three significant figures, in whichever unit reads best.
fn duration(nanos: DurationNanos) -> String {
    match nanos {
        n if n < 1_000 => format!("{n}ns"),
        n if n < 1_000_000 => format!("{:.1}us", n as f64 / 1_000.0),
        n if n < 1_000_000_000 => format!("{:.1}ms", n as f64 / 1_000_000.0),
        n => format!("{:.2}s", n as f64 / 1_000_000_000.0),
    }
}

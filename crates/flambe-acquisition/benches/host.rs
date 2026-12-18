//! What the host costs once a backend has handed it events: ingesting a drain,
//! freezing a capture, the projections the views draw, and reading symbols.
//!
//! ```sh
//! just bench                                  # everything
//! cargo bench --bench host -- --save-baseline main
//! cargo bench --bench host -- --baseline main # compare against it
//! ```
//!
//! Everything runs over [`FakeBackend`](flambe_acquisition::testing::FakeBackend),
//! so the numbers are the host's data structures alone: no Frida, no target, no
//! noise from a live process. `examples/m1-measure.rs` is the other half, the
//! cost to the target.
//!
//! Each workload comes in two sizes. `typical` is a capture as Flambé is meant
//! to be used: a handful of instrumented functions on a few threads. `stress`
//! has far more threads, stacks and distinct return addresses than a session
//! is likely to see, to show where a structure stops scaling.

use std::path::Path;
use std::sync::Arc;

use criterion::{BatchSize, BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use flambe_acquisition::testing::{BASE, Scripted, session_with};
use flambe_acquisition::{
    FunctionSpec, Module, ModuleMap, Session, SymbolIndex, gecko, read_functions,
};
use flambe_core::{
    Capture, FlameChart, FunctionEntry, FunctionList, Lanes, RunState, TimeScale, Window, calls,
    function_stats, intervals,
};

/// Instrumented functions, so probes `0..PROBES`.
const PROBES: u32 = 8;
/// Columns of the flame chart and thread lanes, a wide terminal.
const COLUMNS: u16 = 200;
/// Return addresses per stack a probe sends.
const FRAMES_PER_STACK: u32 = 3;

/// The shape of one scripted capture.
#[derive(Clone, Copy)]
struct Workload {
    name: &'static str,
    threads: u32,
    /// Distinct stacks the probes send.
    stacks: u32,
    /// Distinct return addresses across all of them.
    addresses: u32,
    /// Outer calls per thread, each with one call nested inside it.
    calls_per_thread: u32,
}

const TYPICAL: Workload = Workload {
    name: "typical",
    threads: 8,
    stacks: 1_000,
    addresses: 500,
    calls_per_thread: 10_000,
};

const STRESS: Workload = Workload {
    name: "stress",
    threads: 64,
    stacks: 100_000,
    // NOTE: the fake module is 64 KiB, so this is about as many 4-byte-aligned
    // addresses as fit in it.
    addresses: 12_000,
    calls_per_thread: 2_000,
};

const WORKLOADS: [Workload; 2] = [TYPICAL, STRESS];

impl Workload {
    /// The script a backend would deliver for this capture, in one drain.
    fn script(&self) -> Vec<Scripted> {
        let mut script = Vec::new();
        script.extend((0..self.threads).map(|t| Scripted::ThreadName {
            thread: thread(t),
            name: format!("worker-{t}"),
        }));
        script.extend((1..=self.stacks).map(|id| self.stack(id)));
        for t in 0..self.threads {
            self.thread_calls(t, &mut script);
        }
        script
    }

    /// Stack `id`, nested in a smaller one for every third id, as a probe
    /// sends it.
    fn stack(&self, id: u32) -> Scripted {
        let parent = if id % 3 == 0 { id / 3 } else { 0 };
        let frames = (0..FRAMES_PER_STACK)
            .map(|j| self.address((id * FRAMES_PER_STACK + j) % self.addresses))
            .collect();
        Scripted::Stack {
            id,
            parent,
            thread: thread(id % self.threads),
            frames,
        }
    }

    /// A return address in the fake module.
    fn address(&self, k: u32) -> u64 {
        BASE + 0x2000 + u64::from(k) * 4
    }

    /// One thread's calls: an outer call with an inner one nested in it, and a
    /// run state either side.
    fn thread_calls(&self, t: u32, script: &mut Vec<Scripted>) {
        let thread = thread(t);
        for c in 0..self.calls_per_thread {
            let at = u64::from(c) * 1_000;
            let outer = c % PROBES;
            let inner = (c + 1) % PROBES;
            let stack = |salt: u32| (c.wrapping_mul(7_919) ^ t ^ salt) % self.stacks + 1;
            let state = |timestamp, state| Scripted::ThreadState {
                thread,
                timestamp,
                state,
            };
            script.extend([
                state(at, RunState::Running),
                Scripted::EnterFrom {
                    probe: outer,
                    thread,
                    timestamp: at + 100,
                    stack: stack(0),
                },
                Scripted::EnterFrom {
                    probe: inner,
                    thread,
                    timestamp: at + 200,
                    stack: stack(1),
                },
                Scripted::Exit(inner, thread, at + 300),
                Scripted::Exit(outer, thread, at + 400),
                state(at + 500, RunState::Waiting),
            ]);
        }
    }
}

/// A Mach thread port for thread number `t`.
fn thread(t: u32) -> u32 {
    259 + t
}

/// A session with the workload's functions instrumented and a capture
/// started, its script waiting to be drained.
fn recording(script: Vec<Scripted>) -> Session {
    let mut session = session_with(script, 0);
    for p in 0..PROBES {
        let address = BASE + 0x1000 + u64::from(p) * 0x40;
        session
            .instrument(&FunctionSpec::Address(address))
            .expect("instrument");
    }
    session.start_capture().expect("start capture");
    session
}

/// The workload recorded and frozen.
///
/// Checks the script did what it is meant to, so a bench cannot quietly
/// measure a capture with nothing in it.
fn frozen(workload: &Workload) -> Arc<Capture> {
    let mut session = recording(workload.script());
    let capture = session.freeze().expect("freeze");
    let expected = workload.threads * workload.calls_per_thread * 2;
    let matched = calls(&capture, &Window::all());
    assert_eq!(matched.calls.len(), expected as usize, "every call matched");
    assert_eq!(
        session.stats().calls_without_stack,
        0,
        "every stack resolved"
    );
    capture
}

/// Draining a backend into the recorder: the per-event path.
fn ingest(c: &mut Criterion) {
    let mut group = c.benchmark_group("ingest");
    group.sample_size(20);
    for workload in WORKLOADS {
        let script = workload.script();
        group.throughput(Throughput::Elements(script.len() as u64));
        group.bench_function(workload.name, |b| {
            b.iter_batched(
                || recording(script.clone()),
                |mut session| session.poll().expect("poll"),
                BatchSize::LargeInput,
            );
        });
    }
    group.finish();
}

/// Freezing a drained capture: interning every call's stack and counting
/// each function's callers.
fn freeze(c: &mut Criterion) {
    let mut group = c.benchmark_group("freeze");
    group.sample_size(20);
    for workload in WORKLOADS {
        let script = workload.script();
        group.bench_function(workload.name, |b| {
            b.iter_batched(
                || {
                    let mut session = recording(script.clone());
                    session.poll().expect("poll");
                    session
                },
                |mut session| session.freeze().expect("freeze"),
                BatchSize::LargeInput,
            );
        });
    }
    group.finish();
}

/// What the views and the exporter compute from a frozen capture.
fn projections(c: &mut Criterion) {
    let mut group = c.benchmark_group("projections");
    group.sample_size(20);
    let window = Window::all();
    for workload in WORKLOADS {
        let capture = frozen(&workload);
        let span = capture.span().expect("a capture with events");
        let scale = TimeScale::new(span, COLUMNS).expect("a time scale");
        let id = |name| BenchmarkId::new(name, workload.name);

        group.bench_function(id("calls"), |b| b.iter(|| calls(&capture, &window)));
        group.bench_function(id("function_stats"), |b| {
            b.iter(|| function_stats(&capture, &window))
        });
        group.bench_function(id("flame_build"), |b| {
            b.iter(|| FlameChart::build(&capture, &window, scale))
        });
        let matched = intervals(&capture, &window);
        group.bench_function(id("flame_from_intervals"), |b| {
            b.iter(|| FlameChart::from_intervals(&matched, scale))
        });
        group.bench_function(id("lanes_build"), |b| {
            b.iter(|| Lanes::build(&capture, &window, COLUMNS))
        });
        group.bench_function(id("lanes_from_events"), |b| {
            b.iter(|| Lanes::from_events(&capture, &window, COLUMNS))
        });
        group.bench_function(id("gecko_export"), |b| {
            b.iter(|| gecko::export(&capture, &window))
        });
        let (profile, _) = gecko::export(&capture, &window);
        group.bench_function(id("gecko_import"), |b| {
            b.iter(|| gecko::import(&profile).expect("import"))
        });
    }
    group.finish();
}

/// Reading a module's symbols, finding functions in it by name, and building
/// the symbol browser's list.
fn symbols(c: &mut Criterion) {
    let mut group = c.benchmark_group("symbols");
    group.sample_size(20);
    // NOTE: this benchmark's own executable is the module: a real Mach-O on
    // disk with a few thousand symbols.
    let module = own_module();
    let modules = ModuleMap::new(vec![module.clone()]);
    let names: Vec<String> = SymbolIndex::new(modules.clone())
        .functions_in(module.base)
        .into_iter()
        .map(|(name, _)| name)
        .take(1_000)
        .collect();

    group.bench_function("load_and_find", |b| {
        b.iter_batched(
            || SymbolIndex::new(modules.clone()),
            |mut index| index.find_function_in(module.base, "main"),
            BatchSize::SmallInput,
        );
    });
    let mut index = SymbolIndex::new(modules.clone());
    let found = names
        .iter()
        .filter(|name| index.find_function_in(module.base, name).is_some())
        .count();
    assert!(found > 0, "none of {} names found", names.len());
    group.throughput(Throughput::Elements(names.len() as u64));
    group.bench_function("find_1000", |b| {
        b.iter(|| {
            for name in &names {
                std::hint::black_box(index.find_function_in(module.base, name));
            }
        })
    });
    group.throughput(Throughput::Elements(1));
    group.bench_function("read_functions", |b| {
        b.iter(|| read_functions(&module).expect("read functions"))
    });

    let entries = synthetic_entries(100_000);
    group.bench_function("function_list_100k", |b| {
        b.iter_batched(
            || entries.clone(),
            |entries| FunctionList::new("bench".into(), entries),
            BatchSize::LargeInput,
        );
    });
    group.finish();
}

/// This executable, as a module mapped at the fake base.
fn own_module() -> Module {
    let path = std::env::current_exe().expect("own executable");
    Module {
        name: "host-bench".into(),
        path: Some(Arc::from(Path::new(&path))),
        base: BASE,
        size: 1 << 32,
    }
}

/// `count` functions in no particular order, every tenth address listed twice
/// under another name, as aliases are in a real symbol table.
fn synthetic_entries(count: u32) -> Vec<FunctionEntry> {
    (0..count)
        .map(|i| {
            let k = i.wrapping_mul(2_654_435_761) % count;
            let address = if k % 10 == 0 { k / 2 } else { k };
            FunctionEntry {
                name: format!("function_{k}").into(),
                address: BASE + u64::from(address) * 16,
            }
        })
        .collect()
}

criterion_group!(benches, ingest, freeze, projections, symbols);
criterion_main!(benches);

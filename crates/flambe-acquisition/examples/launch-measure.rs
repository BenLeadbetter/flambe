//! Reproduce every number in `docs/launch-mode.md` (issue #14).
//!
//! ```sh
//! cargo run --release -p flambe-acquisition --example launch-measure
//! ```
//!
//! Launches the C test target (`tests/support/target.c`) under Frida,
//! suspended, instruments `flambe_probe_a`, `b` and `c` before it runs, lets it
//! run to its end and compares the capture with the calls the target says it
//! made. Once per way the target can end, for both transports. It reports what
//! it found rather than asserting it; the claim it rests on is asserted in
//! `tests/acquisition.rs`.
//!
//! An example may print; the no-stdout rule exists because the TUI owns the
//! terminal, and this is not the TUI.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use flambe_acquisition as acquisition;
use flambe_core as core;

use acquisition::frida::{AttachOptions, FridaBackend, Transport};
use acquisition::{FunctionSpec, Session};
use core::{Capture, EventKind, LaunchSpec, Nanos, Window};

/// Runs per configuration. The medians are what the write-up quotes.
const RUNS: usize = 5;

/// Each thread's calls in a bounded run: ~50 µs a call, so ~50 ms of work.
const CALLS: &str = "1000";

const PROBES: [&str; 3] = ["flambe_probe_a", "flambe_probe_b", "flambe_probe_c"];

const MODES: [&str; 6] = ["return", "exit", "_exit", "thread", "abort", "kill"];

/// One launched run, measured.
struct Run {
    /// `FridaBackend::launch`: spawn, attach and load the agent.
    launch: Duration,
    /// Reading the module map, then placing the three probes.
    prepare: Duration,
    /// From asking for the resume to the first statement of `main`.
    resume_to_main: Duration,
    /// From asking for the launch to the first statement of `main`.
    launch_to_main: Duration,
    /// Calls the target made, by its own count, or `None` if it wrote none.
    made: Option<u64>,
    /// With `--exit thread`, the calls made before the worker called `exit`.
    before_exit: Option<u64>,
    /// Calls of each probe in the capture.
    captured: [u64; 3],
    dropped: u64,
    /// Whether a thread state was polled before the first instrumented call.
    polled_first: bool,
    /// How many of the target's threads have names in the capture.
    named_threads: usize,
}

fn main() {
    // NOTE: the backend logs its spawn, attach and agent times at `info`; they
    // go to stderr, apart from the results.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_max_level(tracing::Level::INFO)
        .init();
    let binary = build_target();
    let report = binary.with_file_name("report.txt");
    println!(
        "baseline, no Frida: exec → main {:?}",
        baseline(&binary, &report)
    );
    for transport in [Transport::SharedMemory, Transport::Rpc] {
        for mode in MODES {
            let runs: Vec<Run> = (0..RUNS)
                .map(|_| launch_once(&binary, &report, mode, transport))
                .collect();
            print_runs(transport, mode, &runs);
        }
    }
}

/// The median of `RUNS` plain launches, from asking for the process to the
/// first statement of its `main`.
fn baseline(binary: &Path, report: &Path) -> Duration {
    let mut times: Vec<Duration> = (0..RUNS)
        .map(|_| {
            let asked = acquisition::clock::now();
            let status = Command::new(binary)
                .args(["--calls", "1", "--report"])
                .arg(report)
                .status()
                .expect("run the target");
            assert!(status.success(), "the baseline run failed: {status}");
            since(asked, field(report, "main_ns="))
        })
        .collect();
    times.sort();
    times[RUNS / 2]
}

fn launch_once(binary: &Path, report: &Path, mode: &str, transport: Transport) -> Run {
    let _ = std::fs::remove_file(report);
    let spec = spec(binary, report, mode);
    let options = AttachOptions {
        transport,
        ..AttachOptions::default()
    };

    let asked = acquisition::clock::now();
    let started = Instant::now();
    let backend = FridaBackend::launch(&spec, options).expect("launch");
    let launch = started.elapsed();

    let started = Instant::now();
    let mut session = Session::with_backend(backend.pid(), Box::new(backend)).expect("session");
    for name in PROBES {
        session
            .instrument(&FunctionSpec::Name(name.into()))
            .unwrap_or_else(|e| panic!("instrument {name}: {e}"));
    }
    let prepare = started.elapsed();

    session.start_capture().expect("start capture");
    let resumed = acquisition::clock::now();
    session.resume().expect("resume");
    let capture = run_to_exit(&mut session);

    let main_ns = std::fs::read_to_string(report)
        .ok()
        .map(|_| field(report, "main_ns="));
    Run {
        launch,
        prepare,
        resume_to_main: main_ns.map_or(Duration::ZERO, |ns| since(resumed, ns)),
        launch_to_main: main_ns.map_or(Duration::ZERO, |ns| since(asked, ns)),
        made: main_ns.map(|_| field(report, "main=") + field(report, "worker=")),
        before_exit: (mode == "thread")
            .then(|| field(report, "main_at_exit=") + field(report, "worker=")),
        captured: PROBES.map(|name| calls_of(&capture, name)),
        dropped: capture.dropped(),
        polled_first: polled_first(&capture),
        named_threads: capture.threads().filter(|t| t.name.is_some()).count(),
    }
}

/// The bounded target, ending the way `mode` says.
fn spec(binary: &Path, report: &Path, mode: &str) -> LaunchSpec {
    LaunchSpec::new(
        binary.to_str().expect("a UTF-8 path"),
        [
            "--calls",
            CALLS,
            "--exit",
            mode,
            "--report",
            report.to_str().expect("a UTF-8 path"),
        ],
    )
}

/// Poll at UI rate until the target has gone, then freeze what it left.
fn run_to_exit(session: &mut Session) -> Arc<Capture> {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(33));
        match session.poll() {
            Ok(_) => {}
            Err(e) if e.ends_session() => return session.freeze_drained(),
            Err(e) => panic!("poll: {e}"),
        }
    }
    panic!("the launched target did not exit within 10 s");
}

fn calls_of(capture: &Capture, name: &str) -> u64 {
    core::capture::function_stats(capture, &Window::all())
        .iter()
        .find(|(f, _)| capture.function_name(**f) == name)
        .map_or(0, |(_, stats)| stats.calls)
}

/// Whether the earliest thread state comes before the earliest instrumented
/// call: the poll was running from the start.
fn polled_first(capture: &Capture) -> bool {
    let first = |wanted: fn(&EventKind) -> bool| {
        capture
            .events()
            .filter(|e| wanted(&e.kind))
            .map(|e| e.timestamp)
            .min()
    };
    let state = first(|k| matches!(k, EventKind::ThreadSwitch { .. }));
    let call = first(|k| matches!(k, EventKind::FunctionEnter(_)));
    match (state, call) {
        (Some(state), Some(call)) => state <= call,
        _ => false,
    }
}

fn print_runs(transport: Transport, mode: &str, runs: &[Run]) {
    let median = |time: fn(&Run) -> Duration| {
        let mut times: Vec<Duration> = runs.iter().map(time).collect();
        times.sort();
        times[runs.len() / 2]
    };
    println!(
        "{transport:?} {mode:>6}: launch {:?}, prepare {:?}, resume → main {:?}, \
         launch → main {:?}",
        median(|r| r.launch),
        median(|r| r.prepare),
        median(|r| r.resume_to_main),
        median(|r| r.launch_to_main),
    );
    for run in runs {
        let made = match (run.made, run.before_exit) {
            (None, _) => "no report".to_string(),
            (Some(made), None) => made.to_string(),
            (Some(made), Some(before)) => format!("{made} ({before} before exit)"),
        };
        println!(
            "    made {made:>9}, captured a/b/c {:?}, dropped {}, polled first {}, \
             named threads {}",
            run.captured, run.dropped, run.polled_first, run.named_threads,
        );
    }
}

/// The time from `asked` to `at`, both on `CLOCK_UPTIME_RAW`.
fn since(asked: Nanos, at: Nanos) -> Duration {
    Duration::from_nanos(at.saturating_sub(asked))
}

/// The number after `key` in the report the target wrote.
fn field(report: &Path, key: &str) -> u64 {
    let text = std::fs::read_to_string(report).expect("the target's report");
    text.split_whitespace()
        .find_map(|word| word.strip_prefix(key))
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| panic!("no {key} in {text:?}"))
}

fn build_target() -> PathBuf {
    let dir = std::env::temp_dir().join("flambe-launch-measure");
    std::fs::create_dir_all(&dir).expect("temp dir");
    let source = dir.join("target.c");
    std::fs::write(&source, include_str!("../tests/support/target.c")).expect("write source");
    let binary = dir.join("flambe-launch-target");
    let out = Command::new("cc")
        .args(["-O0", "-g", "-fno-omit-frame-pointer", "-o"])
        .arg(&binary)
        .arg(&source)
        .output()
        .expect("cc");
    assert!(
        out.status.success(),
        "cc: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    binary
}

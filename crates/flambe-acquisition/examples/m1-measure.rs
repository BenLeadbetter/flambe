//! Reproduce every number in `docs/m1-acquisition.md`.
//!
//! ```sh
//! cargo run --release --example m1-measure
//! ```
//!
//! Runs unprivileged and reports what it found rather than asserting it, so the
//! output is a measurement and not a pass/fail. The tests in
//! `tests/acquisition.rs` are where the claims are asserted.
//!
//! Everything here compares against a *baseline run of the same target with
//! nothing attached*, because the only honest way to state the cost of
//! profiling is to measure the program with and without it.
//!
//! NOTE: since 2026-11-13 the agent polls thread states instead of sampling
//! stacks. The "sampling" configurations below now measure the poll, so they
//! no longer reproduce the sampler's numbers in `docs/m1-acquisition.md`; those
//! were taken with the stack-walking sampler, which has been removed.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use flambe_acquisition as acquisition;
use flambe_core as core;

use acquisition::{FunctionSpec, IngestStats, Session, frida};
use core::Capture;

const SECONDS: u64 = 2;

struct Target {
    child: Child,
    pid: u32,
    /// The most recent counter reading the target published, kept current by a
    /// reader thread.
    latest: Arc<Mutex<Option<Counters>>>,
    acknowledged: Arc<AtomicU64>,
}

/// One reading of the target's own call counters.
#[derive(Clone, Copy)]
struct Counters {
    calls: u64,
    /// The target's `CLOCK_UPTIME_RAW` at the moment it read them — the same
    /// clock every event in a capture is stamped with.
    at: u64,
}

impl Target {
    fn launch(binary: &std::path::Path) -> Target {
        Target::launch_with(binary, &[])
    }

    fn launch_with(binary: &std::path::Path, args: &[&str]) -> Target {
        let mut child = Command::new(binary)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("launch target");
        let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));
        let mut pid = 0;
        let mut line = String::new();
        loop {
            line.clear();
            if stdout.read_line(&mut line).expect("read") == 0 {
                panic!("target exited early");
            }
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("pid=") {
                pid = rest.parse().expect("pid");
            } else if line == "ready" {
                break;
            }
        }

        // A reader thread, so the target's pipe never fills and the harness
        // always has the most recent reading without having to ask for one.
        let latest = Arc::new(Mutex::new(None));
        let acknowledged = Arc::new(AtomicU64::new(0));
        {
            let latest = Arc::clone(&latest);
            let acknowledged = Arc::clone(&acknowledged);
            std::thread::spawn(move || {
                let mut line = String::new();
                loop {
                    line.clear();
                    match stdout.read_line(&mut line) {
                        Ok(0) | Err(_) => return,
                        Ok(_) => {}
                    }
                    let line = line.trim();
                    if line == "usr1 acknowledged" {
                        acknowledged.fetch_add(1, Ordering::Relaxed);
                    } else if let Some(rest) = line.strip_prefix("counters ") {
                        let field = |key: &str| -> u64 {
                            rest.split_whitespace()
                                .find_map(|f| f.strip_prefix(key))
                                .and_then(|v| v.parse().ok())
                                .unwrap_or(0)
                        };
                        *latest.lock().unwrap() = Some(Counters {
                            calls: field("a="),
                            at: field("ns="),
                        });
                    }
                }
            });
        }

        Target {
            child,
            pid,
            latest,
            acknowledged,
        }
    }

    /// A reading the target took after `since`, a `CLOCK_UPTIME_RAW` timestamp
    /// from [`uptime`], waiting for one if need be.
    ///
    /// NOTE: the target publishes a reading only every 100 ms, so the most
    /// recent one can predate whatever the harness just did. Taking it as the
    /// start of a window right after attaching put up to 100 ms of unprobed
    /// time in a probed window, which made the probe look 5x cheaper than it
    /// is (issue #33).
    fn counters_after(&self, since: u64) -> Counters {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(counters) = *self.latest.lock().unwrap()
                && counters.at > since
            {
                return counters;
            }
            assert!(
                Instant::now() < deadline,
                "the target published no counters after {since}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Send SIGUSR1 and wait for the target's main loop to acknowledge it.
    ///
    /// Returns `None` if it never does within `timeout`.
    fn signal_round_trip(&self, timeout: Duration) -> Option<Duration> {
        let before = self.acknowledged.load(Ordering::Relaxed);
        let sent = Instant::now();
        // SAFETY: `kill` is libSystem's and takes plain integers.
        unsafe { kill(self.child.id() as i32, SIGUSR1) };
        while sent.elapsed() < timeout {
            if self.acknowledged.load(Ordering::Relaxed) > before {
                return Some(sent.elapsed());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        None
    }

    /// Ask the target to stop, and make sure it actually does.
    ///
    /// The escalation to SIGKILL is not paranoia: a target that still has a
    /// Frida agent loaded can hang in its own `exit`, so a harness that only
    /// sends SIGTERM and waits will hang with it. Detaching first (see the call
    /// sites) avoids it; this is the backstop.
    fn stop(mut self) {
        // SAFETY: `kill` is libSystem's and takes plain integers.
        unsafe { kill(self.child.id() as i32, SIGTERM) };
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) | Err(_) => return,
                Ok(None) => {}
            }
            if Instant::now() > deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

const SIGUSR1: i32 = 30;
const SIGTERM: i32 = 15;

const CLOCK_UPTIME_RAW: u32 = 8;

unsafe extern "C" {
    fn kill(pid: i32, signal: i32) -> i32;
    fn getuid() -> u32;
    fn clock_gettime_nsec_np(clock: u32) -> u64;
}

/// Now, on the clock the target stamps its counter readings with.
fn uptime() -> u64 {
    // SAFETY: a libSystem call whose only precondition is a valid clock id,
    // which `CLOCK_UPTIME_RAW` is.
    unsafe { clock_gettime_nsec_np(CLOCK_UPTIME_RAW) }
}

/// Calls per second over the window between two counter readings.
///
/// Scoped to the window on purpose: measuring a whole run would charge the
/// profiler for the time the target spent running before the profiler had
/// finished attaching, which makes attaching look like a speed-up.
fn rate(before: Counters, after: Counters) -> f64 {
    let calls = after.calls.saturating_sub(before.calls) as f64;
    let seconds = after.at.saturating_sub(before.at) as f64 / 1e9;
    if seconds <= 0.0 { 0.0 } else { calls / seconds }
}

/// Run every configuration once, then again, then again, and take each one's
/// median.
///
/// Interleaved rather than three-runs-of-each-in-turn, because these
/// differences are a few percent and running all of one configuration first
/// gives it a systematically different machine: colder page cache and a CPU
/// still ramping on the first configuration, warmer on the last. Doing it the
/// naive way produced a table in which *attaching a profiler made the target 6%
/// faster*, which is a measurement artefact rather than a finding.
fn medians(labels: usize, mut round: impl FnMut(usize) -> f64) -> Vec<f64> {
    let mut samples: Vec<Vec<f64>> = vec![Vec::new(); labels];
    for _ in 0..3 {
        for (i, s) in samples.iter_mut().enumerate() {
            s.push(round(i));
        }
    }
    samples
        .into_iter()
        .map(|mut runs| {
            runs.sort_by(|a, b| a.partial_cmp(b).unwrap());
            runs[1]
        })
        .collect()
}

fn build_target() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join("flambe-m1-measure");
    std::fs::create_dir_all(&dir).expect("temp dir");
    let source = dir.join("target.c");
    std::fs::write(&source, include_str!("../tests/support/target.c")).expect("write source");
    let binary = dir.join("flambe-m1-target");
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

/// The calls/s of the tight loop at `depth` (`--fast --depth`), with c
/// instrumented alone and its stacks walked by `walk`, or with nothing
/// attached. Undrained, as the per-boundary figure is.
fn deep_rate(binary: &std::path::Path, depth: u32, walk: Option<frida::StackWalk>) -> f64 {
    let depth = depth.to_string();
    let target = Target::launch_with(binary, &["--fast", "--depth", &depth]);
    let session = walk.map(|stack_walk| {
        let options = frida::AttachOptions {
            stack_walk,
            ..frida::AttachOptions::default()
        };
        let backend =
            frida::FridaBackend::attach_with_options(target.pid, options).expect("attach");
        assert_eq!(backend.stack_walk(), stack_walk, "the walk asked for");
        let mut s = Session::with_backend(target.pid, Box::new(backend)).expect("session");
        s.set_polling_enabled(false).expect("disable polling");
        s.instrument(&FunctionSpec::Name("flambe_probe_c".into()))
            .expect("instrument");
        s.start_capture().expect("start");
        s
    });
    let before = target.counters_after(uptime());
    std::thread::sleep(Duration::from_secs(1));
    let after = target.counters_after(uptime());
    // Detach first: see Target::stop.
    if let Some(mut s) = session {
        let _ = s.freeze();
        drop(s);
    }
    target.stop();
    rate(before, after)
}

/// What the stack at each instrumented call costs, against how far the walk
/// has to go, by each of the probe's walks (issue #35).
fn stack_walk_at_depth(binary: &std::path::Path) {
    use frida::StackWalk;

    const DEPTHS: [u32; 3] = [0, 20, 50];
    const WALKS: [Option<StackWalk>; 3] =
        [None, Some(StackWalk::Assembled), Some(StackWalk::Compiled)];
    let rates = medians(DEPTHS.len() * WALKS.len(), |i| {
        deep_rate(binary, DEPTHS[i / WALKS.len()], WALKS[i % WALKS.len()])
    });
    let added = |depth: usize, walk: usize| {
        let base = rates[depth * WALKS.len()];
        let probed = rates[depth * WALKS.len() + walk];
        (1.0 / probed - 1.0 / base) * 1e9
    };

    println!("## The stack walk at depth (tight loop, c alone instrumented)");
    println!("frames above a     assembled      C (tcc)   added ns per call of c");
    for (d, depth) in DEPTHS.iter().enumerate() {
        println!("{depth:>16} {:>12.0} {:>12.0}", added(d, 1), added(d, 2));
    }
    let last = DEPTHS.len() - 1;
    let span = f64::from(DEPTHS[last] - DEPTHS[0]);
    println!(
        "per frame        {:>12.1} {:>12.1}",
        (added(last, 1) - added(0, 1)) / span,
        (added(last, 2) - added(0, 2)) / span
    );
    println!();
}

fn percentile(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let i = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[i]
}

fn main() {
    print_machine();
    let binary = build_target();
    let measured = measure_configurations(&binary);
    print_sampling_cadence(&measured.sampling_capture);
    print_signal_responsiveness(&binary);
    print_cost(&measured.rates);
    print_sample_cost(&measured.rates, &measured.samples_per_second);
    print_probe_cost(&binary, &measured.draining_capture);
    stack_walk_at_depth(&binary);
    print_drain(&measured.draining_capture, measured.drain_cost);
    print_symbolication(measured.draining_stats, measured.symbol_failures);
    println!("helpers after: {:?}", frida::helper_process_count());
}

/// The machine, the SIP status and the user, which decide what attaching may
/// do.
fn print_machine() {
    println!("# Flambé M1 acquisition measurements");
    println!();
    let sip = Command::new("csrutil")
        .arg("status")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|_| "unknown".into());
    println!("machine : {}", std::env::consts::ARCH);
    println!("{sip}");
    // SAFETY: `getuid` is libSystem's, takes nothing and cannot fail.
    let uid = unsafe { getuid() };
    println!("uid     : {uid} (no sudo)");
    println!("helpers before: {:?}", frida::helper_process_count());
    println!();
}

// What does each configuration cost the target?
//
// Six configurations, run interleaved, each one's median of three.
//
// Three of them are the same thing at different sampling rates. That is
// deliberate: a single "sampling costs N%" number is unfalsifiable, whereas a
// cost that scales with the sample rate both identifies the sampler as the cause
// and yields a per-sample figure. Suspending a thread to read its registers is
// the one thing here that the target pays for directly.
const UNATTACHED: usize = 0;
const ATTACHED_IDLE: usize = 1;
const SAMPLING_200HZ: usize = 2;
const SAMPLING_1KHZ: usize = 3;
const SAMPLING_4KHZ: usize = 4;
const SAMPLING_PROBES_DRAINING: usize = 5;
const CONFIGURATIONS: usize = 6;

/// How often a configuration polls the target.
fn interval(configuration: usize) -> Duration {
    match configuration {
        SAMPLING_200HZ => Duration::from_micros(5000),
        SAMPLING_4KHZ => Duration::from_micros(250),
        _ => Duration::from_micros(1000),
    }
}

/// Each configuration's median rate, and what the last round of the
/// configurations that produce them left behind.
struct Measured {
    rates: Vec<f64>,
    samples_per_second: [f64; CONFIGURATIONS],
    /// The 1 kHz configuration's capture.
    sampling_capture: Arc<Capture>,
    /// The probed configuration's capture, and its session's stats.
    draining_capture: Arc<Capture>,
    draining_stats: IngestStats,
    symbol_failures: usize,
    /// How many drains, their total time, and the window they fell in.
    drain_cost: (u32, Duration, Duration),
}

/// What one round of a configuration leaves for the report, filled in by the
/// configurations that produce it.
#[derive(Default)]
struct Kept {
    sampling_capture: Option<Arc<Capture>>,
    draining_capture: Option<Arc<Capture>>,
    draining_stats: Option<IngestStats>,
    symbol_failures: usize,
    drain_cost: Option<(u32, Duration, Duration)>,
    samples_per_second: [f64; CONFIGURATIONS],
}

/// Run every configuration three times, interleaved, against `binary`.
fn measure_configurations(binary: &std::path::Path) -> Measured {
    let mut kept = Kept::default();
    let rates = medians(CONFIGURATIONS, |configuration| {
        round(binary, configuration, &mut kept)
    });
    Measured {
        rates,
        samples_per_second: kept.samples_per_second,
        sampling_capture: kept.sampling_capture.expect("a sampling capture"),
        draining_capture: kept.draining_capture.expect("an instrumented capture"),
        draining_stats: kept.draining_stats.expect("ingest stats"),
        symbol_failures: kept.symbol_failures,
        drain_cost: kept.drain_cost.expect("drain timings"),
    }
}

/// One run of `configuration`: the target's calls/s over the window, with what
/// the run produced put in `kept`.
fn round(binary: &std::path::Path, configuration: usize, kept: &mut Kept) -> f64 {
    let target = Target::launch(binary);
    let mut session = match configuration {
        UNATTACHED => None,
        _ => Some(Session::attach(target.pid).expect("attach")),
    };
    if let Some(session) = session.as_mut() {
        if configuration == SAMPLING_PROBES_DRAINING {
            for name in ["flambe_probe_b", "flambe_probe_c"] {
                session
                    .instrument(&FunctionSpec::Name(name.into()))
                    .expect("instrument");
            }
        }
        if configuration >= SAMPLING_200HZ {
            session
                .set_poll_interval(interval(configuration))
                .expect("set interval");
            session.start_capture().expect("start");
        }
    }

    let before = target.counters_after(uptime());
    let start = Instant::now();
    let mut drains = 0u32;
    let mut drain_time = Duration::ZERO;
    while start.elapsed() < Duration::from_secs(SECONDS) {
        std::thread::sleep(Duration::from_millis(33));
        if configuration >= SAMPLING_200HZ {
            // Every sampling configuration drains, so that the drain is not an
            // uncontrolled difference between them. What draining costs is
            // measured separately, by its own wall-clock share below.
            let session = session.as_mut().expect("a session to drain");
            let at = Instant::now();
            session.poll().expect("poll");
            drain_time += at.elapsed();
            drains += 1;
        }
    }
    let after = target.counters_after(uptime());
    let elapsed = start.elapsed();

    if let Some(mut session) = session {
        if configuration >= SAMPLING_200HZ {
            let capture = session.freeze().expect("freeze");
            let seconds = capture.duration() as f64 / 1e9;
            let threads = capture.threads().count().max(1) as f64;
            if seconds > 0.0 {
                kept.samples_per_second[configuration] =
                    capture.counts().samples as f64 / seconds / threads;
            }
            match configuration {
                SAMPLING_1KHZ => kept.sampling_capture = Some(capture),
                SAMPLING_PROBES_DRAINING => {
                    kept.draining_stats = Some(session.stats());
                    kept.symbol_failures = session.symbols().failures().len();
                    kept.draining_capture = Some(capture);
                    kept.drain_cost = Some((drains, drain_time, elapsed));
                }
                _ => {}
            }
        }
        // Detach before stopping the target: see Target::stop.
        drop(session);
    }
    target.stop();
    rate(before, after)
}

/// Per-thread inter-sample gaps, and the capture's stack tables.
fn print_sampling_cadence(capture: &Capture) {
    let mut per_thread: std::collections::BTreeMap<_, Vec<u64>> = Default::default();
    for event in capture.events() {
        if matches!(event.kind, core::EventKind::Sample(_)) {
            per_thread
                .entry(event.thread)
                .or_default()
                .push(event.timestamp);
        }
    }
    println!(
        "## Sampling cadence (1 kHz requested, {} threads)",
        per_thread.len()
    );
    let seconds = capture.duration() as f64 / 1e9;
    for (thread, mut times) in per_thread {
        times.sort_unstable();
        let mut gaps: Vec<u64> = times.windows(2).map(|w| w[1] - w[0]).collect();
        gaps.sort_unstable();
        println!(
            "thread {thread:<8} {:>6.0} Hz   gap p50 {:>7.0} us  p95 {:>7.0} us  max {:>8.0} us",
            times.len() as f64 / seconds,
            percentile(&gaps, 0.50) as f64 / 1000.0,
            percentile(&gaps, 0.95) as f64 / 1000.0,
            percentile(&gaps, 1.00) as f64 / 1000.0,
        );
    }
    println!(
        "stacks: {} samples, {} distinct stacks, {} functions, {} dropped",
        capture.counts().samples,
        capture.tables().stacks.len(),
        capture.tables().functions.len(),
        capture.dropped()
    );
    println!();
}

/// Does the target still answer signals while being sampled?
///
/// Not a planned measurement. An earlier version of this harness asked the
/// target for its counters with SIGUSR1, and that call hung — but only while
/// the sampler was running. Suspending threads to read their registers is the
/// one thing the sampler does that a target could notice, so it is worth
/// checking directly rather than assuming.
fn print_signal_responsiveness(binary: &std::path::Path) {
    let (idle_lost, idle_latencies) = signal_latency(binary, false);
    let (sampled_lost, sampled_latencies) = signal_latency(binary, true);
    println!("## Signal responsiveness (20 x SIGUSR1, 500 ms timeout)");
    for (label, lost, latencies) in [
        ("not attached", idle_lost, &idle_latencies),
        ("sampling at 1 kHz", sampled_lost, &sampled_latencies),
    ] {
        let p50 = latencies.get(latencies.len() / 2).copied().unwrap_or(0);
        let worst = latencies.last().copied().unwrap_or(0);
        println!(
            "{label:<20} answered {:>2}/20   p50 {p50:>6} us   worst {worst:>7} us",
            latencies.len()
        );
        if lost > 0 {
            println!("{:20} {lost} never answered within 500 ms", "");
        }
    }
    println!();
}

/// Twenty SIGUSR1 round trips to a fresh target, sampled or not: how many went
/// unanswered, and the answered ones' latencies in microseconds, sorted.
fn signal_latency(binary: &std::path::Path, sampling: bool) -> (usize, Vec<u128>) {
    let target = Target::launch(binary);
    let mut session = None;
    if sampling {
        let mut s = Session::attach(target.pid).expect("attach");
        s.start_capture().expect("start");
        session = Some(s);
    }
    let mut latencies = Vec::new();
    let mut lost = 0;
    for _ in 0..20 {
        match target.signal_round_trip(Duration::from_millis(500)) {
            Some(d) => latencies.push(d.as_micros()),
            None => lost += 1,
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if let Some(mut s) = session {
        let _ = s.freeze();
        drop(s);
    }
    target.stop();
    latencies.sort_unstable();
    (lost, latencies)
}

/// Each configuration's calls/s against the unattached target's.
fn print_cost(rates: &[f64]) {
    let base = rates[UNATTACHED];
    println!("## Cost to the target (calls/s of the A -> B -> C chain)");
    println!("unattached           {base:>12.0}   (reference)");
    for (label, configuration) in [
        ("attached, idle", ATTACHED_IDLE),
        ("sampling at 200 Hz", SAMPLING_200HZ),
        ("sampling at 1 kHz", SAMPLING_1KHZ),
        ("sampling at 4 kHz", SAMPLING_4KHZ),
        ("1 kHz + 2 probes", SAMPLING_PROBES_DRAINING),
    ] {
        let rate = rates[configuration];
        println!(
            "{label:<20} {rate:>12.0}   {:+6.1}%",
            (rate - base) / base * 100.0
        );
    }
}

/// Cost per sample, from how the slowdown scales with the sample rate.
///
/// The slope is the measurement; the intercept is a check on it. If the two
/// sampled configurations disagree wildly, the effect is not the sampler and
/// the number should not be quoted.
fn print_sample_cost(rates: &[f64], samples_per_second: &[f64; CONFIGURATIONS]) {
    let base = rates[UNATTACHED];
    println!();
    println!("## What one sample costs the target");
    let mut estimates = Vec::new();
    for configuration in [SAMPLING_200HZ, SAMPLING_1KHZ, SAMPLING_4KHZ] {
        let achieved = samples_per_second[configuration];
        let threads = 2.0;
        // Seconds of target time lost per second, divided by samples taken.
        let lost = 1.0 - rates[configuration] / base;
        let per_sample = if achieved > 0.0 {
            lost / (achieved * threads) * 1e6
        } else {
            0.0
        };
        estimates.push(per_sample);
        println!(
            "{achieved:>7.0} Hz/thread   {:+6.1}% throughput   {per_sample:>7.1} us per sample",
            -lost * 100.0
        );
    }
    let spread = estimates.iter().cloned().fold(f64::NEG_INFINITY, f64::max)
        - estimates.iter().cloned().fold(f64::INFINITY, f64::min);
    println!(
        "spread across rates  {spread:>12.1} us   (a tight spread is what makes this the sampler)"
    );
}

/// Per-boundary probe cost, M0's way.
///
/// The table above answers "what does this cost a program doing real work",
/// and the honest answer is "a few percent, which is close to the run-to-run
/// noise". It cannot give a trustworthy per-boundary figure, because four
/// boundaries at ~84 ns each are a rounding error next to a 45 us call.
///
/// So the probe cost is measured the way M0 measured it: with the leaf doing
/// nothing, so that the call is almost pure call-and-return and the probes
/// dominate. Three repeats, median, as M0 did — and undrained, because the
/// question is what the *probe* costs, not what carrying the events costs.
/// The agent's ring wraps long before the window ends; that is fine and
/// expected here, since a dropped event still cost the probe that wrote it.
fn print_probe_cost(binary: &std::path::Path, instrumented: &Capture) {
    let fast_base = fast_rate(binary, false);
    let fast_probed = fast_rate(binary, true);
    let per_boundary = (1.0 / fast_probed - 1.0 / fast_base) / 4.0 * 1e9;

    println!("## Per-boundary probe cost (tight loop, no sampling, no drain)");
    println!("unprobed             {fast_base:>12.0} calls/s");
    println!("2 probes             {fast_probed:>12.0} calls/s");
    println!("cost per boundary    {per_boundary:>12.0} ns");
    println!("M0 published                   84 ns   (compiled-C Frida probe)");
    println!(
        "budget at 1% overhead {:>11.0} calls/s per instrumented function",
        core::ProbeCost::measured(per_boundary)
            .sustainable_calls_per_second(0.01)
            .unwrap_or(0.0)
    );
    println!(
        "  ...from the figure the backend reports: {:>8.0} calls/s",
        instrumented
            .meta()
            .probe_cost
            .sustainable_calls_per_second(0.01)
            .unwrap_or(0.0)
    );
    println!();
}

/// The tight loop's calls/s, the median of three runs, with b and c
/// instrumented or with nothing attached. Undrained.
fn fast_rate(binary: &std::path::Path, probes: bool) -> f64 {
    let mut runs: Vec<f64> = (0..3)
        .map(|_| {
            let target = Target::launch_with(binary, &["--fast"]);
            let mut session = None;
            if probes {
                let mut s = Session::attach(target.pid).expect("attach");
                s.set_polling_enabled(false).expect("disable polling");
                for name in ["flambe_probe_b", "flambe_probe_c"] {
                    s.instrument(&FunctionSpec::Name(name.into()))
                        .expect("instrument");
                }
                s.start_capture().expect("start");
                session = Some(s);
            }
            let before = target.counters_after(uptime());
            std::thread::sleep(Duration::from_secs(1));
            let after = target.counters_after(uptime());
            // Detach first: see Target::stop.
            if let Some(mut s) = session {
                let _ = s.freeze();
                drop(s);
            }
            target.stop();
            rate(before, after)
        })
        .collect();
    runs.sort_by(|a, b| a.partial_cmp(b).unwrap());
    runs[1]
}

/// What the probed configuration drained, and how long draining took.
fn print_drain(capture: &Capture, (drains, drain_time, drain_window): (u32, Duration, Duration)) {
    println!("## Drain");
    let counts = capture.counts();
    let drain_seconds = drain_time.as_secs_f64();
    println!(
        "events               {:>12} ({} enters, {} exits, {} samples)",
        counts.total(),
        counts.function_enters,
        counts.function_exits,
        counts.samples
    );
    println!(
        "drains               {drains:>12}   mean {:.1} ms each",
        drain_seconds * 1000.0 / drains.max(1) as f64
    );
    println!(
        "drain throughput     {:>12.0} events/s   ({:.0}% of wall time spent draining)",
        counts.total() as f64 / drain_seconds.max(f64::MIN_POSITIVE),
        drain_seconds / drain_window.as_secs_f64() * 100.0
    );
    println!("dropped              {:>12}", capture.dropped());
    println!();
}

/// Where the probed configuration's frames got their names.
fn print_symbolication(stats: IngestStats, symbol_failures: usize) {
    println!("## Symbolication");
    println!("frames ingested          {:>8}", stats.frames);
    println!(
        "named from disk          {:>8}",
        stats.frames - stats.unnamed_frames - stats.unmapped_frames
    );
    println!("named by the agent       {:>8}", stats.remotely_named);
    println!("in no module             {:>8}", stats.unmapped_frames);
    println!("  of those, trampolines  {:>8}", stats.trampoline_frames);
    println!("stacks cut at 64 frames  {:>8}", stats.truncated_stacks);
    println!("modules with no readable symbols {symbol_failures:>3}");
    println!();
}

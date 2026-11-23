//! A process to point `flambe attach` at.
//!
//! ```sh
//! cargo run --example demo-target          # prints pid=<N>, runs until Ctrl-C
//! cargo run -p flambe -- attach <N>        # in another terminal
//! ```
//!
//! Two threads call `flambe_probe_a -> flambe_probe_b -> flambe_probe_c` in a
//! loop, the same shape as `flambe-acquisition`'s C integration target. With two
//! busy threads polled at 1 kHz each, the capture's thread-state count should
//! rise by about 2,000 a second.
//!
//! `--sleeper` adds a third thread that works for 200 ms and sleeps for 200 ms,
//! so the thread lanes have a waiting state to show. It is off by default to
//! keep the poll-rate check at two threads.
//!
//! `--work <N>` sets the iterations of work in the leaf (default 20,000). Fewer
//! means more calls a second: the way to push Flambé's event rate up.
//!
//! `--calls <N>` makes it a short-lived program, for launch mode: the main
//! thread and `worker` each call `flambe_probe_a` exactly N times, then it
//! exits. A capture of its whole run holds 2N calls of each function.
//!
//! An example may print; the no-stdout rule exists because the TUI owns the
//! terminal, and this is not the TUI.

use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering};

/// Iterations of work in the leaf, unless `--work` says otherwise: about
/// 100 µs per call in a debug build, so an instrumented call has a duration
/// worth drawing.
const WORK: u64 = 20_000;

static WORK_ITERATIONS: AtomicU64 = AtomicU64::new(WORK);

// `no_mangle` and `extern "C"` keep the symbol names plain, so they can
// be instrumented by name, as in the C target. `inline(never)` keeps each one a
// real function with its own frame, at any optimisation level.
#[unsafe(no_mangle)]
#[inline(never)]
pub extern "C" fn flambe_probe_c() {
    // NOTE: a `while`, not `for i in 0..WORK`: unoptimised, a range iterator is
    // several calls deep, and the work would happen in `Range::next` instead of
    // in this frame.
    let work = WORK_ITERATIONS.load(Ordering::Relaxed);
    let mut sink = 0u64;
    let mut i = 0;
    while i < work {
        sink = sink.wrapping_add(i);
        i += 1;
    }
    black_box(sink);
}

#[unsafe(no_mangle)]
#[inline(never)]
pub extern "C" fn flambe_probe_b() {
    flambe_probe_c();
}

#[unsafe(no_mangle)]
#[inline(never)]
pub extern "C" fn flambe_probe_a() {
    flambe_probe_b();
}

fn work() -> ! {
    loop {
        flambe_probe_a();
    }
}

/// Call `flambe_probe_a` exactly `n` times.
fn calls(n: u64) {
    for _ in 0..n {
        flambe_probe_a();
    }
}

/// `--calls`: both threads make their calls, then the program returns.
fn bounded(n: u64) {
    let worker = std::thread::Builder::new()
        .name("worker".into())
        .spawn(move || calls(n))
        .expect("worker thread");
    calls(n);
    worker.join().expect("the worker made its calls");
}

/// Alternate 200 ms of work with 200 ms asleep.
fn sleeper() -> ! {
    loop {
        let began = std::time::Instant::now();
        while began.elapsed() < std::time::Duration::from_millis(200) {
            flambe_probe_a();
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(n) = args
        .iter()
        .position(|a| a == "--work")
        .and_then(|i| args.get(i + 1))
    {
        WORK_ITERATIONS.store(n.parse().expect("--work takes a number"), Ordering::Relaxed);
    }

    println!("pid={}", std::process::id());
    if let Some(n) = args
        .iter()
        .position(|a| a == "--calls")
        .and_then(|i| args.get(i + 1))
    {
        return bounded(n.parse().expect("--calls takes a number"));
    }
    println!(
        "attach with: cargo run -p flambe -- attach {}",
        std::process::id()
    );

    std::thread::Builder::new()
        .name("worker".into())
        .spawn(work)
        .expect("worker thread");
    if std::env::args().any(|a| a == "--sleeper") {
        std::thread::Builder::new()
            .name("sleeper".into())
            .spawn(sleeper)
            .expect("sleeper thread");
    }

    // The main thread works too, and without `--sleeper` there is no
    // third thread, so the capture has exactly two threads to check the poll
    // rate against.
    work();
}

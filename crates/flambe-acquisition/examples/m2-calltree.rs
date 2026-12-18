//! Render a call tree from a Firefox Profiler profile, with no live process.
//!
//! ```sh
//! cargo run --release --example m2-calltree -- flambe.json
//! cargo run --release --example m2-calltree -- flambe.json --per-thread
//! ```
//!
//! This is the offline half of M2: the projection layer exercised against a
//! file rather than a target, which is what makes it testable without Frida,
//! `task_for_pid`, or anything to attach to.

use std::fs::File;
use std::io::BufReader;

use flambe_acquisition::gecko::read_json;
use flambe_acquisition::{CallTree, RenderOptions, render};
use flambe_core::{Window, function_stats};

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(path) = args.next() else {
        eprintln!("usage: m2-calltree <profile.json> [--per-thread]");
        std::process::exit(2);
    };
    let per_thread = args.any(|a| a == "--per-thread");

    let file = File::open(&path).unwrap_or_else(|e| {
        eprintln!("{path}: {e}");
        std::process::exit(1);
    });
    let (capture, report) = read_json(BufReader::new(file)).unwrap_or_else(|e| {
        eprintln!("{path}: {e}");
        std::process::exit(1);
    });

    println!(
        "{} events · {} threads · {:.3}s · backend {}",
        capture.len(),
        capture.threads().count(),
        capture.duration() as f64 / 1e9,
        capture.meta().backend,
    );
    if !report.had_flambe_metadata {
        println!(
            "note: no Flambé metadata — timestamps are relative to the profile, \
             and the instrumented set is unknown"
        );
    }
    if report.markers_ignored > 0 {
        println!(
            "{} markers were not function calls and were ignored",
            report.markers_ignored
        );
    }
    if capture.dropped() > 0 {
        println!(
            "warning: this capture lost {} events; the profile is incomplete",
            capture.dropped()
        );
    }

    let window = Window::all();
    let options = RenderOptions {
        min_fraction: 0.005,
        ..RenderOptions::default()
    };

    if per_thread {
        for (id, tree) in CallTree::per_thread(&capture, &window).iter() {
            let name = capture
                .thread(*id)
                .and_then(|t| t.name)
                .and_then(|s| capture.string(s))
                .unwrap_or("?");
            println!(
                "\n── thread {} ({name}) · {} samples ──",
                id.0,
                tree.total_samples()
            );
            print!("{}", render(tree, &capture, &options));
        }
    } else {
        println!();
        print!(
            "{}",
            render(&CallTree::build(&capture, &window), &capture, &options)
        );
    }

    let stats = function_stats(&capture, &window);
    if !stats.is_empty() {
        println!("\nexact measurements, from instrumentation:");
        for (func, s) in stats.iter() {
            println!(
                "  {:<40} {:>6} calls  {:>10.3}ms total",
                capture.function_name(*func),
                s.calls,
                s.total as f64 / 1e6,
            );
        }
    }
}

//! Record a capture and write it out as a Firefox Profiler profile.
//!
//! ```sh
//! # against the demo target from tests/support/target.c
//! cargo run --release --example m2-export
//!
//! # against something you are already running
//! cargo run --release --example m2-export -- --pid 48172 --seconds 5 \
//!     --instrument renderFrame --out render.json
//! ```
//!
//! Then open <https://profiler.firefox.com> and load the file. That manual step
//! is the only way to establish that the export is *accepted*, as opposed to
//! internally consistent — `tests/gecko.rs` covers the latter and cannot cover
//! the former. Record what you see in `docs/m2-profile-model.md`.
//!
//! An example may print; the no-stdout rule exists because the TUI owns the
//! terminal, and there is no TUI here.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use flambe_acquisition::gecko::export;
use flambe_acquisition::{CallTree, FunctionSpec, RenderOptions, Session, render};
use flambe_core::Window;

struct Options {
    pid: Option<u32>,
    seconds: u64,
    instrument: Vec<String>,
    out: String,
}

fn parse_args() -> Options {
    let mut options = Options {
        pid: None,
        seconds: 2,
        instrument: Vec::new(),
        out: "flambe.json".into(),
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--pid" => options.pid = args.next().and_then(|v| v.parse().ok()),
            "--seconds" => options.seconds = args.next().and_then(|v| v.parse().ok()).unwrap_or(2),
            "--instrument" => options.instrument.extend(args.next()),
            "--out" => options.out = args.next().unwrap_or_else(|| "flambe.json".into()),
            other => {
                eprintln!("unknown argument: {other}");
                std::process::exit(2);
            }
        }
    }
    options
}

fn main() {
    let mut options = parse_args();

    // Without a pid, run the same demo target the integration tests use, so
    // this is one command with nothing to set up.
    let mut demo: Option<Child> = None;
    let pid = match options.pid {
        Some(pid) => pid,
        None => {
            if options.instrument.is_empty() {
                options.instrument = vec!["flambe_probe_b".into(), "flambe_probe_c".into()];
            }
            let (child, pid) = launch_demo();
            demo = Some(child);
            println!("launched the demo target as pid {pid}");
            pid
        }
    };

    let mut session = Session::attach(pid).expect("attach");
    for name in &options.instrument {
        match session.instrument(&FunctionSpec::Name(name.as_str().into())) {
            Ok(probe) => println!("instrumented {name} at {:#x}", probe.address),
            Err(e) => eprintln!("could not instrument {name}: {e}"),
        }
    }

    println!("recording for {}s...", options.seconds);
    session.start_capture().expect("start capture");
    let until = Instant::now() + Duration::from_secs(options.seconds);
    while Instant::now() < until {
        sleep(Duration::from_millis(33));
        session.poll().expect("poll");
    }
    let capture = session.freeze().expect("freeze");

    let window = Window::all();
    println!(
        "\n{}",
        render(
            &CallTree::build(&capture, &window),
            &capture,
            &RenderOptions {
                min_fraction: 0.01,
                ..RenderOptions::default()
            },
        )
    );

    let (profile, report) = export(&capture, &window);
    let json = serde_json::to_string(&profile).expect("serialise");
    std::fs::write(&options.out, &json).expect("write");

    println!("wrote {} ({} bytes)", options.out, json.len());
    println!(
        "  {} samples across {} threads",
        report.samples, report.threads
    );
    println!(
        "  {} call markers, {} half-calls",
        report.call_markers, report.half_call_markers
    );
    // The point of the report: say what the format could not carry, rather than
    // letting a clean-looking export imply it carried everything.
    println!(
        "  not representable in Gecko: {} scheduling states, {} dropped events \
         (carried in meta.flambe, invisible to other tools)",
        report.run_states_flattened, report.dropped_events_not_representable
    );
    println!("\nnow load {} at https://profiler.firefox.com", options.out);

    if let Some(mut child) = demo.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn launch_demo() -> (Child, u32) {
    let dir = std::env::temp_dir().join("flambe-m2-export");
    std::fs::create_dir_all(&dir).expect("temp dir");
    let source = dir.join("target.c");
    std::fs::write(&source, include_str!("../tests/support/target.c")).expect("write source");
    let binary = dir.join("flambe-m2-target");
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

    let mut child = Command::new(&binary)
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
            panic!("the target exited before it was ready");
        }
        if let Some(rest) = line.trim().strip_prefix("pid=") {
            pid = rest.parse().expect("pid");
        }
        if line.trim() == "ready" {
            break;
        }
    }
    // Kept alive deliberately: dropping the pipe gives the target SIGPIPE on its
    // next printf and we would attach to a corpse.
    std::mem::forget(stdout);
    (child, pid)
}

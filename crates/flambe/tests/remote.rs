//! The real binary, end to end: `flambe serve` attached to the live
//! `demo-target`, driven over its socket the way a script or an agent would.
//!
//! Like the acquisition crate's integration tests this attaches to a real
//! process, so it needs whatever those need (see the `flambe-acquisition` skill).

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use flambe_core as core;
use flambe_remote as remote;
use flambe_tui as tui;

use core::Intent;
use remote::Client;

const TIMEOUT: Duration = Duration::from_secs(30);

/// Kills the child however the test leaves, including by a failed assert.
struct Reap(Child);

impl Drop for Reap {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Removes the file however the test leaves.
struct Remove(PathBuf);

impl Drop for Remove {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A cache directory of the test's own, for `XDG_CACHE_HOME`, removed however
/// the test leaves. frida-core writes its helper and agent under `frida` in it.
struct Cache(PathBuf);

impl Cache {
    fn isolated(tag: &str) -> Cache {
        let path = std::env::temp_dir().join(format!("fl-e2e-cache-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(path.join("frida")).unwrap();
        Cache(path)
    }

    /// Where frida-core makes its directories.
    fn frida(&self) -> PathBuf {
        self.0.join("frida")
    }

    /// The names of the directories frida-core's root holds, sorted.
    fn dirs(&self) -> Vec<String> {
        let mut dirs: Vec<String> = std::fs::read_dir(self.frida())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        dirs.sort();
        dirs
    }

    /// Wait until the root holds exactly `expected`, sorted.
    async fn wait_for(&self, expected: &[String]) {
        let deadline = std::time::Instant::now() + TIMEOUT;
        while self.dirs() != expected {
            assert!(
                std::time::Instant::now() < deadline,
                "expected {expected:?} in {}, found {:?}",
                self.frida().display(),
                self.dirs()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

impl Drop for Cache {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `cargo test` builds the examples too, beside the binary.
fn demo_target() -> PathBuf {
    let flambe = PathBuf::from(env!("CARGO_BIN_EXE_flambe"));
    flambe
        .parent()
        .expect("target dir")
        .join("examples")
        .join("demo-target")
}

/// Start the demo target with `args` and read the pid it announces.
fn start_demo_target(args: &[&str]) -> (Reap, u32) {
    start_target(&demo_target(), args)
}

/// Start `program`, a copy of the demo target, with `args` and read the pid it
/// announces.
fn start_target(program: &Path, args: &[&str]) -> (Reap, u32) {
    let mut child = Command::new(program)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("demo-target; run `cargo build --examples`");
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .expect("demo-target's first line");
    let pid = line
        .trim()
        .strip_prefix("pid=")
        .and_then(|p| p.parse().ok())
        .unwrap_or_else(|| panic!("expected pid=<N>, got {line:?}"));
    (Reap(child), pid)
}

fn phase_is(name: &'static str) -> impl Fn(&serde_json::Value) -> bool {
    move |m| m["phase"] == name || m["phase"].get(name).is_some()
}

#[tokio::test(flavor = "multi_thread")]
async fn serve_records_and_freezes_a_live_process_by_remote_control() {
    let (_target, pid) = start_demo_target(&[]);
    let socket = std::env::temp_dir().join(format!("fl-e2e-{}.sock", std::process::id()));
    let mut flambe = Reap(
        Command::new(env!("CARGO_BIN_EXE_flambe"))
            .args(["serve", "--attach", &pid.to_string(), "--socket"])
            .arg(&socket)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("flambe serve"),
    );

    let mut client = Client::connect(&socket, TIMEOUT).await.expect("connect");
    let model = client
        .wait_until(TIMEOUT, |m| phase_is("Idle")(m) || m["notice"].is_object())
        .await
        .unwrap();
    assert!(phase_is("Idle")(&model), "the attach failed: {model}");
    assert_eq!(model["target"]["pid"], pid);

    client.intent(Intent::ToggleRecording).await.unwrap();
    let model = client
        .wait_until(TIMEOUT, |m| {
            m["capture"]["counts"]["thread_switches"].as_u64() > Some(200)
        })
        .await
        .unwrap();
    // A recording follows the newest time, 10 ms a column.
    assert_eq!(
        model["viewport"],
        serde_json::json!({"Follow": {"per_column": {"secs": 0, "nanos": 10_000_000}}}),
        "{model}"
    );
    client.intent(Intent::ToggleRecording).await.unwrap();
    let model = client
        .wait_until(TIMEOUT, |m| {
            phase_is("Idle")(m) && m["capture"]["frozen"] == true
        })
        .await
        .unwrap();
    assert_eq!(model["viewport"], "Fit", "a freeze shows the whole capture");
    // Two busy threads polled at 1 kHz; the freeze can only add more.
    assert!(
        model["capture"]["counts"]["thread_switches"].as_u64() > Some(200),
        "{model}"
    );
    assert!(model["capture"]["threads"].as_u64() >= Some(2), "{model}");

    let screen = client.screen(120, 30).await.unwrap();
    assert!(screen.text.contains("Recording: OFF"), "{}", screen.text);
    assert!(
        screen.text.lines().any(is_lane),
        "no thread lanes:\n{}",
        screen.text
    );

    // A remote focus change lands on the model, as `T` does.
    client
        .intent(tui::Intent::Focus {
            pane: tui::model::Pane::Timeline,
        })
        .await
        .unwrap();
    client
        .wait_until(TIMEOUT, |m| m["focus"] == "Timeline")
        .await
        .unwrap();

    // A remote zoom is kept on the grid and a step, as a key's is.
    client
        .intent(Intent::SetViewport {
            viewport: core::viewport::Viewport::At {
                start: Duration::from_millis(47),
                per_column: Duration::from_millis(9),
            },
        })
        .await
        .unwrap();
    let snapped = serde_json::json!({"At": {
        "start": {"secs": 0, "nanos": 40_000_000},
        "per_column": {"secs": 0, "nanos": 10_000_000},
    }});
    client
        .wait_until(TIMEOUT, |m| m["viewport"] == snapped)
        .await
        .unwrap();

    client.intent(Intent::Quit).await.unwrap();
    drop(client);
    let status = tokio::task::spawn_blocking(move || flambe.0.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success(), "{status}");
    assert!(!socket.exists(), "the socket outlived flambe");
}

/// M3 slice 2's live run, kept: the lanes show a thread that sleeps half the
/// time.
#[tokio::test(flavor = "multi_thread")]
async fn serve_attaches_to_a_process_by_name() {
    // NOTE: other tests run demo targets at the same time, so this one runs a
    // copy under a name of its own, which only it can match.
    let name = format!("fl-e2e-named-{}", std::process::id());
    let copy = Remove(std::env::temp_dir().join(&name));
    std::fs::copy(demo_target(), &copy.0).expect("copy demo-target");
    let (_target, pid) = start_target(&copy.0, &[]);
    let socket = std::env::temp_dir().join(format!("fl-e2e-named-{}.sock", std::process::id()));
    let mut flambe = Reap(
        Command::new(env!("CARGO_BIN_EXE_flambe"))
            .args(["serve", "--attach", &name, "--socket"])
            .arg(&socket)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("flambe serve"),
    );

    let mut client = Client::connect(&socket, TIMEOUT).await.expect("connect");
    let model = client
        .wait_until(TIMEOUT, |m| phase_is("Idle")(m) || m["notice"].is_object())
        .await
        .unwrap();
    assert!(phase_is("Idle")(&model), "the attach failed: {model}");
    assert_eq!(model["target"]["pid"], pid);

    // NOTE: waited for, not left to `Reap`: a kill mid-quit skips the exit
    // hook that closes frida-core, and orphans this run's frida-helper.
    client.intent(Intent::Quit).await.unwrap();
    drop(client);
    let status = tokio::task::spawn_blocking(move || flambe.0.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success(), "{status}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_lanes_show_a_sleeping_thread() {
    let (_target, pid) = start_demo_target(&["--sleeper"]);
    let socket = std::env::temp_dir().join(format!("fl-e2e-lanes-{}.sock", std::process::id()));
    let mut flambe = Reap(
        Command::new(env!("CARGO_BIN_EXE_flambe"))
            .args(["serve", "--attach", &pid.to_string(), "--socket"])
            .arg(&socket)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("flambe serve"),
    );

    let mut client = Client::connect(&socket, TIMEOUT).await.expect("connect");
    let model = client
        .wait_until(TIMEOUT, |m| phase_is("Idle")(m) || m["notice"].is_object())
        .await
        .unwrap();
    assert!(phase_is("Idle")(&model), "the attach failed: {model}");

    // Wait on the capture's own clock, not the test's: 1.2 s is three
    // of the sleeper's 400 ms cycles, however slowly the polls arrive.
    client.intent(Intent::ToggleRecording).await.unwrap();
    client
        .wait_until(TIMEOUT, |m| {
            m["capture"]["duration_ns"].as_u64() > Some(1_200_000_000)
        })
        .await
        .unwrap();
    client.intent(Intent::ToggleRecording).await.unwrap();
    let model = client
        .wait_until(TIMEOUT, |m| {
            phase_is("Idle")(m) && m["capture"]["frozen"] == true
        })
        .await
        .unwrap();
    assert_eq!(model["capture"]["threads"], 3, "{model}");

    let screen = client.screen(120, 30).await.unwrap();
    // The demo target names its threads, and the capture says so.
    let names = &model["capture"]["thread_names"];
    let named: Vec<&str> = names
        .as_object()
        .map(|n| n.values().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    for name in ["worker", "sleeper"] {
        assert!(named.contains(&name), "{name} not named: {model}");
    }

    let lanes: Vec<&str> = screen
        .text
        .lines()
        .take_while(|l| !l.starts_with("Flame chart"))
        .filter(|&l| is_lane(l))
        .collect();
    assert_eq!(lanes.len(), 3, "{}", screen.text);
    // A share, not an exact count: a column straddling a transition is
    // `▒` or `▓`, and the busy threads can be caught waiting now and then.
    let waiting = |lane: &str| {
        let glyphs = lane.chars().filter(|c| "█▓▒░".contains(*c)).count();
        lane.chars().filter(|&c| c == '░').count() as f64 / glyphs as f64
    };
    let sleepy: Vec<_> = lanes.iter().filter(|l| waiting(l) > 0.25).collect();
    assert_eq!(sleepy.len(), 1, "one lane should sleep:\n{}", screen.text);
    assert!(
        sleepy[0].contains('█'),
        "the sleeper works too:\n{}",
        screen.text
    );

    client.intent(Intent::Quit).await.unwrap();
    drop(client);
    let status = tokio::task::spawn_blocking(move || flambe.0.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success(), "{status}");
}

/// M3 slice 3: the loop through the symbol browser, on a live process. Asserted
/// on the model only: the browser's drawing is covered by
/// `crates/flambe-tui/tests/browser.rs`.
#[tokio::test(flavor = "multi_thread")]
async fn a_function_chosen_in_the_browser_is_traced_until_it_is_taken_out() {
    let (_target, pid) = start_demo_target(&[]);
    let socket = std::env::temp_dir().join(format!("fl-e2e-sym-{}.sock", std::process::id()));
    let mut flambe = Reap(
        Command::new(env!("CARGO_BIN_EXE_flambe"))
            .args(["serve", "--attach", &pid.to_string(), "--socket"])
            .arg(&socket)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("flambe serve"),
    );
    let mut client = Client::connect(&socket, TIMEOUT).await.expect("connect");

    // Attaching reads the executable's functions.
    let model = client
        .wait_until(TIMEOUT, |m| {
            m["functions"]["Loaded"].is_object()
                || m["functions"]["Failed"].is_string()
                || m["notice"].is_object()
        })
        .await
        .unwrap();
    let count = model["functions"]["Loaded"]["count"].as_u64().unwrap_or(0);
    assert!(count > 100, "the demo's own functions: {model}");

    // Filter to one function: the selection follows.
    client
        .intent(Intent::SetFilter {
            text: "flambe_probe_a".into(),
        })
        .await
        .unwrap();
    let model = client
        // The filter's scan answers later: `shown_for` catches up with
        // `filter`, and `partial` clears, when the list is what it shows.
        .wait_until(TIMEOUT, |m| {
            m["browser"]["shown_for"] == "flambe_probe_a" && m["browser"]["partial"] == false
        })
        .await
        .unwrap();
    let address = model["browser"]["selected"]
        .as_u64()
        .unwrap_or_else(|| panic!("the filter selects the function: {model}"));

    client.intent(Intent::Instrument { address }).await.unwrap();
    let key = key_of(&mut client, address).await;
    let model = client
        .wait_until(TIMEOUT, |m| {
            m["instrumented"][&key]["On"].is_u64() || m["notice"].is_object()
        })
        .await
        .unwrap();
    assert!(model["notice"].is_null(), "{model}");

    // Issue #31: listing only the instrumented set lists it, at once.
    client
        .intent(Intent::FilterInstrumented { on: true })
        .await
        .unwrap();
    let model = client
        .wait_until(TIMEOUT, |m| m["browser"]["only_instrumented"] == true)
        .await
        .unwrap();
    assert_eq!(model["browser"]["shown"], 1, "{model}");
    assert_eq!(model["browser"]["selected"], address, "{model}");

    // Its calls are recorded, and nothing is sampled.
    let capture = record(&mut client, |m| {
        m["capture"]["counts"]["function_enters"].as_u64() > Some(100)
    })
    .await;
    let counts = &capture["capture"]["counts"];
    assert_eq!(counts["samples"], 0, "{capture}");
    assert!(counts["thread_switches"].as_u64() > Some(0), "{capture}");
    assert!(counts["function_exits"].as_u64() > Some(100), "{capture}");

    // A call of it in the frozen capture can be selected, and one the capture
    // does not hold cannot. The thread is the first band's, read off the
    // screen as a user would.
    let screen = client.screen(120, 30).await.unwrap();
    let thread: u32 = screen
        .text
        .lines()
        .skip_while(|l| !l.starts_with("Flame chart"))
        .find_map(lane_thread)
        .unwrap_or_else(|| panic!("no band:\n{}", screen.text));
    let select = |index| Intent::SelectCall {
        thread,
        depth: 0,
        index,
        viewport: None,
    };
    client.intent(select(1)).await.unwrap();
    let call = serde_json::json!({"thread": thread, "depth": 0, "index": 1});
    client
        .wait_until(TIMEOUT, |m| m["selected"] == call)
        .await
        .unwrap();
    client.intent(select(usize::MAX)).await.unwrap();
    client.intent(Intent::ClearCall).await.unwrap();
    let model = client
        .wait_until(TIMEOUT, |m| m["selected"].is_null())
        .await
        .unwrap();
    assert!(model["notice"].is_null(), "{model}");

    // Taken out, it stops reporting.
    client
        .intent(Intent::Uninstrument { address })
        .await
        .unwrap();
    let model = client
        .wait_until(TIMEOUT, |m| m["instrumented"] == serde_json::json!({}))
        .await
        .unwrap();
    assert_eq!(model["browser"]["shown"], 0, "and leaves the list: {model}");
    let capture = record(&mut client, |m| {
        m["capture"]["duration_ns"].as_u64() > Some(500_000_000)
    })
    .await;
    assert_eq!(
        capture["capture"]["counts"]["function_enters"], 0,
        "{capture}"
    );

    client.intent(Intent::Quit).await.unwrap();
    drop(client);
    let status = tokio::task::spawn_blocking(move || flambe.0.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success(), "{status}");
}

/// Issue #7: several functions instrumented as one batch, then taken out as
/// one. Asserted on the model only.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_of_functions_is_traced_until_it_is_taken_out_together() {
    let (_target, pid) = start_demo_target(&[]);
    let socket = std::env::temp_dir().join(format!("fl-e2e-batch-{}.sock", std::process::id()));
    let mut flambe = Reap(
        Command::new(env!("CARGO_BIN_EXE_flambe"))
            .args(["serve", "--attach", &pid.to_string(), "--socket"])
            .arg(&socket)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("flambe serve"),
    );
    let mut client = Client::connect(&socket, TIMEOUT).await.expect("connect");
    client
        .wait_until(TIMEOUT, |m| m["functions"]["Loaded"].is_object())
        .await
        .unwrap();

    // Each function's address, as the filter selects it.
    let mut addresses = Vec::new();
    for name in ["flambe_probe_a", "flambe_probe_b"] {
        client
            .intent(Intent::SetFilter { text: name.into() })
            .await
            .unwrap();
        let model = client
            .wait_until(TIMEOUT, |m| {
                m["browser"]["shown_for"] == name && m["browser"]["partial"] == false
            })
            .await
            .unwrap();
        let address = model["browser"]["selected"]
            .as_u64()
            .unwrap_or_else(|| panic!("the filter selects {name}: {model}"));
        addresses.push(address);
    }

    client
        .intent(Intent::InstrumentAll {
            addresses: addresses.clone(),
        })
        .await
        .unwrap();
    let keys = keys_of(&mut client, &addresses).await;
    let model = client
        .wait_until(TIMEOUT, |m| {
            keys.iter().all(|key| m["instrumented"][key]["On"].is_u64()) || m["notice"].is_object()
        })
        .await
        .unwrap();
    assert!(model["notice"].is_null(), "{model}");

    let capture = record(&mut client, |m| {
        m["capture"]["counts"]["function_enters"].as_u64() > Some(100)
    })
    .await;
    assert_eq!(capture["capture"]["counts"]["samples"], 0, "{capture}");

    client
        .intent(Intent::UninstrumentAll { addresses })
        .await
        .unwrap();
    client
        .wait_until(TIMEOUT, |m| m["instrumented"] == serde_json::json!({}))
        .await
        .unwrap();
    let capture = record(&mut client, |m| {
        m["capture"]["duration_ns"].as_u64() > Some(500_000_000)
    })
    .await;
    assert_eq!(
        capture["capture"]["counts"]["function_enters"], 0,
        "{capture}"
    );

    client.intent(Intent::Quit).await.unwrap();
    drop(client);
    let status = tokio::task::spawn_blocking(move || flambe.0.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success(), "{status}");
}

/// Issue #6: callers nobody instrumented, chosen as a range from the call
/// stack of a selected call, are traced in the next recording. Asserted on the model only.
#[tokio::test(flavor = "multi_thread")]
async fn callers_chosen_from_a_calls_stack_are_traced_in_the_next_recording() {
    let (_target, pid) = start_demo_target(&[]);
    let socket = std::env::temp_dir().join(format!("fl-e2e-stack-{}.sock", std::process::id()));
    let mut flambe = Reap(
        Command::new(env!("CARGO_BIN_EXE_flambe"))
            .args(["serve", "--attach", &pid.to_string(), "--socket"])
            .arg(&socket)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("flambe serve"),
    );
    let mut client = Client::connect(&socket, TIMEOUT).await.expect("connect");
    client
        .wait_until(TIMEOUT, |m| m["functions"]["Loaded"].is_object())
        .await
        .unwrap();

    // Only the leaf is instrumented.
    let leaf = address_of(&mut client, "flambe_probe_c").await;
    client
        .intent(Intent::Instrument { address: leaf })
        .await
        .unwrap();
    let key = key_of(&mut client, leaf).await;
    client
        .wait_until(TIMEOUT, |m| m["instrumented"][&key]["On"].is_u64())
        .await
        .unwrap();
    let capture = record(&mut client, |m| {
        m["capture"]["counts"]["function_enters"].as_u64() > Some(100)
    })
    .await;

    // A call of it shows how it was reached: from `flambe_probe_b`, which
    // nobody instrumented.
    let worker = worker_thread(&capture);
    let stack = select_second_call(&mut client, worker).await;
    assert_eq!(stack["function"], "flambe_probe_c", "{stack}");
    let ways = stack["ways"].as_array().expect("ways");
    assert_eq!(ways.len(), 2, "one path on each thread: {stack}");
    let way = ways
        .iter()
        .position(|w| w["this_call"] == true)
        .unwrap_or_else(|| panic!("the selected call's way: {stack}"));
    let frames = &ways[way]["frames"];
    assert_eq!(frames[0]["name"], "flambe_probe_b", "{stack}");
    assert_eq!(frames[1]["name"], "flambe_probe_a", "{stack}");
    let callers: Vec<u64> = [&frames[0], &frames[1]]
        .map(|f| {
            f["address"]
                .as_u64()
                .unwrap_or_else(|| panic!("where it starts is known: {stack}"))
        })
        .into();

    // Both chosen from the stack as one range, as the tab's `j`, `J` then `i`
    // would.
    client
        .intent(tui::Intent::Focus {
            pane: tui::model::Pane::CallStack,
        })
        .await
        .unwrap();
    for (frame, extend) in [(0, false), (1, true)] {
        client
            .intent(Intent::SelectFrame {
                stack: way,
                frame,
                extend,
            })
            .await
            .unwrap();
    }
    let model = client
        .wait_until(TIMEOUT, |m| {
            m["call_stack"]["selected"] == serde_json::json!({"stack": way, "frame": 1})
        })
        .await
        .unwrap();
    assert_eq!(
        model["call_stack"]["anchor"],
        serde_json::json!({"stack": way, "frame": 0}),
        "the range began at b: {model}"
    );
    client
        .intent(Intent::InstrumentAll {
            addresses: callers.clone(),
        })
        .await
        .unwrap();
    let keys = keys_of(&mut client, &callers).await;
    let model = client
        .wait_until(TIMEOUT, |m| {
            keys.iter().all(|key| m["instrumented"][key]["On"].is_u64()) || m["notice"].is_object()
        })
        .await
        .unwrap();
    assert!(model["notice"].is_null(), "{model}");
    assert_eq!(model["tab"], "CallStack", "{model}");

    // The next recording has their calls: a's are now the outermost, reached
    // from code nobody instrumented, and b's and the leaf's are made inside
    // them.
    let capture = record(&mut client, |m| {
        m["capture"]["counts"]["function_enters"].as_u64() > Some(100)
    })
    .await;
    let worker = worker_thread(&capture);
    let stack = select_second_call(&mut client, worker).await;
    assert_eq!(stack["function"], "flambe_probe_a", "{stack}");
    assert_eq!(
        stack["ways"][0]["frames"][0]["name"], "demo_target::work",
        "{stack}"
    );

    client.intent(Intent::Quit).await.unwrap();
    drop(client);
    let status = tokio::task::spawn_blocking(move || flambe.0.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success(), "{status}");
}

/// The address of the function named `name`, as the browser's filter selects
/// it.
async fn address_of(client: &mut Client, name: &str) -> u64 {
    client
        .intent(Intent::SetFilter { text: name.into() })
        .await
        .unwrap();
    let model = client
        .wait_until(TIMEOUT, |m| {
            m["browser"]["shown_for"] == name && m["browser"]["partial"] == false
        })
        .await
        .unwrap();
    model["browser"]["selected"]
        .as_u64()
        .unwrap_or_else(|| panic!("the filter selects {name}: {model}"))
}

/// The instrumented set's key for the function at `address` in the
/// executable: `module+0xoffset`, from the browser's list and its base.
async fn key_of(client: &mut Client, address: u64) -> String {
    keys_of(client, &[address]).await.remove(0)
}

/// [`key_of`] for each of `addresses`.
async fn keys_of(client: &mut Client, addresses: &[u64]) -> Vec<String> {
    let model = client.state().await.unwrap();
    let list = &model["functions"]["Loaded"];
    let module = list["module"].as_str().expect("the functions are loaded");
    let base = list["base"].as_u64().expect("the list's base");
    addresses
        .iter()
        .map(|address| format!("{module}+{:#x}", address - base))
        .collect()
}

/// The demo's thread named `worker`, in a model's capture.
fn worker_thread(model: &serde_json::Value) -> u32 {
    model["capture"]["thread_names"]
        .as_object()
        .and_then(|names| names.iter().find(|(_, name)| *name == "worker"))
        .and_then(|(tid, _)| tid.parse().ok())
        .unwrap_or_else(|| panic!("a thread named worker: {model}"))
}

/// Select the second outermost call on `thread`, and return how it was
/// reached. The second, as the first may have begun before the capture.
async fn select_second_call(client: &mut Client, thread: u32) -> serde_json::Value {
    client
        .intent(Intent::SelectCall {
            thread,
            depth: 0,
            index: 1,
            viewport: None,
        })
        .await
        .unwrap();
    let call = serde_json::json!({"thread": thread, "depth": 0, "index": 1});
    let model = client
        .wait_until(TIMEOUT, |m| m["selected"] == call)
        .await
        .unwrap();
    model["call_stack"].clone()
}

/// Record until `enough`, freeze, and return the model with the frozen capture.
async fn record(
    client: &mut Client,
    enough: impl Fn(&serde_json::Value) -> bool,
) -> serde_json::Value {
    client.intent(Intent::ToggleRecording).await.unwrap();
    client
        .wait_until(TIMEOUT, |m| phase_is("Recording")(m) && enough(m))
        .await
        .unwrap();
    client.intent(Intent::ToggleRecording).await.unwrap();
    client
        .wait_until(TIMEOUT, |m| {
            phase_is("Idle")(m) && m["capture"]["frozen"] == true
        })
        .await
        .unwrap()
}

/// Issue #40: frida-core writes its helper and agent, ~47 MB, into a directory
/// that only its close at exit removes. Flambé names the directory after its
/// own pid, so it removes those of Flambés that are gone when it attaches, and
/// leaves those of other Frida tools. A SIGHUP, as a closed terminal sends,
/// quits it cleanly, so its own goes too.
#[tokio::test(flavor = "multi_thread")]
async fn the_helpers_directory_is_named_for_flambe_and_goes_with_it() {
    // NOTE: as root frida-core makes its directories under /private/var/root,
    // not under XDG_CACHE_HOME, so the test's own cache would never be used.
    // CI runs the tests as root, since Frida cannot attach unprivileged on the
    // hosted runner.
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("SKIPPED: as root frida-core ignores XDG_CACHE_HOME");
        return;
    }
    let (_target, pid) = start_demo_target(&[]);
    let cache = Cache::isolated("sweep");
    // NOTE: macOS's pids stop at 99998, so no Flambé is running as 99999.
    let stale = cache.frida().join("flambe-99999");
    std::fs::create_dir(&stale).unwrap();
    std::fs::write(stale.join("frida-helper"), b"stale").unwrap();
    let other = "frida-0b9dd638f8be3e6addaa4065c4c6a92f".to_string();
    std::fs::create_dir(cache.frida().join(&other)).unwrap();

    let socket = std::env::temp_dir().join(format!("fl-e2e-cache-{}.sock", std::process::id()));
    let mut flambe = Reap(
        Command::new(env!("CARGO_BIN_EXE_flambe"))
            .args(["serve", "--attach", &pid.to_string(), "--socket"])
            .arg(&socket)
            .env("XDG_CACHE_HOME", &cache.0)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("flambe serve"),
    );

    let mut client = Client::connect(&socket, TIMEOUT).await.expect("connect");
    let model = client
        .wait_until(TIMEOUT, |m| phase_is("Idle")(m) || m["notice"].is_object())
        .await
        .unwrap();
    assert!(phase_is("Idle")(&model), "the attach failed: {model}");

    let own = format!("flambe-{}", flambe.0.id());
    cache.wait_for(&[own.clone(), other.clone()]).await;
    assert!(
        cache.frida().join(&own).join("frida-helper").is_file(),
        "no helper in {own}"
    );

    drop(client);
    let status = Command::new("/bin/kill")
        .args(["-HUP", &flambe.0.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let status = tokio::task::spawn_blocking(move || flambe.0.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success(), "{status}");
    assert_eq!(cache.dirs(), [other]);
}

/// Issue #2: a `frida-helper` that outlived Flambé held its inherited stdout, so
/// `flambe serve | anything` never finished. Flambé never writes to stdout, so
/// the pipe reaches EOF exactly when nothing that inherited it is left alive.
#[tokio::test(flavor = "multi_thread")]
async fn no_frida_helper_holds_flambes_stdout_after_it_quits() {
    let (_target, pid) = start_demo_target(&[]);
    let socket = std::env::temp_dir().join(format!("fl-e2e-pipe-{}.sock", std::process::id()));
    let mut flambe = Reap(
        Command::new(env!("CARGO_BIN_EXE_flambe"))
            .args(["serve", "--attach", &pid.to_string(), "--socket"])
            .arg(&socket)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("flambe serve"),
    );
    let mut stdout = flambe.0.stdout.take().unwrap();

    let mut client = Client::connect(&socket, TIMEOUT).await.expect("connect");
    let model = client
        .wait_until(TIMEOUT, |m| phase_is("Idle")(m) || m["notice"].is_object())
        .await
        .unwrap();
    assert!(phase_is("Idle")(&model), "the attach failed: {model}");

    client.intent(Intent::Quit).await.unwrap();
    drop(client);
    let status = tokio::task::spawn_blocking(move || flambe.0.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success(), "{status}");

    // NOTE: a plain thread, not `spawn_blocking`: if the pipe never closes the
    // read never returns, and the runtime would wait for it on shutdown, turning
    // this failure into a hang.
    let (eof, at_eof) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = eof.send(std::io::Read::read_to_end(&mut stdout, &mut Vec::new()));
    });
    at_eof
        .recv_timeout(Duration::from_secs(5))
        .expect("flambe's stdout never closed: a frida-helper outlived it")
        .unwrap();
}

/// Record, do `to_target` to the target mid-capture, and expect Flambé to end
/// the session on its own with a notice containing `expect`, keep the capture,
/// and still quit promptly.
///
/// With `orphans_helper`, Flambé is expected to leave its `frida-helper`
/// behind, and the test reaps it. Either way the helper's directory goes with
/// Flambé (issue #40).
async fn the_session_survives_the_target(
    to_target: impl FnOnce(&mut Child),
    expect: &str,
    orphans_helper: bool,
) {
    let (mut target, pid) = start_demo_target(&[]);
    let socket = std::env::temp_dir().join(format!(
        "fl-e2e-lost-{}-{}.sock",
        std::process::id(),
        expect.len()
    ));
    let cache = Cache::isolated(&format!("lost-{}", expect.len()));
    let mut flambe = Reap(
        Command::new(env!("CARGO_BIN_EXE_flambe"))
            .args(["serve", "--attach", &pid.to_string(), "--socket"])
            .arg(&socket)
            .env("XDG_CACHE_HOME", &cache.0)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("flambe serve"),
    );

    let mut client = Client::connect(&socket, TIMEOUT).await.expect("connect");
    let model = client
        .wait_until(TIMEOUT, |m| phase_is("Idle")(m) || m["notice"].is_object())
        .await
        .unwrap();
    assert!(phase_is("Idle")(&model), "the attach failed: {model}");

    client.intent(Intent::ToggleRecording).await.unwrap();
    client
        .wait_until(TIMEOUT, |m| {
            m["capture"]["counts"]["thread_switches"].as_u64() > Some(200)
        })
        .await
        .unwrap();

    to_target(&mut target.0);

    let model = client
        .wait_until(TIMEOUT, phase_is("Detached"))
        .await
        .unwrap();
    let notice = model["notice"]["message"].as_str().unwrap_or_default();
    assert!(notice.contains(expect), "{model}");
    assert_eq!(model["capture"]["frozen"], true, "{model}");
    assert!(
        model["capture"]["counts"]["thread_switches"].as_u64() > Some(200),
        "{model}"
    );

    let helpers = Command::new("/usr/bin/pgrep")
        .args(["-P", &flambe.0.id().to_string(), "frida-helper"])
        .output()
        .unwrap();
    let helpers = String::from_utf8(helpers.stdout).unwrap();

    client.intent(Intent::Quit).await.unwrap();
    drop(client);

    // Poll with a deadline rather than `wait`, so a hang fails the test
    // instead of hanging it.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = flambe.0.try_wait().unwrap() {
            break status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "flambe did not exit after quit"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(status.success(), "{status}");
    assert_eq!(cache.dirs(), Vec::<String>::new());

    if orphans_helper {
        for helper in helpers.split_whitespace() {
            let _ = Command::new("/bin/kill").arg(helper).status();
        }
    }
}

/// Issue #1: the target exiting mid-capture used to wedge Flambé, so that
/// quitting hung.
#[tokio::test(flavor = "multi_thread")]
async fn the_target_exiting_mid_capture_ends_the_session() {
    the_session_survives_the_target(
        |target| {
            target.kill().unwrap();
            target.wait().unwrap();
        },
        "has exited",
        false,
    )
    .await;
}

/// A stopped target never answers, so this takes the call timeout path, with
/// the agent thread left parked in its call while Flambé quits.
#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_target_ends_the_session_after_the_call_timeout() {
    the_session_survives_the_target(
        |target| {
            let status = Command::new("/bin/kill")
                .args(["-STOP", &target.id().to_string()])
                .status()
                .unwrap();
            assert!(status.success());
        },
        "stopped answering",
        true,
    )
    .await;
}

/// The thread a timeline row is labelled with: `tid N` for an unnamed thread,
/// or `N name` for a named one.
fn lane_thread(line: &str) -> Option<u32> {
    let label = line.strip_prefix("tid ").unwrap_or(line);
    label.split_whitespace().next()?.parse().ok()
}

/// Whether a timeline row is a thread's.
fn is_lane(line: &str) -> bool {
    lane_thread(line).is_some()
}

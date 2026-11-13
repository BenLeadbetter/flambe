//! The real binary, end to end: `flambe serve` attached to the live
//! `demo-target`, driven over its socket the way a script or an agent would.
//!
//! Like the acquisition crate's integration tests this attaches to a real
//! process, so it needs whatever those need (see the `acquisition` skill).

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use flambe_app::Intent;
use flambe_aquisition::lanes::TimeScale;
use flambe_ipc::Client;
use serde_json::Value;

const TIMEOUT: Duration = Duration::from_secs(30);

/// Kills the child however the test leaves, including by a failed assert.
struct Reap(Child);

impl Drop for Reap {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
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
    let mut child = Command::new(demo_target())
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

fn phase_is(name: &'static str) -> impl Fn(&Value) -> bool {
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
    client
        .wait_until(TIMEOUT, |m| {
            m["capture"]["counts"]["thread_switches"].as_u64() > Some(200)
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
    // NOTE: two busy threads polled at 1 kHz; the freeze can only add more.
    assert!(
        model["capture"]["counts"]["thread_switches"].as_u64() > Some(200),
        "{model}"
    );
    assert!(model["capture"]["threads"].as_u64() >= Some(2), "{model}");

    let screen = client.screen(120, 30).await.unwrap();
    assert!(screen.text.contains("Recording: OFF"), "{}", screen.text);
    assert!(
        screen.text.contains("tid "),
        "no thread lanes:\n{}",
        screen.text
    );
    assert!(screen.lane_columns > 0);

    // A remote cursor move lands on the model, as an arrow key's does.
    client
        .intent(Intent::MoveCursor {
            by: 5,
            columns: screen.lane_columns,
            extend: false,
        })
        .await
        .unwrap();
    client
        .wait_until(TIMEOUT, |m| m["cursor"].is_u64())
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
/// time, and a selection made by remote control is whole columns of the same
/// scale the lanes are drawn with.
#[tokio::test(flavor = "multi_thread")]
async fn the_lanes_show_a_sleeping_thread_and_select_whole_columns() {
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

    // NOTE: wait on the capture's own clock, not the test's: 1.2 s is three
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
    let lanes: Vec<&str> = screen
        .text
        .lines()
        .filter(|l| l.starts_with("tid "))
        .collect();
    assert_eq!(lanes.len(), 3, "{}", screen.text);
    // NOTE: a share, not an exact count: a column straddling a transition is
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

    // The first press puts the cursor at column 0; then 10 right, then drag 20.
    let columns = screen.lane_columns;
    for (by, extend) in [(1, false), (10, false), (20, true)] {
        client
            .intent(Intent::MoveCursor {
                by,
                columns,
                extend,
            })
            .await
            .unwrap();
    }
    let span = &model["capture"]["span"];
    let scale = TimeScale::new(
        (span[0].as_u64().unwrap(), span[1].as_u64().unwrap()),
        columns,
    )
    .unwrap();
    let (from, to) = (scale.start_of(10), scale.end_of(30));
    let model = client
        .wait_until(TIMEOUT, |m| m["anchor"].is_u64())
        .await
        .unwrap();
    assert_eq!(model["anchor"], from, "{model}");
    assert_eq!(model["cursor"], scale.start_of(30), "{model}");
    // NOTE: the window ends at the end of the cursor's column, not its start,
    // so the column under the cursor is selected.
    assert_eq!(
        model["window"]["range"],
        serde_json::json!([from, to]),
        "{model}"
    );

    let screen = client.screen(120, 30).await.unwrap();
    let marker = screen
        .text
        .lines()
        // NOTE: the ruler's row, not a browser row beside the lanes with a
        // generic like `Vec<T>` in it.
        .find(|l| l.trim_start().starts_with('<'))
        .unwrap_or_else(|| panic!("no selection marker:\n{}", screen.text));
    let (left, right) = (marker.find('<').unwrap(), marker.find('>').unwrap());
    // NOTE: byte offsets, which are columns here: the marker line is ASCII.
    assert_eq!(right - left, 20, "21 columns, 10 to 30:\n{}", screen.text);
    assert!(screen.text.contains("selected "), "{}", screen.text);

    client.intent(Intent::ClearSelection).await.unwrap();
    let model = client
        .wait_until(TIMEOUT, |m| m["anchor"].is_null())
        .await
        .unwrap();
    assert!(model["window"]["range"].is_null(), "{model}");
    assert_eq!(model["cursor"], scale.start_of(30), "the cursor stays");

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
        .wait_until(TIMEOUT, |m| m["browser"]["filter"] == "flambe_probe_a")
        .await
        .unwrap();
    let address = model["browser"]["selected"]
        .as_u64()
        .unwrap_or_else(|| panic!("the filter selects the function: {model}"));

    client.intent(Intent::Instrument { address }).await.unwrap();
    let key = address.to_string();
    let model = client
        .wait_until(TIMEOUT, |m| {
            m["instrumented"][&key]["On"].is_u64() || m["notice"].is_object()
        })
        .await
        .unwrap();
    assert!(model["notice"].is_null(), "{model}");

    // Its calls are recorded, and nothing is sampled.
    let capture = record(&mut client, |m| {
        m["capture"]["counts"]["function_enters"].as_u64() > Some(100)
    })
    .await;
    let counts = &capture["capture"]["counts"];
    assert_eq!(counts["samples"], 0, "{capture}");
    assert!(counts["thread_switches"].as_u64() > Some(0), "{capture}");
    assert!(counts["function_exits"].as_u64() > Some(100), "{capture}");

    // Taken out, it stops reporting.
    client
        .intent(Intent::Uninstrument { address })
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

/// Record until `enough`, freeze, and return the model with the frozen capture.
async fn record(client: &mut Client, enough: impl Fn(&Value) -> bool) -> Value {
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
/// behind, and the test reaps it.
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

    // NOTE: poll with a deadline rather than `wait`, so a hang fails the test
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

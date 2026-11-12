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

/// Start the demo target and read the pid it announces.
fn start_demo_target() -> (Reap, u32) {
    let mut child = Command::new(demo_target())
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
    let (_target, pid) = start_demo_target();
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
            m["capture"]["counts"]["samples"].as_u64() > Some(200)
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
    // NOTE: two busy threads at 1 kHz; the freeze can only add samples.
    assert!(
        model["capture"]["counts"]["samples"].as_u64() > Some(200),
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

/// Issue #2: a `frida-helper` that outlived Flambé held its inherited stdout, so
/// `flambe serve | anything` never finished. Flambé never writes to stdout, so
/// the pipe reaches EOF exactly when nothing that inherited it is left alive.
#[tokio::test(flavor = "multi_thread")]
async fn no_frida_helper_holds_flambes_stdout_after_it_quits() {
    let (_target, pid) = start_demo_target();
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

/// Issue #1: the target exiting mid-capture used to wedge Flambé, so quitting
/// hung. Quitting must still exit, and promptly.
#[tokio::test(flavor = "multi_thread")]
async fn quit_exits_after_the_target_dies_mid_capture() {
    let (mut target, pid) = start_demo_target();
    let socket = std::env::temp_dir().join(format!("fl-e2e-died-{}.sock", std::process::id()));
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
            m["capture"]["counts"]["samples"].as_u64() > Some(200)
        })
        .await
        .unwrap();

    target.0.kill().unwrap();
    target.0.wait().unwrap();
    // NOTE: the hang needs a poll to reach the dead target before the quit
    // does, as it would while a user switches windows. Give it a second of
    // polling; noticing the death and saying so is fine too.
    let _ = client
        .wait_until(Duration::from_secs(1), |m| m["notice"].is_object())
        .await;

    client.intent(Intent::Quit).await.unwrap();
    drop(client);

    // NOTE: poll with a deadline rather than `wait`, so the hang this guards
    // against fails the test instead of hanging it.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = flambe.0.try_wait().unwrap() {
            break status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "flambe did not exit after quit; the target's death wedged it"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(status.success(), "{status}");
}

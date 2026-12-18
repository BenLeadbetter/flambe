//! Launch mode, end to end: `flambe serve` with no process, told over its
//! socket to launch `demo-target`, the way a script or an agent would
//! (issues #15 and #17).
//!
//! Like the acquisition crate's integration tests this runs a real process
//! under Frida, so it needs whatever those need (see the `flambe-acquisition`
//! skill).

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use flambe_core as core;
use flambe_remote as remote;
use flambe_tui as tui;

use core::Intent;
use remote::Client;

const TIMEOUT: Duration = Duration::from_secs(30);

/// Calls each of the demo's two threads makes in a short run.
const CALLS: u64 = 500;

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

fn phase_is(name: &'static str) -> impl Fn(&serde_json::Value) -> bool {
    move |m| m["phase"] == name || m["phase"].get(name).is_some()
}

/// `flambe serve` with no process, and a client of it.
async fn serve(tag: &str) -> (Reap, Client) {
    // NOTE: macOS caps a socket's path at 104 bytes, so the name is short.
    let socket = std::env::temp_dir().join(format!("fl-l-{tag}-{}.sock", std::process::id()));
    let flambe = Reap(
        Command::new(env!("CARGO_BIN_EXE_flambe"))
            .args(["serve", "--socket"])
            .arg(&socket)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("flambe serve"),
    );
    let client = Client::connect(&socket, TIMEOUT).await.expect("connect");
    (flambe, client)
}

/// Set the demo, with `args`, as the program to launch, and wait for its
/// functions to be read from disk.
async fn set_demo(client: &mut Client, args: &[&str]) {
    client
        .intent(Intent::SetLaunch {
            program: demo_target().to_str().expect("a UTF-8 path").into(),
            args: args.iter().map(|a| a.to_string()).collect(),
            cwd: None,
            env: vec![],
        })
        .await
        .unwrap();
    let model = client
        .wait_until(TIMEOUT, |m| {
            m["functions"]["Loaded"].is_object() || m["notice"].is_object()
        })
        .await
        .unwrap();
    assert!(model["notice"].is_null(), "{model}");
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

/// The instrumented set's key for each of `names`: `module+0xoffset`.
async fn keys_of(client: &mut Client, names: &[&str]) -> Vec<String> {
    let mut addresses = Vec::new();
    for name in names {
        addresses.push(address_of(client, name).await);
    }
    let model = client.state().await.unwrap();
    let list = &model["functions"]["Loaded"];
    let module = list["module"].as_str().expect("the functions are loaded");
    let base = list["base"].as_u64().expect("the list's base");
    addresses
        .iter()
        .map(|address| format!("{module}+{:#x}", address - base))
        .collect()
}

/// Instrument the functions named `names`, by their addresses as the browser
/// lists them, and wait until each is in the set as `state`.
async fn instrument(client: &mut Client, names: &[&str], state: &str) -> Vec<String> {
    let mut addresses = Vec::new();
    for name in names {
        addresses.push(address_of(client, name).await);
    }
    let keys = keys_of(client, names).await;
    client
        .intent(Intent::InstrumentAll { addresses })
        .await
        .unwrap();
    let model = client
        .wait_until(TIMEOUT, |m| {
            let set = &m["instrumented"];
            keys.iter()
                .all(|k| set[k] == state || set[k].get(state).is_some())
                || m["notice"].is_object()
        })
        .await
        .unwrap();
    assert!(model["notice"].is_null(), "{model}");
    keys
}

/// Launch, and wait for the run to end.
async fn run_to_exit(client: &mut Client) -> serde_json::Value {
    client.intent(Intent::Launch).await.unwrap();
    client
        .wait_until(TIMEOUT, |m| {
            phase_is("Exited")(m) || phase_is("Detached")(m) && m["notice"].is_object()
        })
        .await
        .unwrap()
}

/// Quit, and expect Flambé to exit promptly and cleanly.
async fn quit(mut flambe: Reap, mut client: Client) {
    client.intent(Intent::Quit).await.unwrap();
    drop(client);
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
}

/// Whether `pid` is a process that has not ended. A zombie has ended: its
/// parent is frida-helper, which reaps it when it gets round to it.
fn is_live(pid: u64) -> bool {
    let output = Command::new("/bin/ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .expect("ps");
    let stat = String::from_utf8_lossy(&output.stdout);
    !stat.trim().is_empty() && !stat.trim().starts_with('Z')
}

/// Wait until `pid` has ended.
async fn wait_gone(pid: u64) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while is_live(pid) {
        assert!(
            std::time::Instant::now() < deadline,
            "pid {pid} is still there"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Issue #15's done-when: a short-lived program with known call counts is
/// launched, traced from its first instruction, and inspected after it exits.
#[tokio::test(flavor = "multi_thread")]
async fn a_launched_program_is_traced_from_its_first_call_to_its_exit() {
    let (flambe, mut client) = serve("run").await;
    set_demo(&mut client, &["--calls", &CALLS.to_string()]).await;
    let functions = ["flambe_probe_a", "flambe_probe_b", "flambe_probe_c"];
    let keys = instrument(&mut client, &functions, "Chosen").await;

    let model = run_to_exit(&mut client).await;
    assert!(phase_is("Exited")(&model), "{model}");
    assert!(
        model["notice"].is_null(),
        "a run ending is no error: {model}"
    );
    let capture = &model["capture"];
    assert_eq!(capture["frozen"], true, "{model}");
    assert_eq!(capture["dropped"], 0, "{model}");
    // Two threads, each making CALLS calls of a, each calling b, calling c.
    let calls = 2 * CALLS * functions.len() as u64;
    assert_eq!(capture["counts"]["function_enters"], calls, "{model}");
    assert_eq!(capture["counts"]["function_exits"], calls, "{model}");
    // The set is kept, to run it again.
    for key in &keys {
        assert_eq!(model["instrumented"][key], "Chosen", "{model}");
    }

    // What it recorded can be looked at after it has gone.
    client
        .intent(tui::Intent::Focus {
            pane: tui::model::Pane::Timeline,
        })
        .await
        .unwrap();
    let screen = client.screen(120, 30).await.unwrap();
    assert!(screen.text.contains("exited"), "{}", screen.text);

    quit(flambe, client).await;
}

/// `space` freezes a launched program's capture early and leaves it running;
/// `X` then kills it.
#[tokio::test(flavor = "multi_thread")]
async fn space_freezes_a_launched_program_early_and_kill_ends_it() {
    let (flambe, mut client) = serve("kill").await;
    set_demo(&mut client, &[]).await;
    client.intent(Intent::Launch).await.unwrap();
    client
        .wait_until(TIMEOUT, |m| {
            m["capture"]["counts"]["thread_switches"].as_u64() > Some(100)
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
    assert_eq!(model["target"]["kind"], "Launched", "{model}");
    let pid = model["target"]["pid"].as_u64().expect("a pid");
    assert!(is_live(pid), "freezing early leaves it running");

    client.intent(Intent::Kill).await.unwrap();
    let model = client
        .wait_until(TIMEOUT, phase_is("Exited"))
        .await
        .unwrap();
    assert!(model["notice"].is_null(), "{model}");
    assert_eq!(model["capture"]["frozen"], true, "{model}");
    wait_gone(pid).await;

    quit(flambe, client).await;
}

/// A launched program that exits while nothing records is seen to exit.
#[tokio::test(flavor = "multi_thread")]
async fn a_launched_program_that_exits_while_idle_is_seen_to_exit() {
    let (flambe, mut client) = serve("idle").await;
    // About a second of calls: frozen long before it ends.
    set_demo(&mut client, &["--calls", "5000"]).await;
    client.intent(Intent::Launch).await.unwrap();
    client
        .wait_until(TIMEOUT, phase_is("Recording"))
        .await
        .unwrap();
    client.intent(Intent::ToggleRecording).await.unwrap();
    client.wait_until(TIMEOUT, phase_is("Idle")).await.unwrap();

    let model = client
        .wait_until(TIMEOUT, phase_is("Exited"))
        .await
        .unwrap();
    assert!(model["notice"].is_null(), "{model}");

    quit(flambe, client).await;
}

/// Quitting kills a program Flambé launched: it is not left running on pipes
/// nobody reads.
#[tokio::test(flavor = "multi_thread")]
async fn quitting_kills_a_launched_program() {
    let (flambe, mut client) = serve("quit").await;
    set_demo(&mut client, &[]).await;
    client.intent(Intent::Launch).await.unwrap();
    let model = client
        .wait_until(TIMEOUT, phase_is("Recording"))
        .await
        .unwrap();
    let pid = model["target"]["pid"].as_u64().expect("a pid");

    quit(flambe, client).await;
    wait_gone(pid).await;
}

/// Issue #17's done-when: a set chosen in one run is on the next from its
/// first instruction. A function is kept by where it is in its module, so the
/// set survives ASLR moving everything between runs.
#[tokio::test(flavor = "multi_thread")]
async fn the_instrumented_set_carries_across_relaunches() {
    let (flambe, mut client) = serve("again").await;

    // Run 1 runs until it is killed, and the set is chosen while it runs.
    set_demo(&mut client, &[]).await;
    client.intent(Intent::Launch).await.unwrap();
    let first = client
        .wait_until(TIMEOUT, phase_is("Recording"))
        .await
        .unwrap();
    let first_pid = first["target"]["pid"].as_u64().expect("a pid");
    let keys = instrument(&mut client, &["flambe_probe_a", "flambe_probe_c"], "On").await;
    client.intent(Intent::Kill).await.unwrap();
    let model = client
        .wait_until(TIMEOUT, phase_is("Exited"))
        .await
        .unwrap();
    for key in &keys {
        assert_eq!(model["instrumented"][key], "Chosen", "kept: {model}");
    }

    // Run 2, of the same program, is short and counted.
    set_demo(&mut client, &["--calls", &CALLS.to_string()]).await;
    let model = run_to_exit(&mut client).await;
    assert!(phase_is("Exited")(&model), "{model}");
    assert!(model["notice"].is_null(), "{model}");
    let second_pid = model["phase"]["Exited"]["pid"].as_u64().expect("a pid");
    assert_ne!(first_pid, second_pid, "a new process");
    // Every call of a and of c, by both threads, from the first.
    let calls = 2 * CALLS * keys.len() as u64;
    assert_eq!(
        model["capture"]["counts"]["function_enters"], calls,
        "{model}"
    );
    assert_eq!(model["capture"]["dropped"], 0, "{model}");
    for key in &keys {
        assert_eq!(model["instrumented"][key], "Chosen", "{model}");
    }

    quit(flambe, client).await;
}

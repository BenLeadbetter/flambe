//! `flambe mcp`, end to end, as an agent's MCP client sees it: JSON-RPC over
//! the child's stdin and stdout, with a headless Flambé it starts itself,
//! attached to the live `demo-target`.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use serde_json::{Value, json};

const TIMEOUT: Duration = Duration::from_secs(30);

/// Kills the child however the test leaves, including by a failed assert.
struct Reap(Child);

impl Drop for Reap {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_demo_target() -> (Reap, u32) {
    let flambe = PathBuf::from(env!("CARGO_BIN_EXE_flambe"));
    let path = flambe
        .parent()
        .unwrap()
        .join("examples")
        .join("demo-target");
    let mut child = Command::new(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("demo-target; run `cargo build --examples`");
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let pid = line.trim().strip_prefix("pid=").unwrap().parse().unwrap();
    (Reap(child), pid)
}

/// A JSON-RPC session over a child's stdio, one message per line.
struct Session {
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
    next_id: u64,
}

impl Session {
    fn new(child: &mut Child) -> Session {
        let stdout = child.stdout.take().unwrap();
        let (send, lines) = mpsc::channel();
        // A thread, so a reply that never comes is a timeout and not a
        // hung test.
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        Session {
            stdin: child.stdin.take(),
            lines,
            next_id: 1,
        }
    }

    fn send(&mut self, message: Value) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    }

    /// Send a request and return its `result`, skipping notifications.
    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let line = self
                .lines
                .recv_timeout(TIMEOUT)
                .unwrap_or_else(|e| panic!("no reply to {method}: {e}"));
            let reply: Value = serde_json::from_str(&line)
                .unwrap_or_else(|e| panic!("not JSON on stdout ({e}): {line}"));
            if reply["id"] == id {
                assert!(reply["error"].is_null(), "{method} failed: {reply}");
                return reply["result"].clone();
            }
        }
    }

    /// Call a tool; the text of its result, failing on a tool error.
    fn call(&mut self, name: &str, arguments: Value) -> String {
        let result = self.request("tools/call", json!({"name": name, "arguments": arguments}));
        assert_ne!(result["isError"], true, "{name} failed: {result}");
        result["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{name} returned no text: {result}"))
            .to_string()
    }
}

#[test]
fn an_agent_records_and_freezes_a_live_process_over_mcp() {
    let (_target, pid) = start_demo_target();
    let mut mcp = Reap(
        Command::new(env!("CARGO_BIN_EXE_flambe"))
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("flambe mcp"),
    );
    let mut session = Session::new(&mut mcp.0);

    let init = session.request(
        "initialize",
        json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "flambe-test", "version": "0"},
        }),
    );
    assert_eq!(init["serverInfo"]["name"], "flambe", "{init}");
    assert!(
        init["instructions"]
            .as_str()
            .is_some_and(|s| s.contains("ToggleRecording"))
    );
    session.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));

    let tools = session.request("tools/list", json!({}));
    let names: Vec<&str> = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for name in ["intent", "state", "screen", "wait_for"] {
        assert!(names.contains(&name), "{name} missing from {names:?}");
    }
    // The intent's schema is derived from `Intent`, so every key binding is in it.
    let schemas = tools.to_string();
    for intent in ["ToggleRecording", "SelectCall"] {
        assert!(schemas.contains(intent), "{intent} missing from {schemas}");
    }

    session.call("intent", json!({"intent": {"Attach": {"pid": pid}}}));
    let model: Value = serde_json::from_str(
        &session.call("wait_for", json!({"phase": "Idle", "timeout_ms": 20_000})),
    )
    .unwrap();
    assert_eq!(model["target"]["pid"], pid);

    session.call("intent", json!({"intent": "ToggleRecording"}));
    session.call("wait_for", json!({"phase": "Recording"}));
    std::thread::sleep(Duration::from_millis(300));
    session.call("intent", json!({"intent": "ToggleRecording"}));
    let model: Value =
        serde_json::from_str(&session.call("wait_for", json!({"phase": "Idle"}))).unwrap();
    assert_eq!(model["capture"]["frozen"], true, "{model}");
    // Two busy threads polled for at least 300 ms, so the poller ran. 1 kHz
    // would give 600 or more, but a 1 ms sleep lasts about 4 ms on the hosted
    // CI runner, a VM, so it polls at about 240 Hz there.
    assert!(
        model["capture"]["counts"]["thread_switches"].as_u64() > Some(100),
        "{model}"
    );

    let screen = session.call("screen", json!({"width": 120, "height": 30}));
    assert!(screen.contains("Recording: OFF"), "{screen}");

    // A bad intent is a tool error the agent can read, not a dead server.
    let bad = session.request(
        "tools/call",
        json!({"name": "intent", "arguments": {"intent": "Detached"}}),
    );
    let refused = bad["isError"] == true || bad.get("content").is_none();
    assert!(refused, "{bad}");
    session.call("state", json!({}));

    // The client hanging up stops `flambe mcp`, which stops its `flambe serve`.
    drop(session.stdin.take());
    let status = mcp.0.wait().unwrap();
    assert!(status.success(), "{status}");
}

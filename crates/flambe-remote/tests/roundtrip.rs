//! A real server over a real store, a real client over a real socket, and a
//! scripted session underneath: everything but the process and the terminal.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use flambe_acquisition as acquisition;
use flambe_app as app;
use flambe_core as core;
use flambe_remote as remote;

use remote::{Client, Screen, Server};

const TIMEOUT: Duration = Duration::from_secs(5);

fn fake_store() -> app::Store {
    // NOTE: the executor is process-global; only the first call wins.
    let _ = uniflow::any_spawner::Executor::init_tokio();
    let script = (0..3)
        .map(|i| acquisition::testing::Scripted::ThreadState {
            thread: 259,
            timestamp: 1_000 + i * 1_000,
            state: core::RunState::Running,
        })
        .collect::<Vec<_>>();
    let acquisition = app::Acquisition::spawn(Arc::new(move |_pid| {
        Ok(acquisition::testing::session_with(script.clone(), 0))
    }))
    .expect("acquisition thread");
    app::store(app::Deps::new(acquisition))
}

/// A socket path unique to this test. Short, because macOS caps a socket path
/// at 104 bytes.
fn socket(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("fl-{}-{name}.sock", std::process::id()))
}

/// Serve `store`, with a renderer that just names the phase: the real one is
/// the TUI's, which this crate does not depend on.
fn serve(store: &app::Store, path: &Path) -> Server {
    Server::bind(
        path,
        store.reader(),
        store
            .context()
            .map(|intent: core::Intent| app::Action::from(intent)),
        Arc::new(|model, width, height| Screen {
            text: format!("{:?} at {width}x{height}", model.phase),
        }),
    )
    .expect("bind")
}

fn phase_is(name: &'static str) -> impl Fn(&serde_json::Value) -> bool {
    move |m| m["phase"] == name || m["phase"].get(name).is_some()
}

#[tokio::test(flavor = "multi_thread")]
async fn attach_record_and_freeze_by_remote_control() {
    let store = fake_store();
    let path = socket("record");
    let _server = serve(&store, &path);
    let mut client = Client::connect(&path, TIMEOUT).await.unwrap();

    client
        .intent(core::Intent::Attach { pid: 4242 })
        .await
        .unwrap();
    let model = client.wait_until(TIMEOUT, phase_is("Idle")).await.unwrap();
    assert_eq!(model["target"]["pid"], 4242);

    client.intent(core::Intent::ToggleRecording).await.unwrap();
    client
        .wait_until(TIMEOUT, |m| m["capture"]["generation"].as_u64() >= Some(2))
        .await
        .unwrap();
    client.intent(core::Intent::ToggleRecording).await.unwrap();
    let model = client
        .wait_until(TIMEOUT, |m| {
            phase_is("Idle")(m) && m["capture"]["frozen"] == true
        })
        .await
        .unwrap();
    assert_eq!(model["capture"]["counts"]["thread_switches"], 3);

    let screen = client.screen(80, 24).await.unwrap();
    assert_eq!(screen.text, "Idle at 80x24");

    client.intent(core::Intent::Quit).await.unwrap();
    let model = client
        .wait_until(TIMEOUT, |m| {
            m["quitting"] == true && m["phase"] == "Detached"
        })
        .await
        .unwrap();
    if !model["target"].is_null() {
        assert_eq!(model["target"]["pid"], 4242, "{model}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_socket_is_private_replaces_a_stale_one_and_goes_when_dropped() {
    use std::os::unix::fs::PermissionsExt;

    let store = fake_store();
    let path = socket("bind");
    // A stale socket file, as a crashed Flambé leaves behind.
    drop(std::os::unix::net::UnixListener::bind(&path).unwrap());

    let server = serve(&store, &path);
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);

    let in_use = Server::bind(
        &path,
        store.reader(),
        store
            .context()
            .map(|intent: core::Intent| app::Action::from(intent)),
        Arc::new(|_, _, _| Screen {
            text: String::new(),
        }),
    )
    .err()
    .expect("a second server");
    assert_eq!(in_use.kind(), std::io::ErrorKind::AddrInUse);

    drop(server);
    assert!(!path.exists());
}

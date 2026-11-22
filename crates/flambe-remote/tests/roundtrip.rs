//! A real server over a real store, a real client over a real socket, and a
//! scripted session underneath: everything but the process and the terminal.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use flambe_remote::{Client, Screen, Server};

const TIMEOUT: Duration = Duration::from_secs(5);

fn fake_store() -> flambe_app::Store {
    // NOTE: the executor is process-global; only the first call wins.
    let _ = uniflow::any_spawner::Executor::init_tokio();
    let script = (0..3)
        .map(|i| flambe_aquisition::testing::Scripted::ThreadState {
            thread: 259,
            timestamp: 1_000 + i * 1_000,
            state: flambe_aquisition::RunState::Running,
        })
        .collect::<Vec<_>>();
    let acquisition = flambe_app::Acquisition::spawn(Arc::new(move |_pid| {
        Ok(flambe_aquisition::testing::session_with(script.clone(), 0))
    }))
    .expect("acquisition thread");
    flambe_app::store(flambe_app::Deps::new(acquisition))
}

/// A socket path unique to this test. Short, because macOS caps a socket path
/// at 104 bytes.
fn socket(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("fl-{}-{name}.sock", std::process::id()))
}

/// Serve `store`, with a renderer that just names the phase: the real one is
/// the TUI's, which this crate does not depend on.
fn serve(store: &flambe_app::Store, path: &Path) -> Server {
    Server::bind(
        path,
        store.reader(),
        store.context().map(flambe_app::Action::from),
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
        .intent(flambe_app::Intent::Attach { pid: 4242 })
        .await
        .unwrap();
    let model = client.wait_until(TIMEOUT, phase_is("Idle")).await.unwrap();
    assert_eq!(model["target"]["pid"], 4242);

    client
        .intent(flambe_app::Intent::ToggleRecording)
        .await
        .unwrap();
    client
        .wait_until(TIMEOUT, |m| m["capture"]["generation"].as_u64() >= Some(2))
        .await
        .unwrap();
    client
        .intent(flambe_app::Intent::ToggleRecording)
        .await
        .unwrap();
    let model = client
        .wait_until(TIMEOUT, |m| {
            phase_is("Idle")(m) && m["capture"]["frozen"] == true
        })
        .await
        .unwrap();
    assert_eq!(model["capture"]["counts"]["thread_switches"], 3);

    let screen = client.screen(80, 24).await.unwrap();
    assert_eq!(screen.text, "Idle at 80x24");

    client.intent(flambe_app::Intent::Quit).await.unwrap();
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

//! `flambe mcp`: remote control as MCP tools, for an agent.
//!
//! MCP (the Model Context Protocol) is how an AI client discovers and calls
//! tools a program offers. The client starts `flambe mcp` as a child and
//! speaks JSON-RPC over its stdin and stdout.
//!
//! This is a thin adapter over the `flambe-remote` socket, not a second way into
//! the store. Each tool is one or two [`Client`](flambe_remote::Client) calls,
//! and the arguments and results are the same derived JSON the socket speaks: a
//! `Request` (an application intent or a TUI one) in, the state out. Without `--socket` it starts a headless
//! `flambe serve` of its own and stops it on exit; with one, it drives a Flambé
//! that is already running, such as a TUI started with `FLAMBE_REMOTE`.
//!
//! NOTE: stdout is the MCP channel here. Logging goes to the file and the
//! unified log as everywhere else, and nothing else may write to stdout.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use rmcp::handler::server::wrapper::Parameters;

use flambe_core as core;
use flambe_remote as remote;
use flambe_tui as tui;

/// How long to wait for a Flambé to start listening, or to exit when told to.
const STARTUP: Duration = Duration::from_secs(10);

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct IntentArgs {
    /// What to ask for, as the user would by a keypress.
    pub intent: tui::Request,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct ScreenArgs {
    /// Terminal width in columns. Defaults to 120.
    pub width: Option<u16>,
    /// Terminal height in rows. Defaults to 40.
    pub height: Option<u16>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct WaitArgs {
    /// The phase to wait for: Detached, Attaching, Launching, Idle, Starting,
    /// Recording, Freezing, Killing, Detaching or Exited (a launched program
    /// has ended).
    pub phase: String,
    /// Give up after this long. Defaults to 10000.
    pub timeout_ms: Option<u64>,
}

/// The MCP server. Cloned per request by rmcp, so the connection is shared.
#[derive(Clone)]
pub struct Tools {
    client: Arc<tokio::sync::Mutex<remote::Client>>,
}

#[rmcp::tool_router]
impl Tools {
    #[rmcp::tool(
        description = "Send an intent to Flambé: what a keypress would. Returns at once; use `wait_for` or `state` to see the effect."
    )]
    async fn intent(&self, Parameters(args): Parameters<IntentArgs>) -> Result<String, String> {
        tracing::info!(intent = ?args.intent, "mcp intent");
        let mut client = self.client.lock().await;
        client
            .intent(args.intent)
            .await
            .map_err(|e| e.to_string())?;
        Ok("sent".to_string())
    }

    #[rmcp::tool(
        description = "The whole application model as JSON: phase, target process, the capture's summary (event counts, threads, duration, dropped events), the pane with the key `focus`, the `selected` call in the flame chart (`thread`, `depth`, `index`), the symbol browser (`functions` count, `browser.filter`, `browser.only_instrumented` (only the instrumented set is listed), `browser.selected` address, and `browser.shown`, how many functions are listed or `\"all\"`; a filter is applied in the background, and has settled when `browser.shown_for` equals `browser.filter` and `browser.partial` is false), the instrumented set, keyed `module+0xoffset` (the function's offset into its module, the same in every run) with each probe's state (`Chosen` with no process yet, `Adding`, `{\"On\":n}`, `{\"Waiting\":n}` for a module not loaded yet, `{\"Removing\":n}`), the `launch` config (program, args, cwd, env) and the `target`'s `kind` (Attached or Launched), and any notice."
    )]
    async fn state(&self) -> Result<String, String> {
        let mut client = self.client.lock().await;
        let state = client.state().await.map_err(|e| e.to_string())?;
        Ok(state.to_string())
    }

    #[rmcp::tool(
        description = "Flambé's screen as text, drawn at the given size: exactly what a user at that terminal would see."
    )]
    async fn screen(&self, Parameters(args): Parameters<ScreenArgs>) -> Result<String, String> {
        let mut client = self.client.lock().await;
        let screen = client
            .screen(args.width.unwrap_or(120), args.height.unwrap_or(40))
            .await
            .map_err(|e| e.to_string())?;
        Ok(screen.text)
    }

    #[rmcp::tool(
        description = "Wait until Flambé reaches a phase, then return the model as JSON. Fails with the last model seen on timeout."
    )]
    async fn wait_for(&self, Parameters(args): Parameters<WaitArgs>) -> Result<String, String> {
        let timeout = Duration::from_millis(args.timeout_ms.unwrap_or(10_000));
        let phase = args.phase;
        let mut client = self.client.lock().await;
        let state = client
            .wait_until(timeout, |m| phase_is(m, &phase))
            .await
            .map_err(|e| e.to_string())?;
        Ok(state.to_string())
    }
}

/// `"Idle"` serialises as a string; `Recording { capture }` as an object
/// keyed by its name.
fn phase_is(model: &serde_json::Value, phase: &str) -> bool {
    model["phase"] == phase || model["phase"].get(phase).is_some()
}

/// A `flambe serve` this process started. Asked to quit, so it detaches,
/// then killed if it does not.
struct Owned {
    child: Child,
    socket: PathBuf,
}

impl Owned {
    fn spawn(socket: PathBuf) -> std::io::Result<Owned> {
        let child = Command::new(std::env::current_exe()?)
            .arg("serve")
            .arg("--socket")
            .arg(&socket)
            // NOTE: our stdout is the MCP channel; the child must not touch it.
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        tracing::info!(pid = child.id(), socket = %socket.display(), "started flambe serve");
        Ok(Owned { child, socket })
    }

    async fn stop(mut self, client: &tokio::sync::Mutex<remote::Client>) {
        if let Err(e) = client.lock().await.intent(core::Intent::Quit).await {
            tracing::warn!("could not ask flambe serve to quit: {e}");
        }
        let deadline = tokio::time::Instant::now() + STARTUP;
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tracing::warn!(socket = %self.socket.display(), "flambe serve did not exit; killing it");
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub async fn run(socket: Option<PathBuf>) -> std::io::Result<()> {
    let (socket, owned) = match socket {
        Some(socket) => (socket, None),
        None => {
            let socket = remote::default_socket_path();
            let owned = Owned::spawn(socket.clone())?;
            (socket, Some(owned))
        }
    };
    let client = Arc::new(tokio::sync::Mutex::new(connect(&socket).await?));

    let tools = Tools {
        client: client.clone(),
    };
    let served = serve(tools).await;
    if let Some(owned) = owned {
        owned.stop(&client).await;
    }
    served
}

async fn connect(socket: &Path) -> std::io::Result<remote::Client> {
    remote::Client::connect(socket, STARTUP).await.map_err(|e| {
        std::io::Error::other(format!(
            "could not reach Flambé at {}: {e}",
            socket.display()
        ))
    })
}

/// Speak MCP on stdin and stdout until the client hangs up.
async fn serve(tools: Tools) -> std::io::Result<()> {
    use rmcp::ServiceExt;

    let running = tools
        .serve(rmcp::transport::stdio())
        .await
        .map_err(|e| std::io::Error::other(format!("MCP handshake failed: {e}")))?;
    let reason = running.waiting().await.map_err(std::io::Error::other)?;
    tracing::info!(?reason, "mcp client gone");
    Ok(())
}

// The instructions are what an agent is shown when it connects.
#[rmcp::tool_handler(
    name = "flambe",
    instructions = "Flambé is an interactive profiler for macOS. These tools drive a running Flambé exactly as a user at its terminal would. Typical use: `intent` with {\"Attach\":{\"pid\":N}}, `wait_for` phase Idle, `intent` \"ToggleRecording\" to record, wait a moment, `intent` \"ToggleRecording\" again to freeze, `wait_for` Idle, then `state` for the numbers or `screen` for what a user would see. Or run a program under Flambé: `intent` with {\"SetLaunch\":{\"program\":\"/path\",\"args\":[...]}}, choose functions with \"SetFilter\" and \"Instrument\" (marked Chosen), `intent` \"Launch\", then `wait_for` Exited: the capture holds the whole run. \"Launch\" again runs it again with the same functions. Intents are asynchronous: they return at once, and `wait_for` or `state` shows their effect. A failure shows up as the state's `notice`."
)]
impl rmcp::ServerHandler for Tools {}

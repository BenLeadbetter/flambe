//! `flambe`: the binary. CLI parsing, logging, and wiring the store to the
//! terminal. Everything with behaviour lives in `flambe-app` and `flambe-tui`.

mod logging;
mod mcp;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

/// Redraws are coalesced to this. The model can change faster (a keypress and
/// a snapshot in the same frame) and drawing each change would be wasted work.
const FRAME: Duration = Duration::from_millis(33);

#[derive(clap::Parser)]
#[command(
    name = "flambe",
    version,
    about = "An interactive profiling workbench for macOS"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(clap::Subcommand)]
enum Command {
    /// Attach to a running process. `space` records and freezes; `q` quits.
    Attach {
        pid: u32,
        /// Also accept remote control on this Unix socket.
        #[arg(long, env = "FLAMBE_REMOTE")]
        socket: Option<PathBuf>,
    },
    /// Run without a terminal, driven only by remote control.
    ///
    /// Exits once told to quit, or on SIGINT or SIGTERM, after letting go of
    /// any process it is attached to.
    Serve {
        /// Attach to this process at once, rather than waiting to be told to.
        #[arg(long)]
        attach: Option<u32>,
        /// The Unix socket to listen on. Defaults to `$TMPDIR/flambe-<pid>.sock`.
        #[arg(long, env = "FLAMBE_REMOTE")]
        socket: Option<PathBuf>,
    },
    /// Speak MCP on stdin and stdout, so an agent can drive Flambé.
    ///
    /// Register it with an MCP client, e.g. `claude mcp add flambe -- flambe mcp`.
    Mcp {
        /// Drive the Flambé already listening here, such as a TUI started with
        /// `FLAMBE_REMOTE`. Without it, start a headless one and stop it on exit.
        #[arg(long)]
        socket: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    use clap::Parser;

    let cli = Cli::parse();

    // NOTE: the terminal is not ours yet, so reporting this on stderr corrupts
    // nothing, and there is nowhere else for it to go.
    let _log_guard = match logging::init() {
        Ok(guard) => guard,
        Err(e) => {
            eprintln!(
                "flambe: could not set up logging in {}: {e}",
                logging::log_dir().display()
            );
            return ExitCode::FAILURE;
        }
    };
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "flambe starting");

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            tracing::error!(critical = true, "could not start the tokio runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = match cli.command {
        Command::Attach { pid, socket } => runtime.block_on(attach(pid, socket)),
        Command::Serve { attach, socket } => runtime.block_on(serve(
            attach,
            socket.unwrap_or_else(flambe_remote::default_socket_path),
        )),
        Command::Mcp { socket } => runtime.block_on(mcp::run(socket)),
    };
    match result {
        Ok(()) => {
            tracing::info!("flambe exiting");
            ExitCode::SUCCESS
        }
        Err(e) => {
            tracing::error!(critical = true, "{e}");
            ExitCode::FAILURE
        }
    }
}

/// Restores the terminal however we leave, including by `?`.
struct Teardown;

impl Drop for Teardown {
    fn drop(&mut self) {
        ratatui::restore();
    }
}

/// The store over live acquisition. Needs to run inside the tokio runtime.
fn live_store() -> std::io::Result<flambe_app::Store> {
    uniflow::any_spawner::Executor::init_tokio()
        .map_err(|e| std::io::Error::other(format!("uniflow executor: {e}")))?;
    Ok(flambe_app::store(flambe_app::Deps::new(
        flambe_app::Acquisition::live()?,
    )))
}

/// Accept remote control of `store` on `socket`.
fn remote_control(
    store: &flambe_app::Store,
    socket: &Path,
) -> std::io::Result<flambe_remote::Server> {
    flambe_remote::Server::bind(
        socket,
        store.reader(),
        store.context().map(flambe_app::Action::from),
        Arc::new(|model, width, height| flambe_remote::Screen {
            text: flambe_tui::screen_text(model, width, height),
        }),
    )
}

/// Flag a change of the model. Watchers run on the reducer's task, so this is
/// all one may do there; the waiting happens elsewhere.
fn notify_on_change(store: &flambe_app::Store) -> Arc<tokio::sync::Notify> {
    use uniflow::Read;

    let changed = Arc::new(tokio::sync::Notify::new());
    let notify = changed.clone();
    store.watch(move |_| notify.notify_one());
    changed
}

async fn serve(pid: Option<u32>, socket: PathBuf) -> std::io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    use uniflow::{Dispatch, Read};

    let store = live_store()?;
    let _server = remote_control(&store, &socket)?;
    let changed = notify_on_change(&store);
    if let Some(pid) = pid {
        store.dispatch(flambe_app::Action::Attach(pid));
    }

    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    loop {
        if store.get().finished() {
            return Ok(());
        }
        tokio::select! {
            () = changed.notified() => {}
            _ = interrupt.recv() => {
                tracing::info!("interrupted; detaching before exit");
                store.dispatch(flambe_app::Action::Quit);
            }
            _ = terminate.recv() => {
                tracing::info!("terminated; detaching before exit");
                store.dispatch(flambe_app::Action::Quit);
            }
        }
    }
}

async fn attach(pid: u32, socket: Option<PathBuf>) -> std::io::Result<()> {
    use futures::StreamExt;
    use uniflow::{Dispatch, Read};

    let store = live_store()?;
    let _server = socket
        .map(|socket| remote_control(&store, &socket))
        .transpose()?;

    // This only flags a redraw. Drawing happens below, on this task, at
    // most once a frame.
    let changed = notify_on_change(&store);

    store.dispatch(flambe_app::Action::Attach(pid));

    let mut terminal = ratatui::init();
    let _teardown = Teardown;
    let shell = flambe_tui::Shell::new(store.reader(), store.context());
    let mut input = crossterm::event::EventStream::new();
    let mut frames = tokio::time::interval(FRAME);
    frames.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let mut dirty = true;
    loop {
        if dirty {
            terminal.draw(|f| shell.draw(f))?;
            dirty = false;
        }
        if store.get().finished() {
            return Ok(());
        }
        tokio::select! {
            event = input.next() => match event {
                Some(Ok(crossterm::event::Event::Key(key))) => {
                    shell.handle_key(key);
                }
                Some(Ok(crossterm::event::Event::Resize(..))) => dirty = true,
                Some(Ok(_)) => {}
                Some(Err(e)) => tracing::error!("reading terminal input failed: {e}"),
                None => {
                    tracing::error!("terminal input closed; exiting without detaching");
                    return Ok(());
                }
            },
            () = changed.notified() => {
                frames.tick().await;
                dirty = true;
            }
            // The model is still while symbols load, but the spinner
            // is not, so it is redrawn every frame until they arrive.
            _ = frames.tick(), if shell.animating() => dirty = true,
        }
    }
}

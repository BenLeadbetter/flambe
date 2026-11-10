//! `flambe`: the binary. CLI parsing, logging, and wiring the store to the
//! terminal. Everything with behaviour lives in `flambe-app` and `flambe-tui`.

mod logging;

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, Subcommand};
use crossterm::event::{Event, EventStream};
use futures::StreamExt;
use tracing::{error, info};
use uniflow::{Dispatch, Read};

use flambe_app::{Acquisition, Action, Deps};
use flambe_tui::Shell;

/// Redraws are coalesced to this. The model can change faster (a keypress and
/// a snapshot in the same frame) and drawing each change would be wasted work.
const FRAME: Duration = Duration::from_millis(33);

#[derive(Parser)]
#[command(
    name = "flambe",
    version,
    about = "An interactive profiling workbench for macOS"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Attach to a running process. `space` records and freezes; `q` quits.
    Attach { pid: u32 },
}

fn main() -> ExitCode {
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
    info!(version = env!("CARGO_PKG_VERSION"), "flambe starting");

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            error!(critical = true, "could not start the tokio runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = match cli.command {
        Command::Attach { pid } => runtime.block_on(attach(pid)),
    };
    match result {
        Ok(()) => {
            info!("flambe exiting");
            ExitCode::SUCCESS
        }
        Err(e) => {
            error!(critical = true, "{e}");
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

async fn attach(pid: u32) -> std::io::Result<()> {
    uniflow::any_spawner::Executor::init_tokio()
        .map_err(|e| std::io::Error::other(format!("uniflow executor: {e}")))?;
    let store = flambe_app::store(Deps {
        acquisition: Acquisition::live()?,
    });

    // NOTE: watchers run on the reducer's task, so this only flags a redraw.
    // Drawing happens below, on this task, at most once a frame.
    let changed = Arc::new(tokio::sync::Notify::new());
    {
        let changed = changed.clone();
        store.watch(move |_| changed.notify_one());
    }

    store.dispatch(Action::Attach(pid));

    let mut terminal = ratatui::init();
    let _teardown = Teardown;
    let shell = Shell::new(store.reader(), store.context());
    let mut input = EventStream::new();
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
                Some(Ok(Event::Key(key))) => {
                    shell.handle_key(key);
                }
                Some(Ok(Event::Resize(..))) => dirty = true,
                Some(Ok(_)) => {}
                Some(Err(e)) => error!("reading terminal input failed: {e}"),
                None => {
                    error!("terminal input closed; exiting without detaching");
                    return Ok(());
                }
            },
            () = changed.notified() => {
                frames.tick().await;
                dirty = true;
            }
        }
    }
}

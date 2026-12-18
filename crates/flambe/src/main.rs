//! `flambe`: the binary. CLI parsing, logging, and wiring the store to the
//! terminal. Everything with behaviour lives in `flambe-app` and `flambe-tui`,
//! which know nothing of each other: the store composes their reducers
//! ([`store`]), and [`select`] maps its state to the UI's props.

#[cfg(test)]
mod composed;
mod logging;
mod mcp;
mod select;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use flambe_app as app;
use flambe_core as core;
use flambe_remote as remote;
use flambe_tui as tui;

/// What the store's reducer takes: an application action, or a TUI intent.
type Action = tui::store::Action<app::Action>;

/// The store: the application's reducer, wrapped in the TUI's.
type Store = uniflow::Store<tui::State, Action, app::Deps>;

/// Redraws are coalesced to this. The state can change faster (a keypress and
/// a snapshot in the same frame) and drawing each change would be wasted work.
const FRAME: Duration = Duration::from_millis(33);

#[derive(clap::Parser)]
#[command(
    name = "flambe",
    version,
    about = "An interactive profiling workbench for macOS"
)]
struct Cli {
    /// With none, open with no process: launch a program from the launch
    /// panel (`P`), or attach.
    #[command(subcommand)]
    command: Option<Command>,
    /// Also accept remote control on this Unix socket.
    #[arg(long, env = "FLAMBE_REMOTE")]
    socket: Option<PathBuf>,
}

#[derive(clap::Subcommand)]
enum Command {
    /// Open with a program ready to run under Flambé: `space` runs it, recording
    /// it from its first instruction to its exit. Choose what to instrument
    /// first, in its symbols.
    ///
    /// `flambe launch ./bin --env NAME=VALUE -- args`
    Launch {
        /// The program to run.
        #[arg(value_name = "PROGRAM", value_parser = program)]
        program: String,
        /// Where it runs; Flambé's working directory by default.
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// A variable to add to the environment it inherits. Repeatable.
        #[arg(long = "env", value_name = "NAME=VALUE", value_parser = env_pair)]
        env: Vec<String>,
        /// Also accept remote control on this Unix socket.
        #[arg(long, env = "FLAMBE_REMOTE")]
        socket: Option<PathBuf>,
        /// Its arguments, after `--`.
        #[arg(last = true, value_name = "ARGS")]
        args: Vec<String>,
    },
    /// Attach to a running process. `space` records and freezes; `q` quits.
    Attach {
        /// The process: its pid, or its name if exactly one process has it.
        #[arg(value_name = "PROCESS", value_parser = process)]
        pid: u32,
        /// Also accept remote control on this Unix socket.
        #[arg(long, env = "FLAMBE_REMOTE")]
        socket: Option<PathBuf>,
    },
    /// Run without a terminal, driven only by remote control.
    ///
    /// Exits once told to quit, or on SIGINT, SIGTERM or SIGHUP, after letting
    /// go of any process it is attached to.
    Serve {
        /// Attach to this process at once, rather than waiting to be told to.
        /// A pid, or a name if exactly one process has it.
        #[arg(long, value_name = "PROCESS", value_parser = process)]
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
        None => runtime.block_on(tui(cli.socket, vec![focus_launch()])),
        Some(Command::Launch {
            program,
            cwd,
            env,
            socket,
            args,
        }) => match launch_actions(&program, cwd, &env, &args) {
            Ok(initial) => runtime.block_on(tui(socket, initial)),
            Err(e) => Err(e),
        },
        Some(Command::Attach { pid, socket }) => {
            runtime.block_on(tui(socket, vec![Action::App(app::Action::Attach(pid))]))
        }
        Some(Command::Serve { attach, socket }) => runtime.block_on(serve(
            attach,
            socket.unwrap_or_else(remote::default_socket_path),
        )),
        Some(Command::Mcp { socket }) => runtime.block_on(mcp::run(socket)),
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

/// The pid of the process `arg` names: `arg` itself if it is a number,
/// otherwise the one other process with that name. This runs while the
/// arguments are parsed, so a name that fails to match is reported as a usage
/// error, before the terminal is taken over.
fn process(arg: &str) -> Result<u32, String> {
    if let Ok(pid) = arg.parse() {
        return Ok(pid);
    }
    let mut found = app::acquisition::processes_named(arg);
    found.retain(|process| process.pid != std::process::id());
    only_process(arg, &found)
}

/// The pid of the one process in `found`, or why there is not exactly one.
fn only_process(name: &str, found: &[app::acquisition::Process]) -> Result<u32, String> {
    match found {
        [] => Err(format!("no running process is named {name:?}")),
        [process] => Ok(process.pid),
        several => Err(format!(
            "{} processes are named {name:?}, so give the pid of one:{}",
            several.len(),
            several.iter().map(listing).collect::<String>()
        )),
    }
}

/// One line of a list of processes to choose from.
fn listing(process: &app::acquisition::Process) -> String {
    let path = process
        .path
        .as_deref()
        .map_or("(path unknown)".into(), Path::to_string_lossy);
    format!("\n  {:>7}  {path}", process.pid)
}

/// `arg` as a program's absolute path, if it is a file. This runs while the
/// arguments are parsed, so a program that is not there is a usage error.
fn program(arg: &str) -> Result<String, String> {
    let path = std::fs::canonicalize(arg).map_err(|e| format!("{arg}: {e}"))?;
    if !path.is_file() {
        return Err(format!("{arg} is not a file"));
    }
    path.into_os_string()
        .into_string()
        .map_err(|_| format!("{arg}: the path is not UTF-8"))
}

/// `arg` if it is `NAME=VALUE`, with a name.
fn env_pair(arg: &str) -> Result<String, String> {
    match arg.split_once('=') {
        Some((name, _)) if !name.is_empty() => Ok(arg.to_string()),
        _ => Err(format!("{arg:?} is not NAME=VALUE")),
    }
}

/// What `flambe launch` starts with: its launch config set, and the launch
/// panel forward. It waits for `space`.
fn launch_actions(
    program: &str,
    cwd: Option<PathBuf>,
    env: &[String],
    args: &[String],
) -> std::io::Result<Vec<Action>> {
    let cwd = cwd
        .map(|cwd| cwd.into_os_string().into_string())
        .transpose()
        .map_err(|_| std::io::Error::other("the working directory is not UTF-8"))?;
    let spec = app::launch::spec(program, args, cwd.as_deref(), env)
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(vec![
        Action::App(app::Action::SetLaunch(Ok(spec))),
        focus_launch(),
    ])
}

/// Bring the launch panel forward, as Flambé opens with no process.
fn focus_launch() -> Action {
    Action::Tui(tui::Intent::Focus {
        pane: tui::model::Pane::Launch,
    })
}

/// Restores the terminal however we leave, including by `?`.
struct Teardown;

impl Drop for Teardown {
    fn drop(&mut self) {
        // NOTE: best effort, like `ratatui::restore`: there is nowhere to
        // report a terminal that will not take it.
        let _ = crossterm::execute!(std::io::stdout(), crossterm::event::DisableBracketedPaste);
        ratatui::restore();
    }
}

/// The store over live acquisition. Needs to run inside the tokio runtime.
fn live_store() -> std::io::Result<Store> {
    uniflow::any_spawner::Executor::init_tokio()
        .map_err(|e| std::io::Error::other(format!("uniflow executor: {e}")))?;
    Ok(store(app::Deps::new(app::Acquisition::live()?)))
}

/// The application's reducer over `deps`, wrapped in the TUI's.
fn store(deps: app::Deps) -> Store {
    uniflow::Store::builder_with_deps(core::Model::default(), app::reducer, deps)
        .with_capacity(app::DISPATCH_CAPACITY)
        .wrap(tui::store::wrap)
        .build()
}

/// The store's context, taking what a component or a remote client asks for.
fn requests(store: &Store) -> uniflow::Context<tui::Request, app::Deps> {
    store.context().map(Action::from)
}

/// Accept remote control of `store` on `socket`.
fn remote_control(store: &Store, socket: &Path) -> std::io::Result<remote::Server> {
    remote::Server::bind(
        socket,
        store.reader(),
        requests(store),
        Arc::new(|state, width, height| remote::Screen {
            text: tui::screen_text(&select::shell_of(state), width, height),
        }),
    )
}

/// Flag a change of the model. Watchers run on the reducer's task, so this is
/// all one may do there; the waiting happens elsewhere.
fn notify_on_change(store: &Store) -> Arc<tokio::sync::Notify> {
    use uniflow::Read;

    let changed = Arc::new(tokio::sync::Notify::new());
    let notify = changed.clone();
    store.watch(move |_| notify.notify_one());
    changed
}

async fn serve(pid: Option<u32>, socket: PathBuf) -> std::io::Result<()> {
    use uniflow::{Dispatch, Read};

    let store = live_store()?;
    let _server = remote_control(&store, &socket)?;
    let changed = notify_on_change(&store);
    if let Some(pid) = pid {
        store.dispatch(Action::App(app::Action::Attach(pid)));
    }

    let mut signals = QuitSignals::new()?;
    loop {
        if store.get().app.finished() {
            return Ok(());
        }
        tokio::select! {
            () = changed.notified() => {}
            signal = signals.recv() => {
                tracing::info!(signal, "asked to quit; detaching before exit");
                store.dispatch(Action::App(app::Action::Quit));
            }
        }
    }
}

/// The signals that ask Flambé to quit.
///
/// Left to their default, each ends the process at once: without detaching,
/// and without the exit hook that closes frida-core, so its helper and the
/// directory it runs from outlive Flambé (issue #40). SIGHUP is the one a TUI
/// gets when its terminal window is closed.
struct QuitSignals {
    interrupt: tokio::signal::unix::Signal,
    terminate: tokio::signal::unix::Signal,
    hangup: tokio::signal::unix::Signal,
}

impl QuitSignals {
    /// Take over the signals. Needs to run inside the tokio runtime.
    fn new() -> std::io::Result<QuitSignals> {
        use tokio::signal::unix::{SignalKind, signal};

        Ok(QuitSignals {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
            hangup: signal(SignalKind::hangup())?,
        })
    }

    /// The name of the next of the signals to arrive.
    async fn recv(&mut self) -> &'static str {
        tokio::select! {
            _ = self.interrupt.recv() => "SIGINT",
            _ = self.terminate.recv() => "SIGTERM",
            _ = self.hangup.recv() => "SIGHUP",
        }
    }
}

/// Run the TUI over live acquisition, dispatching `initial` first, until the
/// user quits.
async fn tui(socket: Option<PathBuf>, initial: Vec<Action>) -> std::io::Result<()> {
    use futures::StreamExt;
    use uniflow::{Dispatch, Read};

    let store = live_store()?;
    let _server = socket
        .map(|socket| remote_control(&store, &socket))
        .transpose()?;

    // This only flags a redraw. Drawing happens below, on this task, at
    // most once a frame.
    let changed = notify_on_change(&store);

    for action in initial {
        store.dispatch(action);
    }

    let mut terminal = ratatui::init();
    let _teardown = Teardown;
    // A paste arrives whole, as one event, rather than as keys: a line break
    // in it would otherwise press `enter`.
    crossterm::execute!(std::io::stdout(), crossterm::event::EnableBracketedPaste)?;
    let shell = tui::Shell::new(select::shell(&store.reader()), requests(&store));
    let mut input = crossterm::event::EventStream::new();
    let mut frames = tokio::time::interval(FRAME);
    frames.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut signals = QuitSignals::new()?;

    let mut dirty = true;
    // NOTE: once a signal has asked to quit, the terminal may be gone (SIGHUP),
    // so it is neither drawn to nor read from while the quit finishes.
    let mut quitting = false;
    loop {
        if dirty && !quitting {
            terminal.draw(|f| shell.draw(f))?;
            dirty = false;
        }
        if store.get().app.finished() {
            return Ok(());
        }
        tokio::select! {
            signal = signals.recv() => {
                tracing::info!(signal, "asked to quit; detaching before exit");
                store.dispatch(Action::App(app::Action::Quit));
                quitting = true;
            }
            event = input.next(), if !quitting => match event {
                Some(Ok(crossterm::event::Event::Key(key))) => {
                    shell.handle_key(key);
                }
                Some(Ok(crossterm::event::Event::Paste(text))) => {
                    shell.handle_paste(&text);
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

#[cfg(test)]
mod tests {
    use super::*;

    use app::acquisition::Process;

    fn named_at(pid: u32, path: &str) -> Process {
        Process {
            pid,
            path: Some(path.into()),
        }
    }

    #[test]
    fn an_environment_variable_is_a_name_and_a_value() {
        assert_eq!(env_pair("A=b"), Ok("A=b".into()));
        assert_eq!(env_pair("A="), Ok("A=".into()));
        assert_eq!(env_pair("A=b=c"), Ok("A=b=c".into()));
        assert!(env_pair("=x").is_err());
        assert!(env_pair("noequals").is_err());
    }

    #[test]
    fn launch_takes_a_program_its_environment_and_its_arguments_after_a_double_dash() {
        use clap::Parser;

        let me = std::env::current_exe().unwrap();
        let me = me.to_str().unwrap();
        let cli = Cli::try_parse_from(["flambe", "launch", me, "--env", "A=1", "--", "-v", "x"])
            .expect("parses");
        let Some(Command::Launch {
            program, env, args, ..
        }) = cli.command
        else {
            panic!("not a launch");
        };
        assert_eq!(
            program,
            std::fs::canonicalize(me).unwrap().to_str().unwrap()
        );
        assert_eq!(env, ["A=1"]);
        assert_eq!(args, ["-v", "x"]);

        let actions = launch_actions(&program, None, &env, &args).expect("a launch config");
        assert!(matches!(
            actions[0],
            Action::App(app::Action::SetLaunch(Ok(_)))
        ));
        assert_eq!(actions[1], focus_launch());
    }

    #[test]
    fn a_program_that_is_not_there_is_a_usage_error() {
        use clap::Parser;

        assert!(Cli::try_parse_from(["flambe", "launch", "/no/such/program"]).is_err());
    }

    #[test]
    fn no_subcommand_opens_with_no_process() {
        use clap::Parser;

        assert!(
            Cli::try_parse_from(["flambe"])
                .expect("parses")
                .command
                .is_none()
        );
    }

    #[test]
    fn a_number_is_a_pid() {
        assert_eq!(process("48172"), Ok(48172));
    }

    #[test]
    fn a_name_no_process_has_is_an_error() {
        assert_eq!(
            process("no-process-is-called-this"),
            Err(r#"no running process is named "no-process-is-called-this""#.into())
        );
    }

    #[test]
    fn a_name_one_process_has_is_its_pid() {
        let found = [named_at(7, "/usr/bin/mixxx")];
        assert_eq!(only_process("mixxx", &found), Ok(7));
    }

    #[test]
    fn a_name_several_processes_have_lists_them() {
        let found = [
            named_at(7, "/usr/bin/mixxx"),
            Process {
                pid: 12345,
                path: None,
            },
        ];
        assert_eq!(
            only_process("mixxx", &found),
            Err(concat!(
                r#"2 processes are named "mixxx", so give the pid of one:"#,
                "\n        7  /usr/bin/mixxx",
                "\n    12345  (path unknown)",
            )
            .into())
        );
    }
}

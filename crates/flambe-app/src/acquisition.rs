//! The acquisition service: one thread that owns the [`Session`](flambe_acquisition::Session).
//!
//! Three facts decide the shape:
//!
//! * `Session` is `Send` but not `Sync`, and uniflow's `Deps` must be both.
//! * `Session::poll` **blocks** for the length of a drain, measured at 76–85 ms
//!   under a heavy instrumented set (`docs/acquisition-threading.md`). On a tokio
//!   worker that would stall every other task.
//! * The threading doc's rule is one owner per stage.
//!
//! So a dedicated thread, `flambe-acquisition`, owns the session outright and
//! takes commands over a channel. [`Acquisition`] is the cheap, cloneable
//! handle that lives in `Deps`. Each call sends a request and `await`s a oneshot
//! reply, so an effect waiting on a drain parks its task instead of blocking a
//! worker. Requests are handled one at a time, in order, so a freeze can never
//! interleave with a poll. This is the same pattern as `FridaBackend`, one
//! layer up.

use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use futures::channel::oneshot;

use flambe_acquisition as acquisition;
use flambe_core as core;

use acquisition::AcquisitionError;

use core::model::{Function, Target, TargetKind};

/// How often, with nothing recording, the thread checks that a launched
/// target is still there: no drain would notice it go.
const WATCH_INTERVAL: Duration = Duration::from_millis(100);

/// Where a probe went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placed {
    /// On the live target, at `address`.
    On { probe: core::ProbeId, address: u64 },
    /// Waiting for its module to load (issue #18).
    Waiting(core::ProbeId),
}

/// Looking a process up by name, which the binary does before it attaches.
#[cfg(target_os = "macos")]
pub use acquisition::process::{Process, processes_named};

/// How a session gets made. [`Session::attach`](flambe_acquisition::Session::attach)
/// in the binary; a session over `flambe_acquisition::testing::FakeBackend` in
/// tests.
pub type Connector =
    Arc<dyn Fn(u32) -> Result<acquisition::Session, AcquisitionError> + Send + Sync>;

/// How a program is launched. [`Session::launch`](flambe_acquisition::Session::launch)
/// in the binary; a session over `FakeBackend::launched` in tests.
pub type Launcher =
    Arc<dyn Fn(&core::LaunchSpec) -> Result<acquisition::Session, AcquisitionError> + Send + Sync>;

/// An acquisition failure, as the model will show it. Errors are transient, but
/// these go straight into a `Notice`, so the message is an `Arc<str>` from the
/// start.
#[derive(Debug, Clone)]
pub enum Failure {
    /// The call failed. The session, if there is one, carries on.
    Failed(Arc<str>),
    /// The target exited or stopped answering, so the session is over and this
    /// thread has already let go of it. A capture that was recording comes
    /// back frozen, with everything drained before the end.
    Ended {
        message: Arc<str>,
        capture: Option<Arc<core::Capture>>,
        why: Ended,
    },
}

/// Why a session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// The target has gone: it exited, or was killed. For a program Flambé
    /// launched, that is how a run ends.
    Exited,
    /// The target stopped answering, and was given up on.
    Unresponsive,
}

/// One drain of the capture being recorded.
#[derive(Debug, Clone)]
pub struct Polled {
    pub capture: Arc<core::Capture>,
    /// Probes that were waiting for their module and went on as it loaded,
    /// since the last poll, with their addresses.
    pub placed: Vec<(core::ProbeId, u64)>,
}

/// Where a function asked for went, or why it could not go on.
pub type Placement = (Function, Result<Placed, Arc<str>>);

/// A program launched: what [`Acquisition::launch`] reports.
#[derive(Debug, Clone, PartialEq)]
pub struct Launched {
    pub target: Target,
    /// The capture started before it ran.
    pub capture: core::CaptureId,
    /// Where each function asked for went, or why it could not.
    pub placed: Arc<[Placement]>,
}

type Reply<T> = oneshot::Sender<Result<T, Failure>>;

enum Request {
    Attach {
        pid: u32,
        reply: Reply<Target>,
    },
    Start {
        reply: Reply<core::CaptureId>,
    },
    Poll {
        reply: Reply<Option<Polled>>,
    },
    Freeze {
        reply: Reply<Arc<core::Capture>>,
    },
    MainModule {
        reply: Reply<acquisition::Module>,
    },
    Instrument {
        function: Function,
        reply: Reply<Placed>,
    },
    Uninstrument {
        probe: core::ProbeId,
        reply: Reply<()>,
    },
    Detach {
        reply: oneshot::Sender<()>,
    },
    Launch {
        spec: core::LaunchSpec,
        functions: Vec<Function>,
        reply: Reply<Launched>,
    },
    Kill {
        reply: Reply<Option<Arc<core::Capture>>>,
    },
    /// Answered once the session ends: with how, if it went while nothing
    /// was recording, which only this notices; with `Ok` if anything else let
    /// go of it, and said so itself.
    Watch {
        reply: Reply<()>,
    },
}

/// A handle to the acquisition thread. Clone it freely: every clone talks to
/// the same thread, and the thread exits when the last clone is dropped.
#[derive(Clone)]
pub struct Acquisition {
    requests: mpsc::Sender<Request>,
}

impl Acquisition {
    /// Start the acquisition thread, which can attach but not launch.
    pub fn spawn(connector: Connector) -> std::io::Result<Acquisition> {
        let cannot: Launcher = Arc::new(|spec| {
            Err(AcquisitionError::Launch {
                program: spec.program.to_string(),
                message: "launching is not supported here".into(),
            })
        });
        Acquisition::spawn_with(connector, cannot)
    }

    /// Start the acquisition thread, attaching through `connector` and
    /// launching through `launcher`.
    pub fn spawn_with(connector: Connector, launcher: Launcher) -> std::io::Result<Acquisition> {
        let (requests, inbox) = mpsc::channel();
        std::thread::Builder::new()
            .name("flambe-acquisition".into())
            .spawn(move || run(connector, launcher, inbox))?;
        Ok(Acquisition { requests })
    }

    /// The production service: attaches and launches with the platform's
    /// default backend.
    #[cfg(target_os = "macos")]
    pub fn live() -> std::io::Result<Acquisition> {
        Acquisition::spawn_with(
            Arc::new(acquisition::Session::attach),
            Arc::new(acquisition::Session::launch),
        )
    }

    /// Launch `spec`'s program suspended, place `functions` on it, start a
    /// capture, then let it run.
    pub async fn launch(
        &self,
        spec: core::LaunchSpec,
        functions: Vec<Function>,
    ) -> Result<Launched, Failure> {
        self.ask(|reply| Request::Launch {
            spec,
            functions,
            reply,
        })
        .await
    }

    /// Kill the program Flambé launched, freezing what it recorded.
    pub async fn kill(&self) -> Result<Option<Arc<core::Capture>>, Failure> {
        self.ask(|reply| Request::Kill { reply }).await
    }

    /// Wait for the session to end: `Err` with how if it went while nothing
    /// was recording, which no other call would notice; `Ok` if something else
    /// let go of it and reported that.
    pub async fn watch(&self) -> Result<(), Failure> {
        self.ask(|reply| Request::Watch { reply }).await
    }

    pub async fn attach(&self, pid: u32) -> Result<Target, Failure> {
        self.ask(|reply| Request::Attach { pid, reply }).await
    }

    pub async fn start(&self) -> Result<core::CaptureId, Failure> {
        self.ask(|reply| Request::Start { reply }).await
    }

    /// Drain and snapshot. `Ok(None)` when nothing is recording.
    pub async fn poll(&self) -> Result<Option<Polled>, Failure> {
        self.ask(|reply| Request::Poll { reply }).await
    }

    pub async fn freeze(&self) -> Result<Arc<core::Capture>, Failure> {
        self.ask(|reply| Request::Freeze { reply }).await
    }

    /// The target's main executable, whose functions the symbol browser
    /// lists. Cheap: reading its symbols is the caller's job, off this thread.
    pub async fn main_module(&self) -> Result<acquisition::Module, Failure> {
        self.ask(|reply| Request::MainModule { reply }).await
    }

    /// Add `function` to the instrumented set on the live target: now, or as
    /// its module loads.
    pub async fn instrument(&self, function: Function) -> Result<Placed, Failure> {
        self.ask(|reply| Request::Instrument { function, reply })
            .await
    }

    /// Remove a probe from the instrumented set.
    pub async fn uninstrument(&self, probe: core::ProbeId) -> Result<(), Failure> {
        self.ask(|reply| Request::Uninstrument { probe, reply })
            .await
    }

    /// Let go of the target. Cannot fail: if the thread is gone, so is the
    /// session.
    pub async fn detach(&self) {
        let (reply, answer) = oneshot::channel();
        if self.requests.send(Request::Detach { reply }).is_ok() {
            let _ = answer.await;
        }
    }

    async fn ask<T>(&self, request: impl FnOnce(Reply<T>) -> Request) -> Result<T, Failure> {
        let (reply, answer) = oneshot::channel();
        self.requests.send(request(reply)).map_err(|_| gone())?;
        answer.await.map_err(|_| gone())?
    }
}

fn gone() -> Failure {
    Failure::Failed("the acquisition thread has stopped".into())
}

fn failure(e: AcquisitionError) -> Failure {
    Failure::Failed(e.to_string().into())
}

type Attached = Option<(acquisition::Session, tracing::Span)>;

/// Turn a session call's result into a reply, logging a failure as `what`.
///
/// An error that [ends the session](AcquisitionError::ends_session) ends it
/// here: the capture is frozen with what was drained and the session is
/// dropped, so a later detach has nothing left to wait on.
fn settle<T>(
    attached: &mut Attached,
    result: Result<T, AcquisitionError>,
    what: &str,
) -> Result<T, Failure> {
    let e = match result {
        Ok(value) => return Ok(value),
        Err(e) => e,
    };
    let Some((mut session, span)) = attached.take_if(|_| e.ends_session()) else {
        if let Some((_, span)) = attached {
            span.in_scope(|| tracing::error!("{what}: {e}"));
        }
        return Err(failure(e));
    };
    let _entered = span.enter();
    let why = ended(&e);
    if why == Ended::Exited {
        tracing::info!("{what}: {e}; ending the session");
    } else {
        tracing::error!(critical = true, "{what}: {e}; ending the session");
    }
    let capture = session.is_recording().then(|| session.freeze_drained());
    drop(session);
    tracing::info!("detached");
    Err(Failure::Ended {
        message: e.to_string().into(),
        capture,
        why,
    })
}

/// Why `e`, an error that ends the session, ended it.
fn ended(e: &AcquisitionError) -> Ended {
    match e {
        AcquisitionError::Unresponsive { .. } => Ended::Unresponsive,
        _ => Ended::Exited,
    }
}

/// How long each poll of one capture took, reported when it freezes.
///
/// Kept rather than logged per poll, per the logging rules. A poll is UI rate,
/// so one `Duration` per poll is a few hundred bytes a minute.
#[derive(Default)]
struct PollTimes {
    times: Vec<Duration>,
    started: Option<Instant>,
}

impl PollTimes {
    fn start(&mut self) {
        self.times.clear();
        self.started = Some(Instant::now());
    }

    fn report(&mut self) {
        let Some(started) = self.started.take() else {
            return;
        };
        let recorded = started.elapsed();
        self.times.sort_unstable();
        let at = |q: f64| {
            self.times
                .get(((self.times.len() as f64 - 1.0) * q).round() as usize)
                .copied()
                .unwrap_or_default()
        };
        tracing::info!(
            polls = self.times.len(),
            rate_hz = format!("{:.1}", self.times.len() as f64 / recorded.as_secs_f64()),
            p50_ms = format!("{:.2}", at(0.5).as_secs_f64() * 1e3),
            max_ms = format!("{:.2}", at(1.0).as_secs_f64() * 1e3),
            "poll cadence"
        );
    }
}

/// The thread body. Owns the session for its whole life.
fn run(connector: Connector, launcher: Launcher, inbox: mpsc::Receiver<Request>) {
    let mut attached: Attached = None;
    let mut polls = PollTimes::default();
    let mut watcher: Option<Reply<()>> = None;

    // NOTE: a failed `send` on a reply means the effect waiting for it was
    // dropped. Nothing is listening, so there is nothing to tell.
    loop {
        let request = match next(&inbox, watcher.is_some()) {
            Next::Request(request) => request,
            Next::Quiet => {
                watch(&mut attached, &mut watcher);
                continue;
            }
            Next::Closed => return,
        };
        match request {
            Request::Launch {
                spec,
                functions,
                reply,
            } => {
                let result = launch(&launcher, &mut attached, &mut polls, &spec, functions);
                let _ = reply.send(result);
            }
            Request::Kill { reply } => {
                let _ = reply.send(kill(&mut attached, &mut polls));
            }
            Request::Watch { reply } => {
                // NOTE: one watcher at a time; one it replaces is told
                // nothing it has to act on.
                if let Some(old) = watcher.replace(reply) {
                    let _ = old.send(Ok(()));
                }
            }
            Request::Attach { pid, reply } => {
                let _ = reply.send(attach(&connector, &mut attached, pid));
            }
            Request::Start { reply } => {
                let result = in_session(&mut attached, |session| {
                    polls.start();
                    session.start_capture()
                });
                let _ = reply.send(settle(&mut attached, result, "could not start recording"));
            }
            Request::Poll { reply } => {
                let _ = reply.send(poll(&mut attached, &mut polls));
            }
            Request::Freeze { reply } => {
                let result = in_session(&mut attached, |session| {
                    let result = session.freeze();
                    polls.report();
                    result
                });
                let _ = reply.send(settle(
                    &mut attached,
                    result,
                    "could not freeze the capture",
                ));
            }
            Request::MainModule { reply } => {
                let result = in_session(&mut attached, |session| {
                    session.main_module().ok_or_else(|| {
                        AcquisitionError::SymbolNotFound("the main executable".into())
                    })
                });
                let _ = reply.send(settle(&mut attached, result, "no main executable"));
            }
            Request::Instrument { function, reply } => {
                let result = in_session(&mut attached, |session| {
                    session
                        .instrument_when_loaded(&acquisition::FunctionSpec::from(&function))
                        .map(placed)
                });
                let _ = reply.send(settle(&mut attached, result, "could not instrument"));
            }
            Request::Uninstrument { probe, reply } => {
                let result = in_session(&mut attached, |session| {
                    let result = session.uninstrument(probe);
                    if result.is_ok() {
                        tracing::info!(probe = probe.0, "uninstrumented");
                    }
                    result
                });
                let _ = reply.send(settle(&mut attached, result, "could not uninstrument"));
            }
            Request::Detach { reply } => {
                detach(&mut attached);
                let _ = reply.send(());
            }
        }
        // Whatever let go of the session has said so to its caller.
        if attached.is_none()
            && let Some(watcher) = watcher.take()
        {
            let _ = watcher.send(Ok(()));
        }
    }
}

/// What the thread has to do next.
enum Next {
    Request(Request),
    /// Nothing asked for a while, and a session is being watched.
    Quiet,
    Closed,
}

/// The next request, or with a session being watched, [`Next::Quiet`] after
/// [`WATCH_INTERVAL`] of none.
fn next(inbox: &mpsc::Receiver<Request>, watching: bool) -> Next {
    if !watching {
        return inbox.recv().map_or(Next::Closed, Next::Request);
    }
    match inbox.recv_timeout(WATCH_INTERVAL) {
        Ok(request) => Next::Request(request),
        Err(mpsc::RecvTimeoutError::Timeout) => Next::Quiet,
        Err(mpsc::RecvTimeoutError::Disconnected) => Next::Closed,
    }
}

/// Check that the watched session's target is still there while nothing is
/// recording, and if it has gone, let go of the session and say so.
fn watch(attached: &mut Attached, watcher: &mut Option<Reply<()>>) {
    let Some((session, span)) = attached.as_mut() else {
        return;
    };
    // NOTE: while recording, the poll loop's drains notice it go.
    if session.is_recording() {
        return;
    }
    let result = span.in_scope(|| session.alive());
    let Err(e) = result else {
        return;
    };
    let result = settle(attached, Err::<(), _>(e), "the target");
    if let (Err(failure @ Failure::Ended { .. }), Some(watcher)) = (result, watcher.take()) {
        let _ = watcher.send(Err(failure));
    }
}

/// Launch `spec` through `launcher`, unless a process is attached already:
/// suspended, with `functions` placed and a capture started, then let run.
///
/// A failure before it runs drops the session, and with it the program,
/// which is killed rather than left suspended.
fn launch(
    launcher: &Launcher,
    attached: &mut Attached,
    polls: &mut PollTimes,
    spec: &core::LaunchSpec,
    functions: Vec<Function>,
) -> Result<Launched, Failure> {
    if attached.is_some() {
        return Err(Failure::Failed("already attached to a process".into()));
    }
    let mut session = launcher(spec).map_err(|e| {
        tracing::error!(program = %spec.program, "could not launch: {e}");
        failure(e)
    })?;
    let span = tracing::info_span!("session", pid = session.pid());
    let placed = span.in_scope(|| place_all(&mut session, spec, functions));
    let started = span.in_scope(|| {
        let capture = session.start_capture()?;
        polls.start();
        session.resume()?;
        Ok::<_, AcquisitionError>(capture)
    });
    let capture = started.map_err(|e| {
        span.in_scope(|| tracing::error!("could not start the launched program: {e}"));
        failure(e)
    })?;
    let target = Target {
        pid: session.pid(),
        backend: session.backend_info().clone(),
        kind: TargetKind::Launched,
    };
    span.in_scope(|| tracing::info!(program = %spec.program, "launched and running"));
    *attached = Some((session, span));
    Ok(Launched {
        target,
        capture,
        placed: placed.into(),
    })
}

/// Place each of `functions` on the launched, suspended program: on, or
/// waiting for its module. One that cannot be placed says why, and the rest
/// go on.
fn place_all(
    session: &mut acquisition::Session,
    spec: &core::LaunchSpec,
    functions: Vec<Function>,
) -> Vec<Placement> {
    let main = main_module_alias(session, spec);
    functions
        .into_iter()
        .map(|function| {
            let spec = match &main {
                Some((file, main)) if function.module == *file => {
                    acquisition::FunctionSpec::from(&Function {
                        module: Arc::clone(main),
                        ..function.clone()
                    })
                }
                _ => acquisition::FunctionSpec::from(&function),
            };
            let result = session
                .instrument_when_loaded(&spec)
                .map(placed)
                .map_err(|e| Arc::from(e.to_string()));
            (function, result)
        })
        .collect()
}

/// When the program's file and its main module go by different names, the
/// file's and the module's: functions chosen from the file are the module's.
fn main_module_alias(
    session: &acquisition::Session,
    spec: &core::LaunchSpec,
) -> Option<(Arc<str>, Arc<str>)> {
    let path = std::fs::canonicalize(&*spec.program).ok()?;
    let file: Arc<str> = path.file_name()?.to_string_lossy().into();
    let main = session.main_module()?.name;
    if main == file {
        return None;
    }
    tracing::warn!(%file, module = %main, "the program's main module is not named as its file");
    Some((file, main))
}

/// Kill the launched program, and freeze what it recorded. The session is
/// let go of either way.
fn kill(
    attached: &mut Attached,
    polls: &mut PollTimes,
) -> Result<Option<Arc<core::Capture>>, Failure> {
    let result = in_session(attached, |session| session.kill());
    settle(attached, result, "could not kill the launched program")?;
    let Some((mut session, span)) = attached.take() else {
        return Ok(None);
    };
    let _entered = span.enter();
    let capture = session.is_recording().then(|| {
        polls.report();
        session.freeze_drained()
    });
    drop(session);
    tracing::info!("killed, and let go");
    Ok(capture)
}

/// Where the session put a probe, as the model hears it.
fn placed(placement: acquisition::Placement) -> Placed {
    match placement {
        acquisition::Placement::Placed(on) => Placed::On {
            probe: on.probe,
            address: on.address,
        },
        acquisition::Placement::Waiting(probe) => Placed::Waiting(probe),
    }
}

/// Run `call` on the session, inside its span, or fail with
/// [`AcquisitionError::NotAttached`] if there is none.
fn in_session<T>(
    attached: &mut Attached,
    call: impl FnOnce(&mut acquisition::Session) -> Result<T, AcquisitionError>,
) -> Result<T, AcquisitionError> {
    let Some((session, span)) = attached.as_mut() else {
        return Err(AcquisitionError::NotAttached);
    };
    let _entered = span.enter();
    call(session)
}

/// Attach to `pid` through `connector`, unless a process is attached already.
fn attach(connector: &Connector, attached: &mut Attached, pid: u32) -> Result<Target, Failure> {
    if attached.is_some() {
        return Err(Failure::Failed("already attached to a process".into()));
    }
    let span = tracing::info_span!("session", pid);
    let session = span.in_scope(|| connector(pid)).map_err(|e| {
        span.in_scope(|| tracing::error!("could not attach: {e}"));
        failure(e)
    })?;
    let target = Target {
        pid,
        backend: session.backend_info().clone(),
        kind: TargetKind::Attached,
    };
    span.in_scope(|| tracing::info!(backend = %target.backend.name, "attached"));
    *attached = Some((session, span));
    Ok(target)
}

/// Drain the capture being recorded, timing the drain. `None` if nothing is
/// recording.
fn poll(attached: &mut Attached, polls: &mut PollTimes) -> Result<Option<Polled>, Failure> {
    let result = match attached.as_mut() {
        Some((session, span)) if session.is_recording() => {
            let _entered = span.enter();
            let began = Instant::now();
            let result = session.poll();
            polls.times.push(began.elapsed());
            result.map(|capture| {
                Some(Polled {
                    capture,
                    placed: session.take_placed(),
                })
            })
        }
        _ => Ok(None),
    };
    let result = settle(attached, result, "drain failed");
    if let Err(Failure::Ended { .. }) = result {
        polls.report();
    }
    result
}

/// Let go of the target, if there is one. A capture still recording is
/// discarded.
fn detach(attached: &mut Attached) {
    let Some((session, span)) = attached.take() else {
        return;
    };
    let _entered = span.enter();
    if session.is_recording() {
        tracing::warn!("detaching while recording; the capture is discarded");
    }
    drop(session);
    tracing::info!("detached");
}

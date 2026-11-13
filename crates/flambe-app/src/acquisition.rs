//! The acquisition service: one thread that owns the [`Session`].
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
use tracing::{error, info, info_span, warn};

use flambe_aquisition::{
    AcquisitionError, Capture, CaptureId, FunctionSpec, Module, ProbeId, Session,
};

use crate::model::Target;

/// How a session gets made. [`Session::attach`] in the binary; a session over
/// `flambe_aquisition::testing::FakeBackend` in tests.
pub type Connector = Arc<dyn Fn(u32) -> Result<Session, AcquisitionError> + Send + Sync>;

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
        capture: Option<Arc<Capture>>,
    },
}

type Reply<T> = oneshot::Sender<Result<T, Failure>>;

enum Request {
    Attach { pid: u32, reply: Reply<Target> },
    Start { reply: Reply<CaptureId> },
    Poll { reply: Reply<Option<Arc<Capture>>> },
    Freeze { reply: Reply<Arc<Capture>> },
    MainModule { reply: Reply<Module> },
    Instrument { address: u64, reply: Reply<ProbeId> },
    Uninstrument { probe: ProbeId, reply: Reply<()> },
    Detach { reply: oneshot::Sender<()> },
}

/// A handle to the acquisition thread. Clone it freely: every clone talks to
/// the same thread, and the thread exits when the last clone is dropped.
#[derive(Clone)]
pub struct Acquisition {
    requests: mpsc::Sender<Request>,
}

impl Acquisition {
    /// Start the acquisition thread.
    pub fn spawn(connector: Connector) -> std::io::Result<Acquisition> {
        let (requests, inbox) = mpsc::channel();
        std::thread::Builder::new()
            .name("flambe-acquisition".into())
            .spawn(move || run(connector, inbox))?;
        Ok(Acquisition { requests })
    }

    /// The production service: attaches with the platform's default backend.
    #[cfg(target_os = "macos")]
    pub fn live() -> std::io::Result<Acquisition> {
        Acquisition::spawn(Arc::new(Session::attach))
    }

    pub async fn attach(&self, pid: u32) -> Result<Target, Failure> {
        self.ask(|reply| Request::Attach { pid, reply }).await
    }

    pub async fn start(&self) -> Result<CaptureId, Failure> {
        self.ask(|reply| Request::Start { reply }).await
    }

    /// Drain and snapshot. `Ok(None)` when nothing is recording.
    pub async fn poll(&self) -> Result<Option<Arc<Capture>>, Failure> {
        self.ask(|reply| Request::Poll { reply }).await
    }

    pub async fn freeze(&self) -> Result<Arc<Capture>, Failure> {
        self.ask(|reply| Request::Freeze { reply }).await
    }

    /// The target's main executable, whose functions the symbol browser
    /// lists. Cheap: reading its symbols is the caller's job, off this thread.
    pub async fn main_module(&self) -> Result<Module, Failure> {
        self.ask(|reply| Request::MainModule { reply }).await
    }

    /// Add the function at `address` to the instrumented set on the live
    /// target.
    pub async fn instrument(&self, address: u64) -> Result<ProbeId, Failure> {
        self.ask(|reply| Request::Instrument { address, reply })
            .await
    }

    /// Remove a probe from the instrumented set.
    pub async fn uninstrument(&self, probe: ProbeId) -> Result<(), Failure> {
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

type Attached = Option<(Session, tracing::Span)>;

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
            span.in_scope(|| error!("{what}: {e}"));
        }
        return Err(failure(e));
    };
    let _entered = span.enter();
    error!(critical = true, "{what}: {e}; ending the session");
    let capture = session.is_recording().then(|| session.freeze_drained());
    drop(session);
    info!("detached");
    Err(Failure::Ended {
        message: e.to_string().into(),
        capture,
    })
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
        info!(
            polls = self.times.len(),
            rate_hz = format!("{:.1}", self.times.len() as f64 / recorded.as_secs_f64()),
            p50_ms = format!("{:.2}", at(0.5).as_secs_f64() * 1e3),
            max_ms = format!("{:.2}", at(1.0).as_secs_f64() * 1e3),
            "poll cadence"
        );
    }
}

/// The thread body. Owns the session for its whole life.
fn run(connector: Connector, inbox: mpsc::Receiver<Request>) {
    let mut attached: Attached = None;
    let mut polls = PollTimes::default();

    // NOTE: a failed `send` on a reply means the effect waiting for it was
    // dropped. Nothing is listening, so there is nothing to tell.
    while let Ok(request) = inbox.recv() {
        match request {
            Request::Attach { pid, reply } => {
                if attached.is_some() {
                    let _ =
                        reply.send(Err(Failure::Failed("already attached to a process".into())));
                    continue;
                }
                let span = info_span!("session", pid);
                let result = span.in_scope(|| connector(pid));
                let _ = reply.send(match result {
                    Ok(session) => {
                        let target = Target {
                            pid,
                            backend: session.backend_info().clone(),
                        };
                        span.in_scope(|| info!(backend = %target.backend.name, "attached"));
                        attached = Some((session, span));
                        Ok(target)
                    }
                    Err(e) => {
                        span.in_scope(|| error!("could not attach: {e}"));
                        Err(failure(e))
                    }
                });
            }
            Request::Start { reply } => {
                let result = match attached.as_mut() {
                    Some((session, span)) => {
                        let _entered = span.enter();
                        polls.start();
                        session.start_capture()
                    }
                    None => Err(AcquisitionError::NotAttached),
                };
                let _ = reply.send(settle(&mut attached, result, "could not start recording"));
            }
            Request::Poll { reply } => {
                let result = match attached.as_mut() {
                    Some((session, span)) if session.is_recording() => {
                        let _entered = span.enter();
                        let began = Instant::now();
                        let result = session.poll();
                        polls.times.push(began.elapsed());
                        result.map(Some)
                    }
                    _ => Ok(None),
                };
                let result = settle(&mut attached, result, "drain failed");
                if let Err(Failure::Ended { .. }) = result {
                    polls.report();
                }
                let _ = reply.send(result);
            }
            Request::Freeze { reply } => {
                let result = match attached.as_mut() {
                    Some((session, span)) => {
                        let _entered = span.enter();
                        let result = session.freeze();
                        polls.report();
                        result
                    }
                    None => Err(AcquisitionError::NotAttached),
                };
                let _ = reply.send(settle(
                    &mut attached,
                    result,
                    "could not freeze the capture",
                ));
            }
            Request::MainModule { reply } => {
                let result = match attached.as_ref() {
                    Some((session, _)) => session.main_module().ok_or_else(|| {
                        AcquisitionError::SymbolNotFound("the main executable".into())
                    }),
                    None => Err(AcquisitionError::NotAttached),
                };
                let _ = reply.send(settle(&mut attached, result, "no main executable"));
            }
            Request::Instrument { address, reply } => {
                let result = match attached.as_mut() {
                    Some((session, span)) => {
                        let _entered = span.enter();
                        session
                            .instrument(&FunctionSpec::Address(address))
                            .map(|instrumented| instrumented.probe)
                    }
                    None => Err(AcquisitionError::NotAttached),
                };
                let _ = reply.send(settle(&mut attached, result, "could not instrument"));
            }
            Request::Uninstrument { probe, reply } => {
                let result = match attached.as_mut() {
                    Some((session, span)) => {
                        let _entered = span.enter();
                        let result = session.uninstrument(probe);
                        if result.is_ok() {
                            info!(probe = probe.0, "uninstrumented");
                        }
                        result
                    }
                    None => Err(AcquisitionError::NotAttached),
                };
                let _ = reply.send(settle(&mut attached, result, "could not uninstrument"));
            }
            Request::Detach { reply } => {
                if let Some((session, span)) = attached.take() {
                    let _entered = span.enter();
                    if session.is_recording() {
                        warn!("detaching while recording; the capture is discarded");
                    }
                    drop(session);
                    info!("detached");
                }
                let _ = reply.send(());
            }
        }
    }
}

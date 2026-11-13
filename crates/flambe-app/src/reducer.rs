//! The reducer, in two layers.
//!
//! [`reduce`] is the pure function: `(Model, Action) -> (Model, Option<Command>)`.
//! It says *what* acquisition should do as a plain [`Command`] value, so a test can
//! assert on it. A uniflow `Effect` is an opaque boxed future and cannot be
//! inspected.
//!
//! [`reducer`] is the one uniflow runs. It calls [`reduce`] and turns the command
//! into an effect with [`effect`]. Everything impure lives in that second step.

use std::time::{Duration, Instant};

use std::sync::Arc;

use tracing::{debug, info, warn};
use uniflow::{Context, Effect};

use crate::acquisition::Failure;
use crate::action::{Action, Op};
use crate::browser::visible;
use crate::deps::Deps;
use crate::model::{Functions, Model, Notice, Phase, Probe};
use flambe_aquisition::{FunctionList, ProbeId, TimeScale, Window};

/// How often the poll loop drains the target while recording.
///
/// This is the drain cadence *and* the reducer cadence: one poll, one
/// `CaptureAdvanced`. A drain that takes longer than this (the threading doc
/// measured 76–85 ms under a heavy instrumented set) just makes the loop slower;
/// it never queues up polls behind each other.
pub const POLL_INTERVAL: Duration = Duration::from_millis(33);

/// What the reducer asks acquisition to do. Plain data, so it can be asserted on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Attach(u32),
    Start,
    /// Run the poll loop until the capture stops recording.
    Poll,
    Freeze,
    Detach,
    /// Read the main executable's functions, for the symbol browser.
    LoadFunctions,
    Instrument(u64),
    Uninstrument {
        address: u64,
        probe: ProbeId,
    },
}

/// The pure reducer.
pub fn reduce(mut model: Model, action: Action) -> (Model, Option<Command>) {
    let command = match action {
        Action::Attach(pid) => {
            if model.phase != Phase::Detached {
                model.notice = Some(Notice::warning("already attached to a process"));
                None
            } else {
                model.phase = Phase::Attaching { pid };
                Some(Command::Attach(pid))
            }
        }
        Action::Attached(target) => {
            if model.quitting {
                // NOTE: the user quit while we were attaching. Let go at once.
                model.target = Some(target);
                model.phase = Phase::Detaching;
                Some(Command::Detach)
            } else {
                model.target = Some(target);
                model.phase = Phase::Idle;
                model.notice = None;
                model.functions = Functions::Loading;
                Some(Command::LoadFunctions)
            }
        }
        Action::ToggleRecording => match model.phase {
            Phase::Idle => {
                model.phase = Phase::Starting;
                Some(Command::Start)
            }
            Phase::Recording { .. } => {
                model.phase = Phase::Freezing;
                Some(Command::Freeze)
            }
            Phase::Detached => {
                model.notice = Some(Notice::warning("not attached to a process"));
                None
            }
            // A start, freeze, attach or detach is already in flight. Asking
            // again would race it.
            _ => None,
        },
        Action::RecordingStarted(id) => {
            if model.phase == Phase::Starting {
                model.phase = Phase::Recording { capture: id };
                model.capture = None;
                model.window = Window::all();
                model.cursor = None;
                model.anchor = None;
                model.notice = None;
                Some(Command::Poll)
            } else {
                None
            }
        }
        Action::CaptureAdvanced(capture) => {
            // Only take a snapshot of the capture we are recording, and only a
            // newer one. A poll that finished just as the user froze can land
            // after `CaptureFrozen`, and must not replace the frozen capture.
            let current = match model.phase {
                Phase::Recording { capture: id } => capture.id() == id,
                _ => false,
            };
            let newer = model.capture.as_ref().is_none_or(|old| {
                old.id() != capture.id() || capture.generation() > old.generation()
            });
            if current && newer {
                model.capture = Some(capture);
            }
            None
        }
        Action::CaptureFrozen(capture) => {
            model.capture = Some(capture);
            model.phase = Phase::Idle;
            None
        }
        Action::AcquisitionFailed { op, message } => {
            model.notice = Some(Notice::error(message));
            match op {
                Op::Attach => {
                    model.phase = Phase::Detached;
                    forget_target(&mut model);
                    None
                }
                Op::Start | Op::Freeze => {
                    model.phase = Phase::Idle;
                    None
                }
                // NOTE: the poll loop has ended, so the capture would stop
                // updating while still claiming to record. Freeze what we have.
                Op::Poll if model.phase.is_recording() => {
                    model.phase = Phase::Freezing;
                    Some(Command::Freeze)
                }
                Op::Poll => None,
            }
        }
        Action::SessionEnded { message, capture } => {
            // NOTE: acquisition has already let go of the target, so there is
            // nothing to detach. A quit waiting on a detach finishes here.
            model.notice = Some(Notice::error(message));
            model.phase = Phase::Detached;
            forget_target(&mut model);
            if capture.is_some() {
                model.capture = capture;
            }
            None
        }
        Action::SetWindow(window) => {
            model.window = window;
            None
        }
        Action::MoveCursor {
            by,
            columns,
            extend,
        } => {
            move_cursor(&mut model, by, columns, extend);
            None
        }
        Action::ClearSelection => {
            model.anchor = None;
            model.window = Window::all();
            None
        }
        Action::Detach => detach(&mut model),
        Action::Detached => {
            model.phase = Phase::Detached;
            forget_target(&mut model);
            None
        }
        Action::FunctionsLoaded(result) => {
            // NOTE: a read that finishes after a detach is about a target we
            // no longer have.
            if model.functions == Functions::Loading {
                model.functions = match result {
                    Ok(list) => Functions::Loaded(list),
                    Err(message) => Functions::Failed(message),
                };
                reselect(&mut model);
            }
            None
        }
        Action::SetFilter(filter) => {
            model.browser.filter = filter;
            reselect(&mut model);
            None
        }
        Action::EditFilter(on) => {
            model.browser.editing = on;
            None
        }
        Action::SelectFunction(address) => {
            model.browser.selected = Some(address);
            None
        }
        Action::Instrument(address) => instrument(&mut model, address),
        Action::Uninstrument(address) => match model.instrumented.get(&address) {
            Some(&Probe::On(probe)) => {
                model
                    .instrumented
                    .insert_mut(address, Probe::Removing(probe));
                Some(Command::Uninstrument { address, probe })
            }
            // Not instrumented, or already on its way in or out.
            _ => None,
        },
        Action::Instrumented { address, probe } => {
            if model.instrumented.get(&address) == Some(&Probe::Adding) {
                model.instrumented.insert_mut(address, Probe::On(probe));
            }
            None
        }
        Action::InstrumentFailed { address, message } => {
            if model.instrumented.get(&address) == Some(&Probe::Adding) {
                model.instrumented.remove_mut(&address);
            }
            model.notice = Some(Notice::error(message));
            None
        }
        Action::Uninstrumented { address } => {
            model.instrumented.remove_mut(&address);
            None
        }
        Action::UninstrumentFailed {
            address,
            probe,
            message,
        } => {
            if model.instrumented.get(&address) == Some(&Probe::Removing(probe)) {
                model.instrumented.insert_mut(address, Probe::On(probe));
            }
            model.notice = Some(Notice::error(message));
            None
        }
        Action::Quit => {
            model.quitting = true;
            detach(&mut model)
        }
    };
    (model, command)
}

/// Move the cursor and, with `extend`, the selection that trails it.
///
/// Only over a frozen capture. While recording, the capture's span grows every
/// poll, so the same column is a different time on every frame and a cursor
/// would drift under the user.
fn move_cursor(model: &mut Model, by: i32, columns: u16, extend: bool) {
    let Some(capture) = model.capture.as_ref().filter(|c| c.is_frozen()) else {
        return;
    };
    // NOTE: the same scale the lanes are drawn with, so the cursor lands in
    // the column the user sees it move to.
    let Some(scale) = capture
        .span()
        .and_then(|span| TimeScale::new(span, columns))
    else {
        return;
    };
    let last = i32::from(columns - 1);
    let here = model.cursor.map(|at| scale.column_of(at));
    let next = match here {
        Some(column) => (i32::from(column) + by).clamp(0, last) as u16,
        // The first press puts the cursor at the end it points away from.
        None if by < 0 => last as u16,
        None => 0,
    };

    model.anchor = if extend {
        model
            .anchor
            .or_else(|| Some(scale.start_of(here.unwrap_or(next))))
    } else {
        None
    };
    model.cursor = Some(scale.start_of(next));
    // NOTE: there is no thread selection yet, so the window is rebuilt from
    // the whole capture rather than narrowing whatever it was.
    model.window = match model.anchor {
        Some(anchor) => {
            let anchor = scale.column_of(anchor);
            let (from, to) = (anchor.min(next), anchor.max(next));
            Window::all().between(scale.start_of(from), scale.end_of(to))
        }
        None => Window::all(),
    };
}

/// The target is gone: its functions and its probes went with it. The filter
/// is the user's, and stays.
fn forget_target(model: &mut Model) {
    model.target = None;
    model.functions = Functions::NotLoaded;
    model.instrumented = Default::default();
    model.browser.selected = None;
    model.browser.editing = false;
}

/// Keep the selection if the filter still shows it; otherwise select the first
/// function it does show.
fn reselect(model: &mut Model) {
    let Some(functions) = model.functions.loaded() else {
        model.browser.selected = None;
        return;
    };
    let filter = &model.browser.filter;
    let selected = model.browser.selected;
    if selected.is_some_and(|address| visible(functions, filter).any(|e| e.address == address)) {
        return;
    }
    model.browser.selected = visible(functions, filter).next().map(|e| e.address);
}

fn instrument(model: &mut Model, address: u64) -> Option<Command> {
    match model.phase {
        Phase::Detached | Phase::Attaching { .. } | Phase::Detaching => {
            model.notice = Some(Notice::warning("not attached to a process"));
            None
        }
        _ if model.instrumented.contains_key(&address) => None,
        _ => {
            model.instrumented.insert_mut(address, Probe::Adding);
            Some(Command::Instrument(address))
        }
    }
}

fn detach(model: &mut Model) -> Option<Command> {
    match model.phase {
        Phase::Idle | Phase::Starting | Phase::Recording { .. } | Phase::Freezing => {
            model.phase = Phase::Detaching;
            Some(Command::Detach)
        }
        // Attaching: the reply decides (see `Attached`). Detached or
        // Detaching: nothing to do.
        _ => None,
    }
}

/// The reducer uniflow runs: [`reduce`], then the command as an effect.
pub fn reducer(model: Model, action: Action) -> (Model, Effect<Action, Deps>) {
    let before = model.phase;
    let (model, command) = reduce(model, action);
    if model.phase != before {
        debug!(from = ?before, to = ?model.phase, "phase changed");
    }
    (model, command.map_or_else(Effect::none, effect))
}

/// Turn a command into the effect that carries it out.
pub fn effect(command: Command) -> Effect<Action, Deps> {
    Effect::new(move |ctx: Context<Action, Deps>| async move {
        let acquisition = ctx.deps().acquisition.clone();
        match command {
            Command::Attach(pid) => ctx.dispatch(match acquisition.attach(pid).await {
                Ok(target) => Action::Attached(target),
                Err(failure) => failed(Op::Attach, failure),
            }),
            Command::Start => ctx.dispatch(match acquisition.start().await {
                Ok(id) => Action::RecordingStarted(id),
                Err(failure) => failed(Op::Start, failure),
            }),
            Command::Poll => loop {
                let began = Instant::now();
                match acquisition.poll().await {
                    Ok(Some(capture)) => ctx.dispatch(Action::CaptureAdvanced(capture)),
                    // Not recording any more: the freeze has happened.
                    Ok(None) => break,
                    Err(failure) => {
                        ctx.dispatch(failed(Op::Poll, failure));
                        break;
                    }
                }
                tokio::time::sleep(POLL_INTERVAL.saturating_sub(began.elapsed())).await;
            },
            Command::Freeze => ctx.dispatch(match acquisition.freeze().await {
                Ok(capture) => Action::CaptureFrozen(capture),
                Err(failure) => failed(Op::Freeze, failure),
            }),
            Command::Detach => {
                acquisition.detach().await;
                ctx.dispatch(Action::Detached);
            }
            Command::LoadFunctions => {
                let read = ctx.deps().functions.clone();
                ctx.dispatch(Action::FunctionsLoaded(
                    load_functions(&acquisition, read).await,
                ));
            }
            Command::Instrument(address) => {
                ctx.dispatch(match acquisition.instrument(address).await {
                    Ok(probe) => Action::Instrumented { address, probe },
                    Err(failure) => instrument_failed(failure, |message| {
                        Action::InstrumentFailed { address, message }
                    }),
                })
            }
            Command::Uninstrument { address, probe } => {
                ctx.dispatch(match acquisition.uninstrument(probe).await {
                    Ok(()) => Action::Uninstrumented { address },
                    Err(failure) => {
                        instrument_failed(failure, |message| Action::UninstrumentFailed {
                            address,
                            probe,
                            message,
                        })
                    }
                })
            }
        }
    })
}

/// Ask acquisition for the main executable, then read its functions on a
/// blocking thread: demangling a large binary's symbol table takes a while.
async fn load_functions(
    acquisition: &crate::acquisition::Acquisition,
    read: crate::deps::FunctionSource,
) -> Result<FunctionList, Arc<str>> {
    let module = acquisition
        .main_module()
        .await
        .map_err(|failure| match failure {
            Failure::Failed(message) | Failure::Ended { message, .. } => message,
        })?;
    let began = Instant::now();
    let name = Arc::clone(&module.name);
    let result = tokio::task::spawn_blocking(move || read(&module))
        .await
        .unwrap_or_else(|e| Err(format!("reading the symbol table panicked: {e}")));
    match &result {
        Ok(list) => info!(
            module = %name,
            functions = list.len(),
            ms = began.elapsed().as_millis() as u64,
            "functions read"
        ),
        Err(e) => warn!(module = %name, "could not read functions: {e}"),
    }
    result.map_err(Arc::from)
}

/// An instrumenting call failed. An ended session is the session's news, not
/// the probe's, so it is reported as such.
fn instrument_failed(failure: Failure, probe: impl FnOnce(Arc<str>) -> Action) -> Action {
    match failure {
        Failure::Failed(message) => probe(message),
        Failure::Ended { message, capture } => Action::SessionEnded { message, capture },
    }
}

/// The action a failed acquisition call reports.
fn failed(op: Op, failure: Failure) -> Action {
    match failure {
        Failure::Failed(message) => Action::AcquisitionFailed { op, message },
        Failure::Ended { message, capture } => Action::SessionEnded { message, capture },
    }
}

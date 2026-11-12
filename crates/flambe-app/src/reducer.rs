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

use tracing::debug;
use uniflow::{Context, Effect};

use crate::acquisition::Failure;
use crate::action::{Action, Op};
use crate::deps::Deps;
use crate::model::{Model, Notice, Phase};
use flambe_aquisition::{TimeScale, Window};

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
                None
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
                    model.target = None;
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
            model.target = None;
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
            model.target = None;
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
        }
    })
}

/// The action a failed acquisition call reports.
fn failed(op: Op, failure: Failure) -> Action {
    match failure {
        Failure::Failed(message) => Action::AcquisitionFailed { op, message },
        Failure::Ended { message, capture } => Action::SessionEnded { message, capture },
    }
}

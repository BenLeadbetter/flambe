//! The reducer, in two layers.
//!
//! [`reduce`] is the pure function: `(Model, Action) -> (Model, Option<Command>)`.
//! It says *what* acquisition should do as a plain [`Command`] value, so a test can
//! assert on it. A uniflow `Effect` is an opaque boxed future and cannot be
//! inspected.
//!
//! [`reducer`] is the one uniflow runs. It calls [`reduce`] and turns the command
//! into an effect with [`effect`]. Everything impure lives in that second step.

use std::ops::ControlFlow;
use std::time::{Duration, Instant};

use std::sync::Arc;

use tracing::{debug, info, warn};
use uniflow::{Context, Effect};

use crate::acquisition::Failure;
use crate::action::{Action, Op};
use crate::browser::{self, Shown};
use crate::callstack::CallStack;
use crate::deps::Deps;
use crate::model::{Functions, Model, Notice, Pane, Phase, Probe, Tab};
use crate::viewport::{self, Viewport};
use flambe_aquisition::{CallRef, FunctionList, ProbeId};

/// How often the poll loop drains the target while recording.
///
/// This is the drain cadence *and* the reducer cadence: one poll, one
/// `CaptureAdvanced`. A drain that takes longer than this (the threading doc
/// measured 76–85 ms under a heavy instrumented set) just makes the loop slower;
/// it never queues up polls behind each other.
pub const POLL_INTERVAL: Duration = Duration::from_millis(33);

/// What the reducer asks acquisition to do. Plain data, so it can be asserted on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Attach(u32),
    Start,
    /// Run the poll loop until the capture stops recording.
    Poll,
    Freeze,
    Detach,
    /// Read the main executable's functions, for the symbol browser.
    LoadFunctions,
    /// Find the functions `filter` shows, searching those `within` lists.
    /// `scan` is the answer's ticket: see [`crate::Browser::scan`].
    Filter {
        scan: u64,
        functions: FunctionList,
        filter: Arc<str>,
        within: Shown,
    },
    /// Instrument these functions, in order: one, or a batch.
    Instrument(Vec<u64>),
    /// Remove these probes, each with its function's address, in order.
    Uninstrument(Vec<(u64, ProbeId)>),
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
                model.selected = None;
                model.call_stack = None;
                model.viewport = Viewport::Follow {
                    per_column: viewport::DEFAULT,
                };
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
            // NOTE: inspecting begins from the whole capture.
            model.viewport = Viewport::Fit;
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
                model.viewport = Viewport::Fit;
            }
            None
        }
        Action::Focus(pane) => {
            model.focus = pane;
            match pane {
                Pane::Browser => model.tab = Tab::Symbols,
                Pane::CallStack => model.tab = Tab::CallStack,
                Pane::Timeline => {}
            }
            // NOTE: a filter being typed into keeps every key, so it stops
            // when the browser loses them.
            if pane != Pane::Browser {
                model.browser.editing = false;
            }
            None
        }
        Action::SelectCall { call, viewport } => {
            if select_call(&mut model, call) {
                if let Some(viewport) = viewport {
                    set_viewport(&mut model, viewport);
                }
            }
            None
        }
        Action::SelectFrame { frame, extend } => {
            if let Some(stack) = &mut model.call_stack {
                // NOTE: only a frame the tab lists, so a remote client cannot
                // select one that is not there.
                if frame.is_none_or(|at| stack.frame(at).is_some()) {
                    // NOTE: the first extending move starts the range where
                    // the selection was. Selecting none drops it.
                    stack.anchor = match frame {
                        Some(_) if extend => stack.anchor.or(stack.selected),
                        _ => None,
                    };
                    stack.selected = frame;
                }
            }
            None
        }
        Action::SetViewport(viewport) => {
            set_viewport(&mut model, viewport);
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
                // NOTE: a filter typed before the attach, or kept from the
                // last one, has shown nothing of this list yet.
                show(&mut model, Shown::All, "".into(), false);
                filter(&mut model)
            } else {
                None
            }
        }
        Action::SetFilter(text) => {
            model.browser.filter = text;
            // NOTE: a range is taken from the rows listed, and these are about
            // to change under it.
            model.browser.anchor = None;
            filter(&mut model)
        }
        Action::FilterInstrumented(on) => {
            model.browser.only_instrumented = on;
            // NOTE: as for a new filter, the rows are about to change under a
            // range.
            model.browser.anchor = None;
            filter(&mut model)
        }
        Action::Filtered {
            scan,
            filter,
            shown,
            complete,
        } => {
            // NOTE: a scan overtaken by another keypress, or by a detach,
            // answers a question nobody is asking any more.
            if scan == model.browser.scan {
                show(&mut model, shown, filter, !complete);
            }
            None
        }
        Action::EditFilter(on) => {
            model.browser.editing = on;
            if on {
                model.focus = Pane::Browser;
                model.tab = Tab::Symbols;
            }
            None
        }
        Action::SelectFunction { address, extend } => {
            let browser = &mut model.browser;
            // NOTE: the first extending move starts the range where the
            // selection was.
            browser.anchor = if extend {
                browser.anchor.or(browser.selected)
            } else {
                None
            };
            browser.selected = Some(address);
            None
        }
        Action::Instrument(address) => {
            let command = instrument(&mut model, &[address]);
            relist(&mut model);
            command
        }
        Action::InstrumentAll(addresses) => {
            let command = instrument(&mut model, &addresses);
            relist(&mut model);
            command
        }
        Action::Uninstrument(address) => uninstrument(&mut model, &[address]),
        Action::UninstrumentAll(addresses) => uninstrument(&mut model, &addresses),
        Action::Instrumented { address, probe } => {
            if model.instrumented.get(&address) == Some(&Probe::Adding) {
                model.instrumented.insert_mut(address, Probe::On(probe));
            }
            None
        }
        Action::InstrumentFailed { address, message } => {
            if model.instrumented.get(&address) == Some(&Probe::Adding) {
                model.instrumented.remove_mut(&address);
                relist(&mut model);
            }
            model.notice = Some(Notice::error(message));
            None
        }
        Action::Uninstrumented { address } => {
            model.instrumented.remove_mut(&address);
            relist(&mut model);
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

/// Select `call`, if it is in the capture on screen, or select none.
///
/// Only in a frozen capture. While recording, the capture is replaced every
/// poll, and a depth can shift under a call that was running when recording
/// began (see `flambe_aquisition::callindex`, "Levels").
///
/// Returns whether the selection is now `call`.
fn select_call(model: &mut Model, call: Option<CallRef>) -> bool {
    let Some(call) = call else {
        model.selected = None;
        model.call_stack = None;
        return true;
    };
    let frozen = model.capture.as_ref().filter(|c| c.is_frozen());
    let Some(stack) = frozen.and_then(|c| CallStack::new(c, call)) else {
        return false;
    };
    // NOTE: selecting the call already selected keeps the frame selected in
    // its stack.
    if model.selected != Some(call) {
        model.selected = Some(call);
        model.call_stack = Some(stack);
    }
    true
}

/// Show `viewport`, on the grid and a zoom step, if there is a capture to show.
fn set_viewport(model: &mut Model, viewport: Viewport) {
    if model.capture.is_some() {
        model.viewport = viewport.snapped();
    }
}

/// The target is gone: its functions and its probes went with it. The filter,
/// and whether only the instrumented set is listed, are the user's, and stay.
fn forget_target(model: &mut Model) {
    model.target = None;
    model.functions = Functions::NotLoaded;
    model.instrumented = Default::default();
    model.browser.selected = None;
    model.browser.anchor = None;
    model.browser.editing = false;
    model.browser.shown = Shown::All;
    model.browser.shown_for = Arc::clone(&model.browser.filter);
    model.browser.shown_only_instrumented = model.browser.only_instrumented;
    model.browser.partial = false;
    model.browser.scan += 1;
}

/// The filter changed, or the list under it did: show what it shows.
///
/// With no filter that is everything, at once, and with only the instrumented
/// set it is a handful of functions, also at once. Otherwise it is a scan,
/// which is the effect's work: the list goes on showing what it did until the
/// answer arrives as [`Action::Filtered`].
fn filter(model: &mut Model) -> Option<Command> {
    // NOTE: whatever happens next, an answer still on its way is to a
    // question no longer asked.
    model.browser.scan += 1;
    let text = Arc::clone(&model.browser.filter);
    let Some(functions) = model.functions.loaded().cloned() else {
        show(model, Shown::All, text, false);
        return None;
    };
    if model.browser.only_instrumented {
        let shown = browser::instrumented(&functions, model.instrumented.keys().copied(), &text);
        show(model, shown, text, false);
        return None;
    }
    if text.is_empty() {
        show(model, Shown::All, text, false);
        return None;
    }
    let browser = &model.browser;
    if !browser.pending() {
        return None;
    }
    // NOTE: only a whole answer can be searched in place of the list, and
    // one of only the instrumented set is not the whole of any text's.
    let narrows = !browser.partial
        && !browser.shown_only_instrumented
        && browser::narrows(&text, &browser.shown_for);
    let within = if narrows {
        browser.shown.clone()
    } else {
        Shown::All
    };
    Some(Command::Filter {
        scan: browser.scan,
        functions,
        filter: text,
        within,
    })
}

/// List `shown`, the answer to `filter`, and keep the selection on a function
/// the browser's filter shows.
///
/// `shown` answers the browser's [`only_instrumented`](crate::Browser::only_instrumented)
/// as it is now: a scan's answer that does not is dropped before it gets here,
/// since turning it on or off asks again.
fn show(model: &mut Model, shown: Shown, filter: Arc<str>, partial: bool) {
    model.browser.shown = shown;
    model.browser.shown_for = filter;
    model.browser.shown_only_instrumented = model.browser.only_instrumented;
    model.browser.partial = partial;
    reselect(model);
}

/// The instrumented set changed: if only it is listed, list it again.
///
/// The list moves under the selection, so a selection that leaves it goes to
/// the row that takes its place, rather than to the top as for a new filter.
fn relist(model: &mut Model) {
    let browser = &model.browser;
    if !browser.only_instrumented {
        return;
    }
    let Some(functions) = model.functions.loaded().cloned() else {
        return;
    };
    let listed = |shown: &Shown, address: Option<u64>| shown.row(functions.position(address?)?);
    let was = listed(&browser.shown, browser.selected);
    let shown = browser::instrumented(
        &functions,
        model.instrumented.keys().copied(),
        &browser.filter,
    );
    let browser = &mut model.browser;
    if listed(&shown, browser.anchor).is_none() {
        browser.anchor = None;
    }
    if listed(&shown, browser.selected).is_none() {
        let last = shown.len(functions.len()).saturating_sub(1);
        let row = was.map_or(0, |was| was.min(last));
        browser.selected = shown
            .entry(row, functions.len())
            .map(|entry| functions.entries()[entry].address);
        browser.anchor = None;
    }
    browser.shown = shown;
}

/// Keep the selection if the filter shows it; otherwise select the first
/// function listed.
fn reselect(model: &mut Model) {
    let browser = &model.browser;
    let Some(functions) = model.functions.loaded() else {
        model.browser.selected = None;
        return;
    };
    // NOTE: asked of the function, not of the list. The first matches of a
    // scan need not hold a selection that the whole answer will.
    let kept = browser.selected.is_some_and(|address| {
        let shown = functions
            .position(address)
            .is_some_and(|entry| browser::shows(&functions.entries()[entry], &browser.filter));
        shown && (!browser.only_instrumented || model.instrumented.contains_key(&address))
    });
    if kept {
        return;
    }
    let first = browser.shown.entry(0, functions.len());
    model.browser.selected = first.map(|entry| functions.entries()[entry].address);
    model.browser.anchor = None;
}

/// Add these functions to the instrumented set, as one command. Those already
/// in it, or on their way in or out, are left alone.
fn instrument(model: &mut Model, addresses: &[u64]) -> Option<Command> {
    if matches!(
        model.phase,
        Phase::Detached | Phase::Attaching { .. } | Phase::Detaching
    ) {
        model.notice = Some(Notice::warning("not attached to a process"));
        return None;
    }
    let mut adding = Vec::new();
    for &address in addresses {
        // NOTE: this also skips an address the batch names twice.
        if !model.instrumented.contains_key(&address) {
            model.instrumented.insert_mut(address, Probe::Adding);
            adding.push(address);
        }
    }
    (!adding.is_empty()).then_some(Command::Instrument(adding))
}

/// Take these functions out of the instrumented set, as one command. Those not
/// in it, or on their way in or out, are left alone.
fn uninstrument(model: &mut Model, addresses: &[u64]) -> Option<Command> {
    let mut removing = Vec::new();
    for &address in addresses {
        if let Some(&Probe::On(probe)) = model.instrumented.get(&address) {
            model
                .instrumented
                .insert_mut(address, Probe::Removing(probe));
            removing.push((address, probe));
        }
    }
    (!removing.is_empty()).then_some(Command::Uninstrument(removing))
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
            Command::Filter {
                scan: ticket,
                functions,
                filter,
                within,
            } => scan(ctx, ticket, functions, filter, within).await,
            // NOTE: a batch goes one function at a time, and each is answered
            // as it lands. So its rows turn on one by one, and one that fails
            // leaves the rest to go on.
            Command::Instrument(addresses) => {
                for address in addresses {
                    ctx.dispatch(match acquisition.instrument(address).await {
                        Ok(probe) => Action::Instrumented { address, probe },
                        Err(failure) => instrument_failed(failure, |message| {
                            Action::InstrumentFailed { address, message }
                        }),
                    })
                }
            }
            Command::Uninstrument(probes) => {
                for (address, probe) in probes {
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

/// How many matches a scan reports ahead of the rest: more than a screenful,
/// so the list on screen is right long before a long scan ends.
pub const FIRST_MATCHES: usize = 256;

/// A scan of fewer rows than this stays on one thread: it is over before more
/// could be started.
const ROWS_PER_THREAD: usize = 4 * browser::SCAN_STEP;

/// Scan the function list off the store's thread, on every core, and report
/// what the filter shows: the first matches as soon as there are
/// [`FIRST_MATCHES`], then all of them. Nothing, if a newer scan overtakes
/// this one.
async fn scan(
    ctx: Context<Action, Deps>,
    ticket: u64,
    functions: FunctionList,
    filter: Arc<str>,
    within: Shown,
) {
    let scans = ctx.deps().scans.clone();
    scans.begin(ticket);
    let began = Instant::now();
    let found = tokio::task::spawn_blocking(move || {
        let filtered = |shown: Shown, complete: bool| Action::Filtered {
            scan: ticket,
            filter: Arc::clone(&filter),
            shown,
            complete,
        };
        if filter.is_empty() {
            ctx.dispatch(filtered(Shown::All, true));
            return Some(functions.len());
        }
        let rows = within.len(functions.len());
        let threads = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(rows / ROWS_PER_THREAD)
            .max(1);
        let piece = rows.div_ceil(threads).max(1);
        let scan_piece = |index: usize| {
            let rows = (index * piece).min(rows)..((index + 1) * piece).min(rows);
            let mut reported = false;
            browser::scan_rows(&functions, &filter, &within, rows, |matches| {
                if !scans.is_latest(ticket) {
                    return ControlFlow::Break(());
                }
                // NOTE: only the first piece's matches are the first of the
                // whole scan's.
                if index == 0 && !reported && matches.len() >= FIRST_MATCHES {
                    reported = true;
                    ctx.dispatch(filtered(Shown::from(matches.to_vec()), false));
                }
                ControlFlow::Continue(())
            })
        };
        let pieces: Vec<Option<Vec<u32>>> = std::thread::scope(|scope| {
            let others: Vec<_> = (1..threads)
                .map(|index| scope.spawn(move || scan_piece(index)))
                .collect();
            let first = scan_piece(0);
            let joined = others.into_iter().map(|piece| match piece.join() {
                Ok(piece) => piece,
                Err(panic) => std::panic::resume_unwind(panic),
            });
            std::iter::once(first).chain(joined).collect()
        });
        // NOTE: joined in row order, so the indices stay ascending.
        let matches = pieces.into_iter().collect::<Option<Vec<_>>>()?.concat();
        let rows = matches.len();
        ctx.dispatch(filtered(Shown::from(matches), true));
        Some(rows)
    })
    .await;
    match found {
        Ok(Some(rows)) => debug!(
            rows,
            us = began.elapsed().as_micros() as u64,
            "functions filtered"
        ),
        Ok(None) => debug!("a filter scan was overtaken"),
        Err(e) => warn!("filtering the functions panicked: {e}"),
    }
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

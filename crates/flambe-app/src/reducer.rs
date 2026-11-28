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

use flambe_acquisition as acquisition;

use crate::{
    acquisition::Placed,
    acquisition::{Acquisition, Ended, Failure, Launched},
    action::{Action, Op},
    browser::{self, Shown},
    callstack::{CallStack, FrameRef},
    deps::{Deps, FilterScans, FunctionSource},
    launch::{self, LaunchField},
    model::{Function, Functions, Model, ModelInner, Notice, Pane, Phase, Probe, Tab, Target},
    viewport::{self, Viewport},
};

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
    /// Read the launch config's program's functions from disk, with no
    /// process.
    ReadProgram(Arc<str>),
    /// Launch `spec`'s program with `functions` on it, recording, and watch
    /// for it to end.
    Launch {
        spec: acquisition::LaunchSpec,
        functions: Vec<Function>,
    },
    /// Kill the program Flambé launched, freezing what it recorded.
    Kill,
    /// Find the functions `filter` shows, searching those `within` lists.
    /// `scan` is the answer's ticket: see [`crate::Browser::scan`].
    Filter {
        scan: u64,
        functions: acquisition::FunctionList,
        filter: Arc<str>,
        within: Shown,
    },
    /// Instrument these functions, in order: one, or a batch.
    Instrument(Vec<Function>),
    /// Remove these probes, each with its function, in order.
    Uninstrument(Vec<(Function, acquisition::ProbeId)>),
    /// Put this text on the system clipboard.
    Copy(Arc<str>),
}

/// The pure reducer.
pub fn reduce(model: Model, action: Action) -> (Model, Option<Command>) {
    // NOTE: the store keeps the model it handed over, so this copies it once
    // (one copy of the inner value per action, as before) unless it is ours
    // alone.
    let mut model = Arc::unwrap_or_clone(model);
    let command = match action {
        Action::Attach(pid) => attach(&mut model, pid),
        Action::Attached(target) => attached(&mut model, target),
        Action::ToggleRecording => toggle_recording(&mut model),
        Action::RecordingStarted(id) => recording_started(&mut model, id),
        Action::CaptureAdvanced(capture) => {
            capture_advanced(&mut model, capture);
            None
        }
        Action::CaptureFrozen(capture) => {
            model.capture = Some(capture);
            model.phase = Phase::Idle;
            // Inspecting begins from the whole capture.
            model.viewport = Viewport::Fit;
            None
        }
        Action::AcquisitionFailed { op, message } => acquisition_failed(&mut model, op, message),
        Action::SessionEnded {
            message,
            capture,
            why,
        } => {
            session_ended(&mut model, message, capture, why);
            None
        }
        Action::SelectLaunchField(field) => {
            model.launch_panel.field = field;
            None
        }
        Action::EditLaunch(field) => {
            edit_launch(&mut model, field);
            None
        }
        Action::SetLaunchDraft(text) => {
            if model.launch_panel.draft.is_some() {
                model.launch_panel.draft = Some(text);
            }
            None
        }
        Action::FinishLaunchEdit { keep } => finish_launch_edit(&mut model, keep),
        Action::Launch => launch(&mut model),
        Action::Launched(launched) => launch_done(&mut model, launched),
        Action::Kill => kill(&mut model),
        Action::Killed(capture) => {
            killed(&mut model, capture);
            None
        }
        Action::ProbesPlaced(placed) => {
            probes_placed(&mut model, &placed);
            None
        }
        Action::Focus(pane) => {
            focus(&mut model, pane);
            None
        }
        Action::Copy(text) => (!text.is_empty()).then_some(Command::Copy(text)),
        Action::Copied(result) => {
            model.notice = Some(match result {
                Ok(text) => Notice::info(format!("Copied {}", ellipsis(&text, COPIED))),
                Err(why) => Notice::error(format!("Could not copy: {why}")),
            });
            None
        }
        Action::SelectCall { call, viewport } => {
            if select_call(&mut model, call)
                && let Some(viewport) = viewport
            {
                set_viewport(&mut model, viewport);
            }
            None
        }
        Action::SelectFrame { frame, extend } => {
            select_frame(&mut model, frame, extend);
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
            // NOTE: with no target and a program to launch, what is loading is
            // the program's functions (`ProgramRead`), not an old target's.
            if model.target.is_none() && !model.launch.program.is_empty() {
                None
            } else {
                functions_loaded(&mut model, result)
            }
        }
        Action::SetLaunch(spec) => set_launch(&mut model, spec),
        Action::ProgramRead { program, result } => {
            // A read overtaken by a new program, or by an attach, is not about
            // what is listed now.
            if model.target.is_some() || program != model.launch.program {
                None
            } else {
                functions_loaded(&mut model, result)
            }
        }
        Action::SetFilter(text) => {
            model.browser.filter = text;
            // A range is taken from the rows listed, and these are about
            // to change under it.
            model.browser.anchor = None;
            filter(&mut model)
        }
        Action::FilterInstrumented(on) => {
            model.browser.only_instrumented = on;
            // As for a new filter, the rows are about to change under a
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
            // A scan overtaken by another keypress, or by a detach,
            // answers a question nobody is asking any more.
            if scan == model.browser.scan {
                show(&mut model, shown, filter, !complete);
            }
            None
        }
        Action::EditFilter(on) => {
            edit_filter(&mut model, on);
            None
        }
        Action::SelectFunction { address, extend } => {
            select_function(&mut model, address, extend);
            None
        }
        Action::Instrument(address) => instrument(&mut model, &[address]),
        Action::InstrumentAll(addresses) => instrument(&mut model, &addresses),
        Action::Uninstrument(address) => uninstrument(&mut model, &[address]),
        Action::UninstrumentAll(addresses) => uninstrument(&mut model, &addresses),
        Action::Instrumented { function, placed } => {
            instrumented(&mut model, function, placed);
            None
        }
        Action::InstrumentFailed { function, message } => {
            instrument_failed(&mut model, function, message);
            None
        }
        Action::Uninstrumented { function } => {
            model.instrumented.remove_mut(&function);
            relist(&mut model);
            None
        }
        Action::UninstrumentFailed {
            function,
            probe,
            message,
        } => {
            uninstrument_failed(&mut model, function, probe, message);
            None
        }
        Action::Quit => {
            model.quitting = true;
            detach(&mut model)
        }
    };
    (Arc::new(model), command)
}

/// Attach to `pid`, unless a process is attached already.
fn attach(model: &mut ModelInner, pid: u32) -> Option<Command> {
    if !model.phase.is_unattached() {
        model.notice = Some(Notice::warning("already attached to a process"));
        return None;
    }
    model.phase = Phase::Attaching { pid };
    // NOTE: functions chosen for the launch config's program are not this
    // process's.
    model.instrumented = Default::default();
    Some(Command::Attach(pid))
}

/// Take a new launch config. With nothing attached, a new program's functions
/// are read from disk, and the set, chosen in the last program, is emptied.
fn set_launch(
    model: &mut ModelInner,
    spec: Result<acquisition::LaunchSpec, Arc<str>>,
) -> Option<Command> {
    let spec = match spec {
        Ok(spec) => spec,
        Err(message) => {
            model.notice = Some(Notice::warning(message));
            return None;
        }
    };
    if !model.phase.is_unattached() {
        model.notice = Some(Notice::warning(
            "a process is attached: stop it before setting what to launch",
        ));
        return None;
    }
    let new_program = spec.program != model.launch.program;
    model.launch = spec;
    if !new_program {
        return None;
    }
    model.instrumented = Default::default();
    model.functions = Functions::Loading;
    Some(Command::ReadProgram(Arc::clone(&model.launch.program)))
}

/// The attach went through: read the target's functions, or let go at once if
/// the user quit while it was in flight.
fn attached(model: &mut ModelInner, target: Target) -> Option<Command> {
    model.target = Some(target);
    if model.quitting {
        model.phase = Phase::Detaching;
        return Some(Command::Detach);
    }
    model.phase = Phase::Idle;
    model.notice = None;
    model.functions = Functions::Loading;
    Some(Command::LoadFunctions)
}

/// Start recording when idle, freeze when recording.
fn toggle_recording(model: &mut ModelInner) -> Option<Command> {
    match model.phase {
        Phase::Idle => {
            model.phase = Phase::Starting;
            Some(Command::Start)
        }
        Phase::Recording { .. } => {
            model.phase = Phase::Freezing;
            Some(Command::Freeze)
        }
        // NOTE: for a program, recording is running it: its capture covers
        // the whole run.
        Phase::Detached if !model.launch.program.is_empty() => launch(model),
        Phase::Exited { .. } => launch(model),
        Phase::Detached => {
            model.notice = Some(Notice::warning(
                "nothing to record: attach to a process, or choose a program to launch",
            ));
            None
        }
        // A start, freeze, attach, launch, kill or detach is already in
        // flight. Asking again would race it.
        _ => None,
    }
}

/// Run the launch config's program, with the instrumented set on it from its
/// first instruction.
fn launch(model: &mut ModelInner) -> Option<Command> {
    if !model.phase.is_unattached() {
        model.notice = Some(Notice::warning("a process is attached already"));
        return None;
    }
    if model.launch.program.is_empty() {
        model.notice = Some(Notice::warning("no program to launch: set one first"));
        return None;
    }
    // NOTE: with nothing attached, every function in the set is only chosen.
    let functions: Vec<Function> = model.instrumented.keys().cloned().collect();
    for function in &functions {
        model
            .instrumented
            .insert_mut(function.clone(), Probe::Adding);
    }
    model.phase = Phase::Launching;
    model.notice = None;
    Some(Command::Launch {
        spec: model.launch.clone(),
        functions,
    })
}

/// The program is running, with what could be placed of the set on it, and a
/// capture recording since before its first instruction. A quit asked for
/// meanwhile kills it.
fn launch_done(model: &mut ModelInner, launched: Launched) -> Option<Command> {
    if model.phase != Phase::Launching {
        return None;
    }
    model.target = Some(launched.target);
    let mut unplaced = None;
    for (function, result) in launched.placed.iter() {
        match result {
            Ok(placed) => instrumented(model, function.clone(), *placed),
            Err(message) => {
                model.instrumented.remove_mut(function);
                unplaced = Some(format!("{function} could not be instrumented: {message}"));
            }
        }
    }
    relist(model);
    if model.quitting {
        model.phase = Phase::Killing;
        return Some(Command::Kill);
    }
    begin_recording(model, launched.capture);
    // NOTE: after the recording begins, which clears the notice.
    model.notice = unplaced.map(Notice::warning);
    Some(Command::Poll)
}

/// End the program Flambé launched. A process it attached to is not its to
/// end.
fn kill(model: &mut ModelInner) -> Option<Command> {
    if !model.launched() {
        model.notice = Some(Notice::warning(
            "only a program Flambé launched can be killed",
        ));
        return None;
    }
    match model.phase {
        Phase::Idle | Phase::Starting | Phase::Recording { .. } | Phase::Freezing => {
            model.phase = Phase::Killing;
            Some(Command::Kill)
        }
        _ => None,
    }
}

/// The launched program was killed: it has exited, with what it recorded.
fn killed(model: &mut ModelInner, capture: Option<Arc<acquisition::Capture>>) {
    if model.phase != Phase::Killing {
        return;
    }
    let pid = program_ended(model, capture);
    model.phase = Phase::Exited { pid };
}

/// A program Flambé launched has ended: keep its capture, and its set and
/// functions for running it again. Returns its pid.
fn program_ended(model: &mut ModelInner, capture: Option<Arc<acquisition::Capture>>) -> u32 {
    let pid = model.target.take().map_or(0, |target| target.pid);
    let mut chosen = rpds::HashTrieMapSync::new_sync();
    for (function, probe) in model.instrumented.iter() {
        // NOTE: one on its way out is out.
        if !matches!(probe, Probe::Removing(_)) {
            chosen.insert_mut(function.clone(), Probe::Chosen);
        }
    }
    model.instrumented = chosen;
    relist(model);
    if capture.is_some() {
        model.capture = capture;
        model.viewport = Viewport::Fit;
    }
    pid
}

/// Recording began: drop the last capture and what was selected in it, follow
/// the new one, and poll it.
fn recording_started(model: &mut ModelInner, id: acquisition::CaptureId) -> Option<Command> {
    if model.phase != Phase::Starting {
        return None;
    }
    begin_recording(model, id);
    Some(Command::Poll)
}

/// Record capture `id`: drop the last capture and what was selected in it,
/// and follow the new one.
fn begin_recording(model: &mut ModelInner, id: acquisition::CaptureId) {
    model.phase = Phase::Recording { capture: id };
    model.capture = None;
    model.selected = None;
    model.call_stack = None;
    model.viewport = Viewport::Follow {
        per_column: viewport::DEFAULT,
    };
    model.notice = None;
}

/// Take a snapshot of the capture being recorded, if it is newer than the one
/// shown.
///
/// A poll that finished just as the user froze can land after
/// `CaptureFrozen`, and must not replace the frozen capture.
fn capture_advanced(model: &mut ModelInner, capture: Arc<acquisition::Capture>) {
    let current = match model.phase {
        Phase::Recording { capture: id } => capture.id() == id,
        _ => false,
    };
    let newer = model
        .capture
        .as_ref()
        .is_none_or(|old| old.id() != capture.id() || capture.generation() > old.generation());
    if current && newer {
        model.capture = Some(capture);
    }
}

/// Report a failed `op`, and go back to the phase it left from.
fn acquisition_failed(model: &mut ModelInner, op: Op, message: Arc<str>) -> Option<Command> {
    model.notice = Some(Notice::error(message));
    match op {
        Op::Attach => {
            model.phase = Phase::Detached;
            forget_target(model);
            None
        }
        Op::Launch => {
            model.phase = Phase::Detached;
            model.target = None;
            program_ended(model, None);
            None
        }
        Op::Start | Op::Freeze | Op::Kill => {
            model.phase = Phase::Idle;
            None
        }
        // The poll loop has ended, so the capture would stop updating while
        // still claiming to record. Freeze what we have.
        Op::Poll if model.phase.is_recording() => {
            model.phase = Phase::Freezing;
            Some(Command::Freeze)
        }
        Op::Poll => None,
    }
}

/// The target went away, and with it the session. Keep the capture it left, if
/// any.
///
/// Acquisition has already let go of the target, so there is nothing to
/// detach. A quit waiting on a detach finishes here. A program Flambé
/// launched that exits has done what it was run to do: it is no error.
fn session_ended(
    model: &mut ModelInner,
    message: Arc<str>,
    capture: Option<Arc<acquisition::Capture>>,
    why: Ended,
) {
    if model.launched() {
        let pid = program_ended(model, capture);
        model.phase = match why {
            Ended::Exited => Phase::Exited { pid },
            Ended::Unresponsive => {
                model.notice = Some(Notice::error(message));
                Phase::Detached
            }
        };
        return;
    }
    model.notice = Some(Notice::error(message));
    model.phase = Phase::Detached;
    forget_target(model);
    if capture.is_some() {
        model.capture = capture;
        model.viewport = Viewport::Fit;
    }
}

/// Move the keys to `pane`, and show the tab it lives in.
fn focus(model: &mut ModelInner, pane: Pane) {
    model.focus = pane;
    match pane {
        Pane::Browser => model.tab = Tab::Symbols,
        Pane::CallStack => model.tab = Tab::CallStack,
        Pane::Launch => model.tab = Tab::Launch,
        Pane::Timeline => {}
    }
    // Text being typed keeps every key, so it stops when its pane loses
    // them.
    if pane != Pane::Browser {
        model.browser.editing = false;
    }
    if pane != Pane::Launch {
        model.launch_panel.draft = None;
    }
}

/// Start typing into a field of the launch panel, which comes forward.
fn edit_launch(model: &mut ModelInner, field: LaunchField) {
    if !model.phase.is_unattached() {
        model.notice = Some(Notice::warning(
            "a process is attached: stop it before changing what to launch",
        ));
        return;
    }
    focus(model, Pane::Launch);
    model.launch_panel.field = field;
    model.launch_panel.draft = Some(launch::field_text(&model.launch, field).into());
}

/// Stop typing into the launch panel. Text that the field cannot take stays,
/// to be put right, and says why.
fn finish_launch_edit(model: &mut ModelInner, keep: bool) -> Option<Command> {
    let draft = model.launch_panel.draft.take()?;
    if !keep {
        return None;
    }
    match launch::with_field(&model.launch, model.launch_panel.field, &draft) {
        Ok(spec) => set_launch(model, Ok(spec)),
        Err(message) => {
            model.launch_panel.draft = Some(draft);
            model.notice = Some(Notice::warning(message));
            None
        }
    }
}

/// Select `frame` in the selected call's stack, or none, extending the range
/// from where the selection was if `extend`.
fn select_frame(model: &mut ModelInner, frame: Option<FrameRef>, extend: bool) {
    let Some(stack) = &mut model.call_stack else {
        return;
    };
    // NOTE: only a frame the tab lists, so a remote client cannot select one
    // that is not there.
    if frame.is_some_and(|at| stack.frame(at).is_none()) {
        return;
    }
    // The first extending move starts the range where the selection was.
    // Selecting none drops it.
    stack.anchor = match frame {
        Some(_) if extend => stack.anchor.or(stack.selected),
        _ => None,
    };
    stack.selected = frame;
}

/// Functions arrived, a target's or a program's: list what the filter shows
/// of them.
fn functions_loaded(
    model: &mut ModelInner,
    result: Result<acquisition::FunctionList, Arc<str>>,
) -> Option<Command> {
    // A read that finishes after a detach is about a target we no longer have.
    if model.functions != Functions::Loading {
        return None;
    }
    model.functions = match result {
        Ok(list) => Functions::Loaded(list),
        Err(message) => Functions::Failed(message),
    };
    // A filter typed before the attach, or kept from the last one, has shown
    // nothing of this list yet.
    show(model, Shown::All, "".into(), false);
    filter(model)
}

/// Start or stop typing into the filter. Starting brings the browser forward.
fn edit_filter(model: &mut ModelInner, on: bool) {
    model.browser.editing = on;
    if on {
        model.focus = Pane::Browser;
        model.tab = Tab::Symbols;
    }
}

/// Select the function at `address`, extending the range from where the
/// selection was if `extend`.
fn select_function(model: &mut ModelInner, address: u64, extend: bool) {
    let browser = &mut model.browser;
    // The first extending move starts the range where the selection was.
    browser.anchor = if extend {
        browser.anchor.or(browser.selected)
    } else {
        None
    };
    browser.selected = Some(address);
}

/// A probe went in, or is waiting for its module to load.
fn instrumented(model: &mut ModelInner, function: Function, placed: Placed) {
    if model.instrumented.get(&function) != Some(&Probe::Adding) {
        return;
    }
    let probe = match placed {
        Placed::On { probe, .. } => Probe::On(probe),
        Placed::Waiting(probe) => Probe::Waiting(probe),
    };
    model.instrumented.insert_mut(function, probe);
}

/// Waiting probes went on as their module loaded.
fn probes_placed(model: &mut ModelInner, placed: &[(acquisition::ProbeId, u64)]) {
    let waiting: Vec<(Function, acquisition::ProbeId)> = model
        .instrumented
        .iter()
        .filter_map(|(function, probe)| match probe {
            Probe::Waiting(probe) => Some((function.clone(), *probe)),
            _ => None,
        })
        .collect();
    for (function, probe) in waiting {
        if placed.iter().any(|(p, _)| *p == probe) {
            model.instrumented.insert_mut(function, Probe::On(probe));
        }
    }
}

/// A probe could not go in: the function leaves the instrumented set.
fn instrument_failed(model: &mut ModelInner, function: Function, message: Arc<str>) {
    if model.instrumented.get(&function) == Some(&Probe::Adding) {
        model.instrumented.remove_mut(&function);
        relist(model);
    }
    model.notice = Some(Notice::error(message));
}

/// A probe could not come out: it is still on.
fn uninstrument_failed(
    model: &mut ModelInner,
    function: Function,
    probe: acquisition::ProbeId,
    message: Arc<str>,
) {
    if model.instrumented.get(&function) == Some(&Probe::Removing(probe)) {
        model.instrumented.insert_mut(function, Probe::On(probe));
    }
    model.notice = Some(Notice::error(message));
}

/// Select `call`, if it is in the capture on screen, or select none.
///
/// Only in a frozen capture. While recording, the capture is replaced every
/// poll, and a depth can shift under a call that was running when recording
/// began (see `flambe_acquisition::callindex`, "Levels").
///
/// Returns whether the selection is now `call`.
fn select_call(model: &mut ModelInner, call: Option<acquisition::CallRef>) -> bool {
    let Some(call) = call else {
        model.selected = None;
        model.call_stack = None;
        return true;
    };
    let frozen = model.capture.as_ref().filter(|c| c.is_frozen());
    let Some(stack) = frozen.and_then(|c| CallStack::new(c, call)) else {
        return false;
    };
    // Selecting the call already selected keeps the frame selected in
    // its stack.
    if model.selected != Some(call) {
        model.selected = Some(call);
        model.call_stack = Some(stack);
    }
    true
}

/// Show `viewport`, on the grid and a zoom step, if there is a capture to show.
fn set_viewport(model: &mut ModelInner, viewport: Viewport) {
    if model.capture.is_some() {
        model.viewport = viewport.snapped();
    }
}

/// The target is gone: its functions and its probes went with it. The filter,
/// and whether only the instrumented set is listed, are the user's, and stay.
fn forget_target(model: &mut ModelInner) {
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
fn filter(model: &mut ModelInner) -> Option<Command> {
    // Whatever happens next, an answer still on its way is to a
    // question no longer asked.
    model.browser.scan += 1;
    let text = Arc::clone(&model.browser.filter);
    let Some(functions) = model.functions.loaded().cloned() else {
        show(model, Shown::All, text, false);
        return None;
    };
    if model.browser.only_instrumented {
        let addresses = listed_addresses(&functions, &model.instrumented);
        let shown = browser::instrumented(&functions, addresses, &text);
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
    // Only a whole answer can be searched in place of the list, and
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
fn show(model: &mut ModelInner, shown: Shown, filter: Arc<str>, partial: bool) {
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
fn relist(model: &mut ModelInner) {
    let browser = &model.browser;
    if !browser.only_instrumented {
        return;
    }
    let Some(functions) = model.functions.loaded().cloned() else {
        return;
    };
    let listed = |shown: &Shown, address: Option<u64>| shown.row(functions.position(address?)?);
    let was = listed(&browser.shown, browser.selected);
    let addresses = listed_addresses(&functions, &model.instrumented);
    let shown = browser::instrumented(&functions, addresses, &browser.filter);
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
fn reselect(model: &mut ModelInner) {
    let browser = &model.browser;
    let Some(functions) = model.functions.loaded() else {
        model.browser.selected = None;
        return;
    };
    // Asked of the function, not of the list. The first matches of a
    // scan need not hold a selection that the whole answer will.
    let kept = browser.selected.is_some_and(|address| {
        let shown = functions
            .position(address)
            .is_some_and(|entry| browser::shows(&functions.entries()[entry], &browser.filter));
        let set = &model.instrumented;
        shown
            && (!browser.only_instrumented
                || set.contains_key(&Function::listed(functions, address)))
    });
    if kept {
        return;
    }
    let first = browser.shown.entry(0, functions.len());
    model.browser.selected = first.map(|entry| functions.entries()[entry].address);
    model.browser.anchor = None;
}

/// The addresses in `functions` of the instrumented set's functions in its
/// module.
fn listed_addresses(
    functions: &acquisition::FunctionList,
    set: &rpds::HashTrieMapSync<Function, Probe>,
) -> Vec<u64> {
    set.keys().filter_map(|f| f.address_in(functions)).collect()
}

/// The functions at `addresses`, as the browser or the call stack lists them.
/// An address that neither lists is no function the user can see, and says so.
fn functions_at(model: &mut ModelInner, addresses: &[u64]) -> Vec<Function> {
    let functions: Vec<Function> = addresses
        .iter()
        .filter_map(|&address| model.function_at(address))
        .collect();
    if functions.len() < addresses.len() {
        model.notice = Some(Notice::warning(
            "no function the symbols or the call stack list is at that address",
        ));
    }
    functions
}

/// Add these functions to the instrumented set, as one command, and list it
/// again if only it is listed. Those already in it, or on their way in or out,
/// are left alone.
fn instrument(model: &mut ModelInner, addresses: &[u64]) -> Option<Command> {
    if model.phase.is_unattached() && model.functions.loaded().is_some() {
        choose(model, addresses);
        return None;
    }
    let busy = match model.phase {
        Phase::Launching => Some("the program is starting"),
        Phase::Killing => Some("the program is being killed"),
        Phase::Detached | Phase::Exited { .. } | Phase::Attaching { .. } | Phase::Detaching => {
            Some("not attached to a process")
        }
        _ => None,
    };
    if let Some(busy) = busy {
        model.notice = Some(Notice::warning(busy));
        return None;
    }
    let mut adding = Vec::new();
    for function in functions_at(model, addresses) {
        // This also skips a function the batch names twice.
        if !model.instrumented.contains_key(&function) {
            model
                .instrumented
                .insert_mut(function.clone(), Probe::Adding);
            adding.push(function);
        }
    }
    relist(model);
    (!adding.is_empty()).then_some(Command::Instrument(adding))
}

/// With no process, add these functions to the set as chosen: they go on as
/// the next launch starts.
fn choose(model: &mut ModelInner, addresses: &[u64]) {
    for function in functions_at(model, addresses) {
        if !model.instrumented.contains_key(&function) {
            model.instrumented.insert_mut(function, Probe::Chosen);
        }
    }
    relist(model);
}

/// Take these functions out of the instrumented set, as one command. Those not
/// in it, or on their way in or out, are left alone; those only chosen, with no
/// probe yet, come out at once.
fn uninstrument(model: &mut ModelInner, addresses: &[u64]) -> Option<Command> {
    let mut removing = Vec::new();
    for function in functions_at(model, addresses) {
        if model.instrumented.get(&function) == Some(&Probe::Chosen) {
            model.instrumented.remove_mut(&function);
            continue;
        }
        let standing = model.instrumented.get(&function).and_then(Probe::standing);
        if let Some(probe) = standing {
            model
                .instrumented
                .insert_mut(function.clone(), Probe::Removing(probe));
            removing.push((function, probe));
        }
    }
    relist(model);
    (!removing.is_empty()).then_some(Command::Uninstrument(removing))
}

/// Let go of the process. One Flambé launched is killed: its output is on
/// pipes Flambé holds, and Flambé started it.
fn detach(model: &mut ModelInner) -> Option<Command> {
    match model.phase {
        Phase::Idle | Phase::Starting | Phase::Recording { .. } | Phase::Freezing
            if model.launched() =>
        {
            model.phase = Phase::Killing;
            Some(Command::Kill)
        }
        Phase::Idle | Phase::Starting | Phase::Recording { .. } | Phase::Freezing => {
            model.phase = Phase::Detaching;
            Some(Command::Detach)
        }
        // Attaching or Launching: the reply decides (see `Attached` and
        // `Launched`). Otherwise there is nothing to do.
        _ => None,
    }
}

/// How much of a copied text the notice repeats, in characters.
const COPIED: usize = 60;

/// `text`, or if it is longer than `most` characters, its start and an
/// ellipsis.
fn ellipsis(text: &str, most: usize) -> String {
    match text.char_indices().nth(most) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

/// The reducer uniflow runs: [`reduce`], then the command as an effect.
pub fn reducer(model: Model, action: Action) -> (Model, uniflow::Effect<Action, Deps>) {
    let before = model.phase;
    let (model, command) = reduce(model, action);
    if model.phase != before {
        tracing::debug!(from = ?before, to = ?model.phase, "phase changed");
    }
    (model, command.map_or_else(uniflow::Effect::none, effect))
}

/// Turn a command into the effect that carries it out.
pub fn effect(command: Command) -> uniflow::Effect<Action, Deps> {
    uniflow::Effect::new(move |context: uniflow::Context<Action, Deps>| async move {
        let acquisition = context.deps().acquisition.clone();
        match command {
            Command::Attach(pid) => context.dispatch(match acquisition.attach(pid).await {
                Ok(target) => Action::Attached(target),
                Err(failure) => failed(Op::Attach, failure),
            }),
            Command::Start => context.dispatch(match acquisition.start().await {
                Ok(id) => Action::RecordingStarted(id),
                Err(failure) => failed(Op::Start, failure),
            }),
            Command::Poll => poll(&context, &acquisition).await,
            Command::Freeze => context.dispatch(match acquisition.freeze().await {
                Ok(capture) => Action::CaptureFrozen(capture),
                Err(failure) => failed(Op::Freeze, failure),
            }),
            Command::Detach => {
                acquisition.detach().await;
                context.dispatch(Action::Detached);
            }
            Command::LoadFunctions => {
                let read = context.deps().functions.clone();
                context.dispatch(Action::FunctionsLoaded(
                    load_functions(&acquisition, read).await,
                ));
            }
            Command::Launch { spec, functions } => {
                run_launched(&context, &acquisition, spec, functions).await
            }
            Command::Kill => context.dispatch(match acquisition.kill().await {
                Ok(capture) => Action::Killed(capture),
                Err(failure) => failed(Op::Kill, failure),
            }),
            Command::ReadProgram(program) => {
                let read = context.deps().functions.clone();
                let result = read_program(read, Arc::clone(&program)).await;
                context.dispatch(Action::ProgramRead { program, result });
            }
            Command::Filter {
                scan: ticket,
                functions,
                filter,
                within,
            } => scan(context, ticket, functions, filter, within).await,
            Command::Instrument(functions) => {
                instrument_each(&context, &acquisition, functions).await
            }
            Command::Uninstrument(probes) => {
                uninstrument_each(&context, &acquisition, probes).await
            }
            Command::Copy(text) => {
                let clipboard = context.deps().clipboard.clone();
                let copied = Arc::clone(&text);
                let result = tokio::task::spawn_blocking(move || clipboard(&copied))
                    .await
                    .unwrap_or_else(|e| Err(format!("the copy did not finish: {e}")));
                context.dispatch(Action::Copied(
                    result.map(|()| text).map_err(|why| why.into()),
                ));
            }
        }
    })
}

/// Launch the program, then watch it: once it has gone while nothing was
/// recording, say so.
async fn run_launched(
    context: &uniflow::Context<Action, Deps>,
    acquisition: &Acquisition,
    spec: acquisition::LaunchSpec,
    functions: Vec<Function>,
) {
    match acquisition.launch(spec, functions).await {
        Ok(launched) => context.dispatch(Action::Launched(launched)),
        Err(failure) => return context.dispatch(failed(Op::Launch, failure)),
    }
    if let Err(failure) = acquisition.watch().await {
        context.dispatch(failed(Op::Poll, failure));
    }
}

/// Poll the capture every [`POLL_INTERVAL`] until it stops recording, and
/// report each snapshot.
async fn poll(context: &uniflow::Context<Action, Deps>, acquisition: &Acquisition) {
    loop {
        let began = Instant::now();
        match acquisition.poll().await {
            Ok(Some(polled)) => {
                context.dispatch(Action::CaptureAdvanced(polled.capture));
                if !polled.placed.is_empty() {
                    context.dispatch(Action::ProbesPlaced(polled.placed.into()));
                }
            }
            // Not recording any more: the freeze has happened.
            Ok(None) => return,
            Err(failure) => {
                context.dispatch(failed(Op::Poll, failure));
                return;
            }
        }
        tokio::time::sleep(POLL_INTERVAL.saturating_sub(began.elapsed())).await;
    }
}

/// Instrument a batch one function at a time, and report each as it lands. So
/// its rows turn on one by one, and one that fails leaves the rest to go on.
async fn instrument_each(
    context: &uniflow::Context<Action, Deps>,
    acquisition: &Acquisition,
    functions: Vec<Function>,
) {
    for function in functions {
        context.dispatch(match acquisition.instrument(function.clone()).await {
            Ok(placed) => Action::Instrumented { function, placed },
            Err(failure) => failed_probe(failure, |message| Action::InstrumentFailed {
                function,
                message,
            }),
        })
    }
}

/// Remove a batch of probes one at a time, and report each as it comes off.
async fn uninstrument_each(
    context: &uniflow::Context<Action, Deps>,
    acquisition: &Acquisition,
    probes: Vec<(Function, acquisition::ProbeId)>,
) {
    for (function, probe) in probes {
        context.dispatch(match acquisition.uninstrument(probe).await {
            Ok(()) => Action::Uninstrumented { function },
            Err(failure) => failed_probe(failure, |message| Action::UninstrumentFailed {
                function,
                probe,
                message,
            }),
        })
    }
}

/// Ask acquisition for the main executable, then read its functions on a
/// blocking thread: demangling a large binary's symbol table takes a while.
async fn load_functions(
    acquisition: &Acquisition,
    read: FunctionSource,
) -> Result<acquisition::FunctionList, Arc<str>> {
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
        Ok(list) => tracing::info!(
            module = %name,
            functions = list.len(),
            ms = began.elapsed().as_millis() as u64,
            "functions read"
        ),
        Err(e) => tracing::warn!(module = %name, "could not read functions: {e}"),
    }
    result.map_err(Arc::from)
}

/// Read `program`'s functions from its file, with no process, on a blocking
/// thread.
///
/// They are read as if the program were loaded at 0, so an entry's address is
/// its offset into the module, and the name is the file's own, through any
/// symlink, which is the name the module has once it runs.
async fn read_program(
    read: FunctionSource,
    program: Arc<str>,
) -> Result<acquisition::FunctionList, Arc<str>> {
    let began = Instant::now();
    let result = tokio::task::spawn_blocking(move || {
        let module = program_module(&program)?;
        read(&module)
    })
    .await
    .unwrap_or_else(|e| Err(format!("reading the symbol table panicked: {e}")));
    match &result {
        Ok(list) => tracing::info!(
            module = %list.module(),
            functions = list.len(),
            ms = began.elapsed().as_millis() as u64,
            "functions read from disk"
        ),
        Err(e) => tracing::warn!("could not read a program's functions: {e}"),
    }
    result.map_err(Arc::from)
}

/// `program` as a module loaded at 0, named as it will be when it runs.
fn program_module(program: &str) -> Result<acquisition::Module, String> {
    let path = std::fs::canonicalize(program).map_err(|e| format!("{program}: {e}"))?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| format!("{program} names no file"))?;
    Ok(acquisition::Module {
        name: name.into(),
        path: Some(path.into()),
        base: 0,
        size: 0,
    })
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
    context: uniflow::Context<Action, Deps>,
    ticket: u64,
    functions: acquisition::FunctionList,
    filter: Arc<str>,
    within: Shown,
) {
    let scans = context.deps().scans.clone();
    scans.begin(ticket);
    let began = Instant::now();
    let found = tokio::task::spawn_blocking(move || {
        scan_on_every_core(&context, &scans, ticket, &functions, &filter, &within)
    })
    .await;
    match found {
        Ok(Some(rows)) => tracing::debug!(
            rows,
            us = began.elapsed().as_micros() as u64,
            "functions filtered"
        ),
        Ok(None) => tracing::debug!("a filter scan was overtaken"),
        Err(e) => tracing::warn!("filtering the functions panicked: {e}"),
    }
}

/// The blocking half of [`scan`]: dispatch the first matches, then all of
/// them, and return how many there are. `None` if a newer scan overtook this
/// one.
fn scan_on_every_core(
    context: &uniflow::Context<Action, Deps>,
    scans: &FilterScans,
    ticket: u64,
    functions: &acquisition::FunctionList,
    filter: &Arc<str>,
    within: &Shown,
) -> Option<usize> {
    let filtered = |shown: Shown, complete: bool| Action::Filtered {
        scan: ticket,
        filter: Arc::clone(filter),
        shown,
        complete,
    };
    if filter.is_empty() {
        context.dispatch(filtered(Shown::All, true));
        return Some(functions.len());
    }
    let rows = within.len(functions.len());
    let threads = scan_threads(rows);
    let piece = rows.div_ceil(threads).max(1);
    let scan_piece = |index: usize| {
        let rows = (index * piece).min(rows)..((index + 1) * piece).min(rows);
        let mut reported = false;
        browser::scan_rows(functions, filter, within, rows, |matches| {
            if !scans.is_latest(ticket) {
                return ControlFlow::Break(());
            }
            // Only the first piece's matches are the first of the whole
            // scan's.
            if index == 0 && !reported && matches.len() >= FIRST_MATCHES {
                reported = true;
                context.dispatch(filtered(Shown::from(matches.to_vec()), false));
            }
            ControlFlow::Continue(())
        })
    };
    // Joined in row order, so the indices stay ascending.
    let pieces = on_threads(threads, scan_piece);
    let matches = pieces.into_iter().collect::<Option<Vec<_>>>()?.concat();
    let found = matches.len();
    context.dispatch(filtered(Shown::from(matches), true));
    Some(found)
}

/// How many threads to scan `rows` on: one a core, but with at least
/// [`ROWS_PER_THREAD`] rows each, and never none.
fn scan_threads(rows: usize) -> usize {
    std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(rows / ROWS_PER_THREAD)
        .max(1)
}

/// Run `work` for every index below `threads`, the first on this thread and
/// each other on one of its own, and return the results in index order.
fn on_threads<T: Send>(threads: usize, work: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let work = &work;
    std::thread::scope(|scope| {
        let others: Vec<_> = (1..threads)
            .map(|index| scope.spawn(move || work(index)))
            .collect();
        let first = work(0);
        let joined = others.into_iter().map(|other| match other.join() {
            Ok(result) => result,
            Err(panic) => std::panic::resume_unwind(panic),
        });
        std::iter::once(first).chain(joined).collect()
    })
}

/// An instrumenting call failed. An ended session is the session's news, not
/// the probe's, so it is reported as such.
fn failed_probe(failure: Failure, probe: impl FnOnce(Arc<str>) -> Action) -> Action {
    match failure {
        Failure::Failed(message) => probe(message),
        Failure::Ended {
            message,
            capture,
            why,
        } => Action::SessionEnded {
            message,
            capture,
            why,
        },
    }
}

/// The action a failed acquisition call reports.
fn failed(op: Op, failure: Failure) -> Action {
    match failure {
        Failure::Failed(message) => Action::AcquisitionFailed { op, message },
        Failure::Ended {
            message,
            capture,
            why,
        } => Action::SessionEnded {
            message,
            capture,
            why,
        },
    }
}

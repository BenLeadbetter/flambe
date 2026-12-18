//! A stand-in for the application's reducer, for the intents the components'
//! tests follow to their next props.
//!
//! flambe-tui knows no application, and its tests do not run one: they check
//! a component's intents, and take its props from fixture states. A test that
//! walks a component through several steps needs the next props each intent
//! leads to, and these make them as `flambe-app` does, for the few intents
//! those tests send. Anything else leaves the model as it was.
//!
//! NOTE: fixtures only. What the application does with an intent is tested
//! in flambe-app, and what a component asks for is tested here: this only
//! keeps the steps between them realistic. The binary's `src/composed.rs`
//! compiles this file too, and checks it against the real reducer for every
//! intent it handles: a change there that this no longer matches fails there.

use std::sync::Arc;

use flambe_core as core;

use core::Intent;
use core::browser::Shown;
use core::callstack::{CallStack, FrameRef};
use core::model::{Function, ModelInner, Probe};
use core::viewport::Viewport;

/// What the application's reducer makes of `intent`, for the intents the
/// tests follow. Asks for no effects.
pub fn reduce(model: core::Model, intent: Intent) -> (core::Model, uniflow::Effect<Intent, ()>) {
    let mut model = model;
    apply(Arc::make_mut(&mut model), intent);
    (model, uniflow::Effect::none())
}

fn apply(model: &mut ModelInner, intent: Intent) {
    match intent {
        Intent::SetViewport { viewport } => set_viewport(model, viewport),
        Intent::SelectCall {
            thread,
            depth,
            index,
            viewport,
        } => {
            let call = core::CallRef {
                thread: core::ThreadId(thread),
                depth,
                index,
            };
            if select_call(model, call)
                && let Some(viewport) = viewport
            {
                set_viewport(model, viewport);
            }
        }
        Intent::ClearCall => {
            model.selected = None;
            model.call_stack = None;
        }
        Intent::SelectFrame {
            stack,
            frame,
            extend,
        } => select_frame(model, Some(FrameRef { stack, frame }), extend),
        Intent::ClearFrame => select_frame(model, None, false),
        Intent::SelectFunction { address, extend } => select_function(model, address, extend),
        Intent::SetFilter { text } => {
            model.browser.filter = text.into();
            model.browser.anchor = None;
            filter(model);
        }
        Intent::FilterInstrumented { on } => {
            model.browser.only_instrumented = on;
            model.browser.anchor = None;
            filter(model);
        }
        Intent::Instrument { address } => instrument(model, &[address]),
        Intent::InstrumentAll { addresses } => instrument(model, &addresses),
        Intent::Uninstrument { address } => uninstrument(model, &[address]),
        Intent::UninstrumentAll { addresses } => uninstrument(model, &addresses),
        _ => {}
    }
}

/// `list` read: what the application's model holds once a target's or a
/// program's functions have loaded, all of them listed.
pub fn listed(model: core::Model, list: core::FunctionList) -> core::Model {
    let mut model = model;
    let inner = Arc::make_mut(&mut model);
    inner.functions = core::Functions::Loaded(list);
    filter(inner);
    model
}

fn set_viewport(model: &mut ModelInner, viewport: Viewport) {
    if model.capture.is_some() {
        model.viewport = viewport.snapped();
    }
}

/// Select `call` and build its stack, if the capture is frozen and holds it.
/// Selecting the call already selected keeps its frame.
fn select_call(model: &mut ModelInner, call: core::CallRef) -> bool {
    let frozen = model.capture.as_ref().filter(|c| c.is_frozen());
    let Some(stack) = frozen.and_then(|c| CallStack::build(c, call)) else {
        return false;
    };
    if model.selected != Some(call) {
        model.selected = Some(call);
        model.call_stack = Some(stack);
    }
    true
}

fn select_frame(model: &mut ModelInner, frame: Option<FrameRef>, extend: bool) {
    let Some(stack) = &mut model.call_stack else {
        return;
    };
    if frame.is_some_and(|at| stack.frame(at).is_none()) {
        return;
    }
    stack.anchor = match frame {
        Some(_) if extend => stack.anchor.or(stack.selected),
        _ => None,
    };
    stack.selected = frame;
}

fn select_function(model: &mut ModelInner, address: u64, extend: bool) {
    let browser = &mut model.browser;
    browser.anchor = if extend {
        browser.anchor.or(browser.selected)
    } else {
        None
    };
    browser.selected = Some(address);
}

/// Show what the filter shows, at once: the scan the application runs as an
/// effect, answered on the spot.
fn filter(model: &mut ModelInner) {
    let text = Arc::clone(&model.browser.filter);
    let shown = match model.functions.loaded() {
        None => Shown::All,
        Some(functions) if model.browser.only_instrumented => {
            instrumented(functions, &model.instrumented, &text)
        }
        Some(_) if text.is_empty() => Shown::All,
        Some(functions) => scan(functions, &text),
    };
    let browser = &mut model.browser;
    browser.shown = shown;
    browser.shown_for = text;
    browser.shown_only_instrumented = browser.only_instrumented;
    browser.partial = false;
    reselect(model);
}

/// The entries whose names hold `filter`, in either case.
fn scan(functions: &core::FunctionList, filter: &str) -> Shown {
    let entries: Vec<u32> = functions
        .entries()
        .iter()
        .enumerate()
        .filter(|(_, entry)| shows(entry, filter))
        .map(|(at, _)| at as u32)
        .collect();
    Shown::from(entries)
}

/// The instrumented functions `filter` shows, in list order.
fn instrumented(
    functions: &core::FunctionList,
    set: &rpds::HashTrieMapSync<Function, Probe>,
    filter: &str,
) -> Shown {
    let mut entries: Vec<u32> = set
        .keys()
        .filter_map(|function| function.address_in(functions))
        .filter_map(|address| functions.position(address))
        .filter(|&entry| shows(&functions.entries()[entry], filter))
        .map(|entry| entry as u32)
        .collect();
    entries.sort_unstable();
    entries.dedup();
    Shown::from(entries)
}

fn shows(entry: &core::FunctionEntry, filter: &str) -> bool {
    entry
        .name
        .to_ascii_lowercase()
        .contains(&filter.to_ascii_lowercase())
}

/// Keep the selection if the filter still shows it, or move it to the first
/// row.
fn reselect(model: &mut ModelInner) {
    let Some(functions) = model.functions.loaded() else {
        model.browser.selected = None;
        return;
    };
    let browser = &model.browser;
    let kept = browser.selected.is_some_and(|address| {
        let shown = functions
            .position(address)
            .is_some_and(|entry| shows(&functions.entries()[entry], &browser.filter));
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

/// Choose the functions at `addresses` (with no process) or start adding
/// them (attached).
fn instrument(model: &mut ModelInner, addresses: &[u64]) {
    let probe = if model.phase.is_unattached() {
        Probe::Chosen
    } else {
        Probe::Adding
    };
    for function in functions_at(model, addresses) {
        if !model.instrumented.contains_key(&function) {
            model.instrumented.insert_mut(function, probe);
        }
    }
    relist(model);
}

/// Drop a chosen function, or start removing one that is traced.
fn uninstrument(model: &mut ModelInner, addresses: &[u64]) {
    for function in functions_at(model, addresses) {
        match model.instrumented.get(&function).copied() {
            Some(Probe::Chosen) => {
                model.instrumented.remove_mut(&function);
            }
            Some(probe) => {
                if let Some(standing) = probe.standing() {
                    model
                        .instrumented
                        .insert_mut(function, Probe::Removing(standing));
                }
            }
            None => {}
        }
    }
    relist(model);
}

fn functions_at(model: &ModelInner, addresses: &[u64]) -> Vec<Function> {
    addresses
        .iter()
        .filter_map(|&address| model.function_at(address))
        .collect()
}

/// With only the instrumented set listed, list it again as it changes.
fn relist(model: &mut ModelInner) {
    if model.browser.only_instrumented {
        filter(model);
    }
}

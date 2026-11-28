//! From the model to the props of the UI's root: the only code in the UI that
//! sees the whole model.
//!
//! A component is mounted on a reader of its own props and does not know where
//! they come from. Here the [`Shell`](crate::Shell)'s are built from the
//! model, and from them each composite hands its children zooms of its own.
//!
//! Each selector zooms into the parts of the model it shows, narrows each to
//! what it reads of it, and composes the props with [`uniflow::with`]. uniflow
//! rebuilds a derived reader only when a reader it is built from changed, and
//! stops when the result is `==` to the last one, so props are rebuilt only
//! when what they show changed: a recording's polls, which move the capture on,
//! never reach the key bar's.
//!
//! NOTE: never `model.map(..)` of the whole model: that reruns on every change,
//! about 30 times a second while recording.

use uniflow::{Reader, with};

use flambe_app as app;

use crate::{browser, callstack, inspector, keybar, launch, shell, status, tab, timeline};

/// A lens on a part of the model, through the [`Arc`](std::sync::Arc) it is
/// shared by: `part!(phase)`, `part!(launch.program)`.
macro_rules! part {
    ($($field:tt).+) => {
        uniflow::lens::arc(uniflow::field!(app::ModelInner, $($field).+))
    };
}

/// The props of the whole UI.
pub fn shell(model: &Reader<app::Model>) -> Reader<shell::Props> {
    with((
        timeline(model),
        with((inspector(model), tab(model))),
        with((notice(model), status(model), keys(model))),
    ))
    .map(
        |(timeline, (inspector, tab), (notice, status, keys))| shell::Props {
            timeline,
            inspector,
            tab,
            notice,
            status,
            keys,
        },
    )
}

/// The [`shell`]'s props for `model`, read once: what remote control's
/// `screen` draws.
pub fn shell_of(model: &app::Model) -> shell::Props {
    read(shell, model)
}

/// A selector's props for `model`, read once.
pub fn read<P: uniflow::Value>(
    select: fn(&Reader<app::Model>) -> Reader<P>,
    model: &app::Model,
) -> P {
    use uniflow::Read;

    let state = uniflow::State::new(model.clone());
    select(&state.reader()).get()
}

pub fn timeline(model: &Reader<app::Model>) -> Reader<timeline::Props> {
    let shown = with((
        model.zoom(part!(phase)),
        model.zoom(part!(capture)),
        model.zoom(part!(selected)),
    ));
    let around = with((
        focused(model, app::Pane::Timeline),
        model.zoom(part!(viewport)),
        model
            .zoom(part!(instrumented))
            .map(|set| timeline::counts(&set)),
    ));
    with((shown, around)).map(
        |((phase, capture, selected), (focused, viewport, (instrumented, pending)))| {
            timeline::Props {
                phase,
                capture,
                selected,
                focused,
                viewport,
                instrumented,
                pending,
            }
        },
    )
}

pub fn inspector(model: &Reader<app::Model>) -> Reader<inspector::Props> {
    with((model.zoom(part!(capture)), model.zoom(part!(selected))))
        .map(|(capture, selected)| inspector::Props { capture, selected })
}

/// The tab area's props: which of its children is shown, and each child's.
pub fn tab(model: &Reader<app::Model>) -> Reader<tab::Props> {
    with((
        model.zoom(part!(tab)),
        launch(model),
        browser(model),
        call_stack(model),
    ))
    .map(|(shown, launch, browser, call_stack)| tab::Props {
        shown,
        launch,
        browser,
        call_stack,
    })
}

pub fn launch(model: &Reader<app::Model>) -> Reader<launch::Props> {
    let config = model.zoom(part!(launch));
    let run = with((
        model.zoom(part!(phase)),
        config.map(|config| !config.program.is_empty()),
        launched(model),
    ))
    .map(|(phase, program, launched)| launch::run(phase, program, launched));
    with((
        config,
        model.zoom(part!(launch_panel)),
        focused(model, app::Pane::Launch),
        run,
    ))
    .map(|(launch, panel, focused, run)| launch::Props {
        launch,
        field: panel.field,
        draft: panel.draft,
        focused,
        run,
    })
}

/// Cheap whatever the size of the target: the rows are an index, built from
/// three shared values.
pub fn browser(model: &Reader<app::Model>) -> Reader<browser::Props> {
    with((
        model.zoom(part!(browser)),
        focused(model, app::Pane::Browser),
        model.zoom(part!(functions)),
        model.zoom(part!(instrumented)),
    ))
    .map(|(browser, focused, functions, instrumented)| {
        browser::props(&browser, focused, &functions, instrumented)
    })
}

/// Cheap: the stack was built when the call was selected, and is shared.
pub fn call_stack(model: &Reader<app::Model>) -> Reader<callstack::Props> {
    with((
        model.zoom(part!(call_stack)),
        model.zoom(part!(instrumented)),
        focused(model, app::Pane::CallStack),
    ))
    .map(|(stack, instrumented, focused)| callstack::Props {
        stack,
        instrumented,
        focused,
    })
}

pub fn notice(model: &Reader<app::Model>) -> Reader<Option<app::Notice>> {
    model.zoom(part!(notice))
}

pub fn status(model: &Reader<app::Model>) -> Reader<status::Props> {
    with((
        model.zoom(part!(phase)),
        model.zoom(part!(target)),
        model.zoom(part!(capture)),
    ))
    .map(|(phase, target, capture)| status::Props {
        phase,
        target,
        capture,
    })
}

/// Each input narrowed to what the bar reads of it first, so a capture's
/// polls (which change `capture`, but not whether it is a frozen one with
/// calls) never reach the bar.
pub fn keys(model: &Reader<app::Model>) -> Reader<keybar::Props> {
    let inputs = with((
        model.zoom(part!(target)).map(|t| t.is_some()),
        model.zoom(part!(functions)).map(|f| f.loaded().is_some()),
        model.zoom(part!(browser.editing)),
        model.zoom(part!(launch_panel.draft)).map(|d| d.is_some()),
        model.zoom(part!(launch.program)).map(|p| !p.is_empty()),
    ));
    let state = with((
        model.zoom(part!(phase)),
        launched(model),
        model
            .zoom(part!(capture))
            .map(|c| c.is_some_and(|c| c.is_frozen() && !c.calls().is_empty())),
        model.zoom(part!(focus)),
        model.zoom(part!(call_stack)).map(|s| s.is_some()),
    ));
    with((inputs, state)).map(
        |(
            (attached, listed, editing, editing_launch, program),
            (phase, launched, frozen_calls, focus, selected),
        )| {
            let recording = phase.is_recording();
            keybar::Props {
                attached,
                listed,
                editing,
                editing_launch,
                can_launch: phase.is_unattached() && program,
                exited: matches!(phase, app::Phase::Exited { .. }),
                can_kill: launched,
                recording,
                frozen: !recording && frozen_calls,
                focus,
                selected,
            }
        },
    )
}

/// Whether the pane with the focus is `pane`.
fn focused(model: &Reader<app::Model>, pane: app::Pane) -> Reader<bool> {
    model.zoom(part!(focus)).map(move |focus| focus == pane)
}

/// Whether the process attached to is one Flambé launched.
fn launched(model: &Reader<app::Model>) -> Reader<bool> {
    model
        .zoom(part!(target))
        .map(|target| target.is_some_and(|t| t.kind == app::TargetKind::Launched))
}

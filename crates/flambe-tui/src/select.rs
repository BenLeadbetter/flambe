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

/// One reader of each part of the model the UI shows, zoomed once and shared
/// by every selector: a model change runs one zoom per part, however many
/// props read it.
struct Parts {
    phase: Reader<app::Phase>,
    target: Reader<Option<app::Target>>,
    capture: Reader<Option<std::sync::Arc<flambe_acquisition::Capture>>>,
    selected: Reader<Option<flambe_acquisition::CallRef>>,
    call_stack: Reader<Option<app::CallStack>>,
    focus: Reader<app::Pane>,
    tab: Reader<app::Tab>,
    viewport: Reader<app::viewport::Viewport>,
    notice: Reader<Option<app::Notice>>,
    functions: Reader<app::Functions>,
    browser: Reader<app::Browser>,
    launch: Reader<flambe_acquisition::LaunchSpec>,
    launch_panel: Reader<app::model::LaunchPanel>,
    instrumented: Reader<rpds::HashTrieMapSync<app::Function, app::Probe>>,
    /// Whether the process attached to is one Flambé launched.
    launched: Reader<bool>,
}

impl Parts {
    fn new(model: &Reader<app::Model>) -> Parts {
        let target = model.zoom(part!(target));
        Parts {
            phase: model.zoom(part!(phase)),
            launched: target
                .map(|target| target.is_some_and(|t| t.kind == app::TargetKind::Launched)),
            target,
            capture: model.zoom(part!(capture)),
            selected: model.zoom(part!(selected)),
            call_stack: model.zoom(part!(call_stack)),
            focus: model.zoom(part!(focus)),
            tab: model.zoom(part!(tab)),
            viewport: model.zoom(part!(viewport)),
            notice: model.zoom(part!(notice)),
            functions: model.zoom(part!(functions)),
            browser: model.zoom(part!(browser)),
            launch: model.zoom(part!(launch)),
            launch_panel: model.zoom(part!(launch_panel)),
            instrumented: model.zoom(part!(instrumented)),
        }
    }

    /// Whether the pane with the focus is `pane`.
    fn focused(&self, pane: app::Pane) -> Reader<bool> {
        self.focus.map(move |focus| focus == pane)
    }
}

/// A public selector from the model, over a [`Parts`] of its own, and the one
/// over shared `Parts` that [`shell`] uses.
macro_rules! selector {
    ($(#[$doc:meta])* $name:ident, $of:ident -> $props:ty) => {
        $(#[$doc])*
        pub fn $name(model: &Reader<app::Model>) -> Reader<$props> {
            $of(&Parts::new(model))
        }
    };
}

selector!(
    /// The props of the whole UI.
    shell, shell_from -> shell::Props
);
selector!(timeline, timeline_of -> timeline::Props);
selector!(inspector, inspector_of -> inspector::Props);
selector!(
    /// The tab area's props: which of its children is shown, and each child's.
    tab, tab_of -> tab::Props
);
selector!(launch, launch_of -> launch::Props);
selector!(
    /// Cheap whatever the size of the target: the rows are an index, built
    /// from three shared values.
    browser, browser_of -> browser::Props
);
selector!(
    /// Cheap: the stack was built when the call was selected, and is shared.
    call_stack, call_stack_of -> callstack::Props
);
selector!(notice, notice_of -> Option<app::Notice>);
selector!(status, status_of -> status::Props);
selector!(
    /// Each input narrowed to what the bar reads of it first, so a capture's
    /// polls (which change `capture`, but not whether it is a frozen one with
    /// calls) never reach the bar.
    keys, keys_of -> keybar::Props
);

fn shell_from(parts: &Parts) -> Reader<shell::Props> {
    with((
        shared(timeline_of(parts)),
        with((shared(inspector_of(parts)), shared(tab_of(parts)))),
        with((notice_of(parts), shared(status_of(parts)), keys_of(parts))),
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

/// A child's props as its parent holds them: shared, so copying the parent's
/// copies a reference.
fn shared<P: uniflow::Value>(props: Reader<P>) -> Reader<std::sync::Arc<P>> {
    props.map(std::sync::Arc::new)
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

fn timeline_of(parts: &Parts) -> Reader<timeline::Props> {
    let shown = with((
        parts.phase.clone(),
        parts.capture.clone(),
        parts.selected.clone(),
    ));
    let around = with((
        parts.focused(app::Pane::Timeline),
        parts.viewport.clone(),
        parts.instrumented.clone().map(|set| timeline::counts(&set)),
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

fn inspector_of(parts: &Parts) -> Reader<inspector::Props> {
    with((parts.capture.clone(), parts.selected.clone()))
        .map(|(capture, selected)| inspector::Props { capture, selected })
}

fn tab_of(parts: &Parts) -> Reader<tab::Props> {
    with((
        parts.tab.clone(),
        shared(launch_of(parts)),
        shared(browser_of(parts)),
        shared(call_stack_of(parts)),
    ))
    .map(|(shown, launch, browser, call_stack)| tab::Props {
        shown,
        launch,
        browser,
        call_stack,
    })
}

fn launch_of(parts: &Parts) -> Reader<launch::Props> {
    let config = parts.launch.clone();
    let run = with((
        parts.phase.clone(),
        config.map(|config| !config.program.is_empty()),
        parts.launched.clone(),
    ))
    .map(|(phase, program, launched)| launch::run(phase, program, launched));
    with((
        config,
        parts.launch_panel.clone(),
        parts.focused(app::Pane::Launch),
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

fn browser_of(parts: &Parts) -> Reader<browser::Props> {
    with((
        parts.browser.clone(),
        parts.focused(app::Pane::Browser),
        parts.functions.clone(),
        parts.instrumented.clone(),
    ))
    .map(|(browser, focused, functions, instrumented)| {
        browser::props(&browser, focused, &functions, instrumented)
    })
}

fn call_stack_of(parts: &Parts) -> Reader<callstack::Props> {
    with((
        parts.call_stack.clone(),
        parts.instrumented.clone(),
        parts.focused(app::Pane::CallStack),
    ))
    .map(|(stack, instrumented, focused)| callstack::Props {
        stack,
        instrumented,
        focused,
    })
}

fn notice_of(parts: &Parts) -> Reader<Option<app::Notice>> {
    parts.notice.clone()
}

fn status_of(parts: &Parts) -> Reader<status::Props> {
    with((
        parts.phase.clone(),
        parts.target.clone(),
        parts.capture.clone(),
    ))
    .map(|(phase, target, capture)| status::Props {
        phase,
        target,
        capture,
    })
}

fn keys_of(parts: &Parts) -> Reader<keybar::Props> {
    let inputs = with((
        parts.target.clone().map(|t| t.is_some()),
        parts.functions.clone().map(|f| f.loaded().is_some()),
        parts.browser.zoom(uniflow::field!(app::Browser, editing)),
        parts
            .launch_panel
            .zoom(uniflow::field!(app::model::LaunchPanel, draft))
            .map(|d| d.is_some()),
        parts
            .launch
            .zoom(uniflow::field!(flambe_acquisition::LaunchSpec, program))
            .map(|p| !p.is_empty()),
    ));
    let state = with((
        parts.phase.clone(),
        parts.launched.clone(),
        parts
            .capture
            .clone()
            .map(|c| c.is_some_and(|c| c.is_frozen() && !c.calls().is_empty())),
        parts.focus.clone(),
        parts.call_stack.clone().map(|s| s.is_some()),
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

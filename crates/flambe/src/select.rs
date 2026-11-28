//! From the model to the props of the UI's root: where the application meets
//! the UI, and the only code that sees both.
//!
//! `flambe-app` knows nothing of any UI, and `flambe-tui` nothing of the model:
//! a component is mounted on a reader of its own props and does not know where
//! they come from. Here the [`Shell`](tui::Shell)'s are built from the model,
//! and from them each composite hands its children zooms of its own.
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

use flambe_acquisition as acquisition;
use flambe_app as app;
use flambe_tui as tui;

use tui::{browser, callstack, inspector, keybar, launch, shell, status, tab, timeline};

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
    capture: Reader<Option<std::sync::Arc<acquisition::Capture>>>,
    selected: Reader<Option<acquisition::CallRef>>,
    call_stack: Reader<Option<app::CallStack>>,
    focus: Reader<app::Pane>,
    tab: Reader<app::Tab>,
    viewport: Reader<app::viewport::Viewport>,
    notice: Reader<Option<app::Notice>>,
    functions: Reader<app::Functions>,
    browser: Reader<app::Browser>,
    launch: Reader<acquisition::LaunchSpec>,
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

/// The props of the whole UI.
pub fn shell(model: &Reader<app::Model>) -> Reader<shell::Props> {
    shell_from(&Parts::new(model))
}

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
fn read<P: uniflow::Value>(select: fn(&Reader<app::Model>) -> Reader<P>, model: &app::Model) -> P {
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

/// The tab area's props: which of its children is shown, and each child's.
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

/// Cheap whatever the size of the target: the rows are an index, built
/// from three shared values.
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

/// Cheap: the stack was built when the call was selected, and is shared.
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

/// Each input narrowed to what the bar reads of it first, so a capture's
/// polls (which change `capture`, but not whether it is a frozen one with
/// calls) never reach the bar.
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
            .zoom(uniflow::field!(acquisition::LaunchSpec, program))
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

#[cfg(test)]
mod tests {
    //! What each selector reacts to: a change to a part of the model it shows
    //! reaches its props, and one it does not show does not.

    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use uniflow::{Read, Write};

    use super::*;

    /// How many times `select`'s props changed as the model went from `start`
    /// through each of `then`, in turn.
    fn changes<P: uniflow::Value>(
        select: fn(&Parts) -> Reader<P>,
        start: app::Model,
        then: impl IntoIterator<Item = app::Model>,
    ) -> usize {
        let state = uniflow::State::new(start);
        let props = select(&Parts::new(&state.reader()));
        let changed = Arc::new(AtomicUsize::new(0));
        let counted = changed.clone();
        props.watch(move |_| {
            counted.fetch_add(1, Ordering::Relaxed);
        });
        for model in then {
            state.set(model);
        }
        changed.load(Ordering::Relaxed)
    }

    /// Recording a capture of `script` on the scripted backend.
    fn recording(script: Vec<acquisition::testing::Scripted>) -> app::Model {
        let mut session = acquisition::testing::session_with(script, 0);
        let target = app::Target {
            pid: session.pid(),
            backend: session.backend_info().clone(),
            kind: app::TargetKind::Attached,
        };
        let id = session.start_capture().unwrap();
        let snapshot = session.poll().unwrap();
        [
            app::Action::Attach(session.pid()),
            app::Action::Attached(target),
            app::Action::ToggleRecording,
            app::Action::RecordingStarted(id),
            app::Action::CaptureAdvanced(snapshot),
        ]
        .into_iter()
        .fold(app::Model::default(), |model, action| {
            app::reduce(model, action).0
        })
    }

    /// A recording, and the same recording a poll later: only its capture has
    /// moved on.
    fn recording_and_polled() -> (app::Model, app::Model) {
        let before = recording(vec![]);
        let later = recording(vec![acquisition::testing::Scripted::ThreadState {
            thread: 259,
            timestamp: 1_000_000,
            state: acquisition::RunState::Running,
        }]);
        assert_ne!(before.capture, later.capture, "the poll moved it on");
        let polled = with(&before, |m| m.capture = later.capture.clone());
        (before, polled)
    }

    /// `model`, changed by `change`.
    fn with(model: &app::Model, change: impl FnOnce(&mut app::ModelInner)) -> app::Model {
        let mut model = model.clone();
        change(Arc::make_mut(&mut model));
        model
    }

    fn noticed(model: &app::Model) -> app::Model {
        with(model, |m| m.notice = Some(app::Notice::warning("careful")))
    }

    fn focused(model: &app::Model, pane: app::Pane) -> app::Model {
        with(model, |m| m.focus = pane)
    }

    #[test]
    fn the_key_bar_is_not_told_of_a_recordings_polls() {
        let (recording, polled) = recording_and_polled();
        assert_eq!(changes(keys_of, recording.clone(), [polled.clone()]), 0);
        let elsewhere = focused(&polled, app::Pane::Timeline);
        assert_eq!(changes(keys_of, recording, [elsewhere]), 1);
    }

    #[test]
    fn the_notice_line_is_told_of_the_notice_alone() {
        let (recording, polled) = recording_and_polled();
        assert_eq!(changes(notice_of, recording.clone(), [polled.clone()]), 0);
        assert_eq!(changes(notice_of, recording, [noticed(&polled)]), 1);
    }

    #[test]
    fn the_status_line_follows_the_process_and_the_capture_only() {
        let (recording, polled) = recording_and_polled();
        let elsewhere = focused(&noticed(&recording), app::Pane::Timeline);
        assert_eq!(changes(status_of, recording.clone(), [elsewhere]), 0);
        assert_eq!(
            changes(status_of, recording, [polled]),
            1,
            "it counts events"
        );
    }

    #[test]
    fn the_inspector_follows_the_capture_and_the_selection_only() {
        let (recording, _) = recording_and_polled();
        let elsewhere = focused(&noticed(&recording), app::Pane::Browser);
        assert_eq!(changes(inspector_of, recording.clone(), [elsewhere]), 0);
        let selected = with(&recording, |m| {
            m.selected = Some(acquisition::CallRef {
                thread: acquisition::ThreadId(259),
                depth: 0,
                index: 0,
            })
        });
        assert_eq!(changes(inspector_of, recording, [selected]), 1);
    }

    #[test]
    fn the_call_stack_tab_follows_the_stack_the_set_and_the_focus_only() {
        let (recording, polled) = recording_and_polled();
        assert_eq!(
            changes(call_stack_of, recording.clone(), [polled.clone()]),
            0
        );
        let here = focused(&polled, app::Pane::CallStack);
        assert_eq!(changes(call_stack_of, recording, [here]), 1);
    }

    #[test]
    fn the_launch_panel_follows_its_config_and_where_its_program_is_only() {
        let (recording, polled) = recording_and_polled();
        assert_eq!(changes(launch_of, recording.clone(), [polled.clone()]), 0);
        let configured = with(&polled, |m| {
            m.launch = app::launch::spec("/bin/demo", &[] as &[&str], None, &[] as &[&str]).unwrap()
        });
        assert_eq!(changes(launch_of, recording, [configured]), 1);
    }

    #[test]
    fn the_browser_is_not_told_of_a_recordings_polls() {
        let (recording, polled) = recording_and_polled();
        assert_eq!(changes(browser_of, recording.clone(), [polled.clone()]), 0);
        let editing = with(&polled, |m| m.browser.editing = true);
        assert_eq!(changes(browser_of, recording, [editing]), 1);
    }

    #[test]
    fn the_timeline_follows_the_capture_and_not_the_side_panes() {
        let (recording, polled) = recording_and_polled();
        let elsewhere = with(&noticed(&recording), |m| m.tab = app::Tab::Launch);
        assert_eq!(changes(timeline_of, recording.clone(), [elsewhere]), 0);
        assert_eq!(changes(timeline_of, recording, [polled]), 1);
    }

    #[test]
    fn the_tab_area_is_not_told_of_a_recordings_polls() {
        let (recording, polled) = recording_and_polled();
        assert_eq!(changes(tab_of, recording.clone(), [polled.clone()]), 0);
        let shown = with(&polled, |m| m.tab = app::Tab::Launch);
        assert_eq!(changes(tab_of, recording, [shown]), 1);
    }

    #[test]
    fn the_shell_holds_each_parts_props_of_the_model() {
        let (recording, _) = recording_and_polled();
        let model = focused(&noticed(&recording), app::Pane::Browser);
        let props = shell_of(&model);
        assert_eq!(props.notice, model.notice);
        assert_eq!(props.status.phase, model.phase);
        assert_eq!(props.timeline.capture, model.capture);
        assert!(props.tab.browser.focused);
        assert!(!props.timeline.focused);
        assert_eq!(props.tab.shown, model.tab);
        assert!(props.keys.attached && props.keys.recording);
    }
}

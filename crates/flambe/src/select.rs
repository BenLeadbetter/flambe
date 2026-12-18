//! From the store's state to the props of the UI's root: where the application
//! meets the UI, and the only code that sees both.
//!
//! `flambe-app` knows nothing of any UI, and `flambe-tui` nothing of the
//! application: a component is mounted on a reader of its own props and does
//! not know where they come from. Here the [`Shell`](tui::Shell)'s are built
//! from the [`State`](tui::State) (the application's model and the TUI's own),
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

use flambe_core as core;
use flambe_tui as tui;

use tui::model::Pane;
use tui::{browser, callstack, inspector, keybar, launch, shell, status, tab, timeline};

/// A lens on a part of the application's model, through the
/// [`Arc`](std::sync::Arc) it is shared by: `part!(phase)`,
/// `part!(launch.program)`.
macro_rules! part {
    ($($field:tt).+) => {
        uniflow::lens::arc(uniflow::field!(core::ModelInner, $($field).+))
    };
}

/// A lens on a part of the TUI's own model: `own!(focus)`.
macro_rules! own {
    ($($field:tt).+) => {
        uniflow::field!(tui::Model, $($field).+)
    };
}

/// One reader of each part of the state the UI shows, zoomed once and shared
/// by every selector: a change runs one zoom per part, however many props read
/// it.
struct Parts {
    phase: Reader<core::Phase>,
    target: Reader<Option<core::Target>>,
    capture: Reader<Option<std::sync::Arc<core::Capture>>>,
    selected: Reader<Option<core::CallRef>>,
    call_stack: Reader<Option<core::callstack::CallStack>>,
    focus: Reader<Pane>,
    tab: Reader<tui::model::Tab>,
    filter_editing: Reader<bool>,
    viewport: Reader<core::viewport::Viewport>,
    notice: Reader<Option<core::Notice>>,
    functions: Reader<core::Functions>,
    browser: Reader<core::browser::Browser>,
    launch: Reader<core::LaunchSpec>,
    launch_panel: Reader<tui::model::LaunchPanel>,
    instrumented: Reader<rpds::HashTrieMapSync<core::model::Function, core::Probe>>,
    /// Whether the process attached to is one Flambé launched.
    launched: Reader<bool>,
}

impl Parts {
    fn new(state: &Reader<tui::State>) -> Parts {
        let model = state.zoom(uniflow::field!(tui::State, app));
        let own = state.zoom(uniflow::field!(tui::State, tui));
        let target = model.zoom(part!(target));
        Parts {
            phase: model.zoom(part!(phase)),
            launched: target
                .map(|target| target.is_some_and(|t| t.kind == core::TargetKind::Launched)),
            target,
            capture: model.zoom(part!(capture)),
            selected: model.zoom(part!(selected)),
            call_stack: model.zoom(part!(call_stack)),
            focus: own.zoom(own!(focus)),
            tab: own.zoom(own!(tab)),
            filter_editing: own.zoom(own!(filter_editing)),
            viewport: model.zoom(part!(viewport)),
            notice: model.zoom(part!(notice)),
            functions: model.zoom(part!(functions)),
            browser: model.zoom(part!(browser)),
            launch: model.zoom(part!(launch)),
            launch_panel: own.zoom(own!(launch_panel)),
            instrumented: model.zoom(part!(instrumented)),
        }
    }

    /// Whether the pane with the focus is `pane`.
    fn focused(&self, pane: Pane) -> Reader<bool> {
        self.focus.map(move |focus| focus == pane)
    }
}

/// The props of the whole UI.
pub fn shell(state: &Reader<tui::State>) -> Reader<shell::Props> {
    shell_from(&Parts::new(state))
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

/// The [`shell`]'s props for `state`, read once: what remote control's
/// `screen` draws.
pub fn shell_of(state: &tui::State) -> shell::Props {
    read(shell, state)
}

/// A selector's props for `state`, read once.
fn read<P: uniflow::Value>(select: fn(&Reader<tui::State>) -> Reader<P>, state: &tui::State) -> P {
    use uniflow::Read;

    let state = uniflow::State::new(state.clone());
    select(&state.reader()).get()
}

fn timeline_of(parts: &Parts) -> Reader<timeline::Props> {
    let shown = with((
        parts.phase.clone(),
        parts.capture.clone(),
        parts.selected.clone(),
    ));
    let around = with((
        parts.focused(Pane::Timeline),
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
        parts.focused(Pane::Launch),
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
        parts.filter_editing.clone(),
        parts.focused(Pane::Browser),
        parts.functions.clone(),
        parts.instrumented.clone(),
    ))
    .map(|(browser, editing, focused, functions, instrumented)| {
        browser::props(&browser, editing, focused, &functions, instrumented)
    })
}

/// Cheap: the stack was built when the call was selected, and is shared.
fn call_stack_of(parts: &Parts) -> Reader<callstack::Props> {
    with((
        parts.call_stack.clone(),
        parts.instrumented.clone(),
        parts.focused(Pane::CallStack),
    ))
    .map(|(stack, instrumented, focused)| callstack::Props {
        stack,
        instrumented,
        focused,
    })
}

fn notice_of(parts: &Parts) -> Reader<Option<core::Notice>> {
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
        parts.filter_editing.clone(),
        parts
            .launch_panel
            .zoom(uniflow::field!(tui::model::LaunchPanel, draft))
            .map(|d| d.is_some()),
        parts
            .launch
            .zoom(uniflow::field!(core::LaunchSpec, program))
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
                exited: matches!(phase, core::Phase::Exited { .. }),
                can_kill: launched,
                launch_locked: !phase.is_unattached(),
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
    //! What each selector reacts to: a change to a part of the state it shows
    //! reaches its props, and one it does not show does not.

    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use uniflow::{Read, Write};

    use flambe_acquisition as acquisition;
    use flambe_app as app;
    use flambe_core as core;

    use super::*;

    /// How many times `select`'s props changed as the state went from `start`
    /// through each of `then`, in turn.
    fn changes<P: uniflow::Value>(
        select: fn(&Parts) -> Reader<P>,
        start: tui::State,
        then: impl IntoIterator<Item = tui::State>,
    ) -> usize {
        let state = uniflow::State::new(start);
        let props = select(&Parts::new(&state.reader()));
        let changed = Arc::new(AtomicUsize::new(0));
        let counted = changed.clone();
        props.watch(move |_| {
            counted.fetch_add(1, Ordering::Relaxed);
        });
        for next in then {
            state.set(next);
        }
        changed.load(Ordering::Relaxed)
    }

    /// Recording a capture of `script` on the scripted backend.
    fn recording(script: Vec<acquisition::testing::Scripted>) -> tui::State {
        let mut session = acquisition::testing::session_with(script, 0);
        let target = core::Target {
            pid: session.pid(),
            backend: session.backend_info().clone(),
            kind: core::TargetKind::Attached,
        };
        let id = session.start_capture().unwrap();
        let snapshot = session.poll().unwrap();
        let model = [
            app::Action::Attach(session.pid()),
            app::Action::Attached(target),
            app::Action::ToggleRecording,
            app::Action::RecordingStarted(id),
            app::Action::CaptureAdvanced(snapshot),
        ]
        .into_iter()
        .fold(core::Model::default(), |model, action| {
            app::reduce(model, action).0
        });
        tui::State {
            app: model,
            tui: tui::Model::default(),
        }
    }

    /// A recording, and the same recording a poll later: only its capture has
    /// moved on.
    fn recording_and_polled() -> (tui::State, tui::State) {
        let before = recording(vec![]);
        let later = recording(vec![acquisition::testing::Scripted::ThreadState {
            thread: 259,
            timestamp: 1_000_000,
            state: core::RunState::Running,
        }]);
        assert_ne!(
            before.app.capture, later.app.capture,
            "the poll moved it on"
        );
        let polled = with(&before, |m| m.capture = later.app.capture.clone());
        (before, polled)
    }

    /// `state`, its application model changed by `change`.
    fn with(state: &tui::State, change: impl FnOnce(&mut core::ModelInner)) -> tui::State {
        let mut state = state.clone();
        change(Arc::make_mut(&mut state.app));
        state
    }

    /// `state`, the TUI's own model changed by `change`.
    fn with_own(state: &tui::State, change: impl FnOnce(&mut tui::Model)) -> tui::State {
        let mut state = state.clone();
        change(&mut state.tui);
        state
    }

    fn noticed(state: &tui::State) -> tui::State {
        with(state, |m| m.notice = Some(core::Notice::warning("careful")))
    }

    fn focused(state: &tui::State, pane: Pane) -> tui::State {
        with_own(state, |m| m.focus = pane)
    }

    #[test]
    fn the_key_bar_is_not_told_of_a_recordings_polls() {
        let (recording, polled) = recording_and_polled();
        assert_eq!(changes(keys_of, recording.clone(), [polled.clone()]), 0);
        let elsewhere = focused(&polled, Pane::Timeline);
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
        let elsewhere = focused(&noticed(&recording), Pane::Timeline);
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
        let elsewhere = focused(&noticed(&recording), Pane::Browser);
        assert_eq!(changes(inspector_of, recording.clone(), [elsewhere]), 0);
        let selected = with(&recording, |m| {
            m.selected = Some(core::CallRef {
                thread: core::ThreadId(259),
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
        let here = focused(&polled, Pane::CallStack);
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
        let editing = with_own(&polled, |m| m.filter_editing = true);
        assert_eq!(changes(browser_of, recording, [editing]), 1);
    }

    #[test]
    fn the_timeline_follows_the_capture_and_not_the_side_panes() {
        let (recording, polled) = recording_and_polled();
        let elsewhere = with_own(&noticed(&recording), |m| m.tab = tui::model::Tab::Launch);
        assert_eq!(changes(timeline_of, recording.clone(), [elsewhere]), 0);
        assert_eq!(changes(timeline_of, recording, [polled]), 1);
    }

    #[test]
    fn the_tab_area_is_not_told_of_a_recordings_polls() {
        let (recording, polled) = recording_and_polled();
        assert_eq!(changes(tab_of, recording.clone(), [polled.clone()]), 0);
        let shown = with_own(&polled, |m| m.tab = tui::model::Tab::Launch);
        assert_eq!(changes(tab_of, recording, [shown]), 1);
    }

    #[test]
    fn the_shell_holds_each_parts_props_of_the_model() {
        let (recording, _) = recording_and_polled();
        let state = focused(&noticed(&recording), Pane::Browser);
        let props = shell_of(&state);
        assert_eq!(props.notice, state.app.notice);
        assert_eq!(props.status.phase, state.app.phase);
        assert_eq!(props.timeline.capture, state.app.capture);
        assert!(props.tab.browser.focused);
        assert!(!props.timeline.focused);
        assert_eq!(props.tab.shown, state.tui.tab);
        assert!(props.keys.attached && props.keys.recording);
    }
}

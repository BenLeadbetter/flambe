//! Each component's props of a fixture state: the parts of the application's
//! model and the TUI's it shows, copied into its props.
//!
//! NOTE: fixtures only. What the binary's selectors select, and what they
//! must not react to, is tested beside them in `crates/flambe/src/select.rs`.
//! A component's tests give it props and check its intents; these make those
//! props from a fixture state.

use std::sync::Arc;

use flambe_core as core;
use flambe_tui as tui;

use tui::State;
use tui::model::Pane;
use tui::{browser, callstack, inspector, keybar, launch, shell, status, tab, timeline};

pub fn timeline(state: &State) -> timeline::Props {
    let (instrumented, pending) = timeline::counts(&state.app.instrumented);
    timeline::Props {
        phase: state.app.phase,
        capture: state.app.capture.clone(),
        selected: state.app.selected,
        focused: state.tui.focus == Pane::Timeline,
        viewport: state.app.viewport,
        instrumented,
        pending,
    }
}

pub fn inspector(state: &State) -> inspector::Props {
    inspector::Props {
        capture: state.app.capture.clone(),
        selected: state.app.selected,
    }
}

pub fn launch(state: &State) -> launch::Props {
    launch::Props {
        launch: state.app.launch.clone(),
        field: state.tui.launch_panel.field,
        draft: state.tui.launch_panel.draft.clone(),
        focused: state.tui.focus == Pane::Launch,
        run: launch::run(
            state.app.phase,
            !state.app.launch.program.is_empty(),
            state.app.launched(),
        ),
    }
}

pub fn browser(state: &State) -> browser::Props {
    browser::props(
        &state.app.browser,
        state.tui.filter_editing,
        state.tui.focus == Pane::Browser,
        &state.app.functions,
        state.app.instrumented.clone(),
    )
}

pub fn call_stack(state: &State) -> callstack::Props {
    callstack::Props {
        stack: state.app.call_stack.clone(),
        instrumented: state.app.instrumented.clone(),
        focused: state.tui.focus == Pane::CallStack,
    }
}

pub fn notice(state: &State) -> Option<core::Notice> {
    state.app.notice.clone()
}

pub fn status(state: &State) -> status::Props {
    status::Props {
        phase: state.app.phase,
        target: state.app.target.clone(),
        capture: state.app.capture.clone(),
    }
}

pub fn keys(state: &State) -> keybar::Props {
    let recording = state.app.phase.is_recording();
    keybar::Props {
        attached: state.app.target.is_some(),
        listed: state.app.functions.loaded().is_some(),
        editing: state.tui.filter_editing,
        editing_launch: state.tui.launch_panel.draft.is_some(),
        can_launch: state.app.phase.is_unattached() && !state.app.launch.program.is_empty(),
        exited: matches!(state.app.phase, core::Phase::Exited { .. }),
        can_kill: state.app.launched(),
        launch_locked: !state.app.phase.is_unattached(),
        recording,
        frozen: !recording
            && state
                .app
                .capture
                .as_ref()
                .is_some_and(|c| c.is_frozen() && !c.calls().is_empty()),
        focus: state.tui.focus,
        selected: state.app.call_stack.is_some(),
    }
}

pub fn tab(state: &State) -> tab::Props {
    tab::Props {
        shown: state.tui.tab,
        launch: Arc::new(launch(state)),
        browser: Arc::new(browser(state)),
        call_stack: Arc::new(call_stack(state)),
    }
}

pub fn shell(state: &State) -> shell::Props {
    shell::Props {
        timeline: Arc::new(timeline(state)),
        inspector: Arc::new(inspector(state)),
        tab: Arc::new(tab(state)),
        notice: notice(state),
        status: Arc::new(status(state)),
        keys: keys(state),
    }
}

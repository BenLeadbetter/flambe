//! Each component's props of a fixture model: the parts of the model it
//! shows, copied into its props.
//!
//! NOTE: fixtures only. What the binary's selectors select, and what they
//! must not react to, is tested beside them in `crates/flambe/src/select.rs`.
//! A component's tests give it props and check its intents; these make those
//! props from a model the real reducer built.

use std::sync::Arc;

use flambe_app as app;
use flambe_tui as tui;

use tui::{browser, callstack, inspector, keybar, launch, shell, status, tab, timeline};

pub fn timeline(model: &app::Model) -> timeline::Props {
    let (instrumented, pending) = timeline::counts(&model.instrumented);
    timeline::Props {
        phase: model.phase,
        capture: model.capture.clone(),
        selected: model.selected,
        focused: model.focus == app::Pane::Timeline,
        viewport: model.viewport,
        instrumented,
        pending,
    }
}

pub fn inspector(model: &app::Model) -> inspector::Props {
    inspector::Props {
        capture: model.capture.clone(),
        selected: model.selected,
    }
}

pub fn launch(model: &app::Model) -> launch::Props {
    launch::Props {
        launch: model.launch.clone(),
        field: model.launch_panel.field,
        draft: model.launch_panel.draft.clone(),
        focused: model.focus == app::Pane::Launch,
        run: launch::run(
            model.phase,
            !model.launch.program.is_empty(),
            model.launched(),
        ),
    }
}

pub fn browser(model: &app::Model) -> browser::Props {
    browser::props(
        &model.browser,
        model.focus == app::Pane::Browser,
        &model.functions,
        model.instrumented.clone(),
    )
}

pub fn call_stack(model: &app::Model) -> callstack::Props {
    callstack::Props {
        stack: model.call_stack.clone(),
        instrumented: model.instrumented.clone(),
        focused: model.focus == app::Pane::CallStack,
    }
}

pub fn notice(model: &app::Model) -> Option<app::Notice> {
    model.notice.clone()
}

pub fn status(model: &app::Model) -> status::Props {
    status::Props {
        phase: model.phase,
        target: model.target.clone(),
        capture: model.capture.clone(),
    }
}

pub fn keys(model: &app::Model) -> keybar::Props {
    let recording = model.phase.is_recording();
    keybar::Props {
        attached: model.target.is_some(),
        listed: model.functions.loaded().is_some(),
        editing: model.browser.editing,
        editing_launch: model.launch_panel.draft.is_some(),
        can_launch: model.phase.is_unattached() && !model.launch.program.is_empty(),
        exited: matches!(model.phase, app::Phase::Exited { .. }),
        can_kill: model.launched(),
        recording,
        frozen: !recording
            && model
                .capture
                .as_ref()
                .is_some_and(|c| c.is_frozen() && !c.calls().is_empty()),
        focus: model.focus,
        selected: model.call_stack.is_some(),
    }
}

pub fn tab(model: &app::Model) -> tab::Props {
    tab::Props {
        shown: model.tab,
        launch: Arc::new(launch(model)),
        browser: Arc::new(browser(model)),
        call_stack: Arc::new(call_stack(model)),
    }
}

pub fn shell(model: &app::Model) -> shell::Props {
    shell::Props {
        timeline: Arc::new(timeline(model)),
        inspector: Arc::new(inspector(model)),
        tab: Arc::new(tab(model)),
        notice: notice(model),
        status: Arc::new(status(model)),
        keys: keys(model),
    }
}

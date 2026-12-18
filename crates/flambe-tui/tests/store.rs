//! The TUI's reducer: its own intents on its own model, and the application's
//! reducer wrapped inside it.
//!
//! The application's reducer here is a fake that does only what each test
//! needs of it, so what is checked is the TUI's part alone: what its intents
//! do, what it hands to the application, and what it makes of the answer.

mod support;

use std::sync::Arc;

use flambe_core as core;
use flambe_tui as tui;

use core::launch::LaunchField;
use tui::model::{Pane, Tab};
use tui::store::Action;
use tui::{Intent, Request, State};

/// A fake application: sets a launch field's text as the program or the
/// arguments, refusing text with a NUL in it as the real one does, and
/// saying so in `launch_refused`; detaches;
/// and answers `ToggleRecording` with an effect that sends `Kill`, which it
/// notes.
fn app(
    model: core::Model,
    intent: core::Intent,
) -> (core::Model, uniflow::Effect<core::Intent, ()>) {
    let mut model = model;
    let inner = Arc::make_mut(&mut model);
    match intent {
        core::Intent::SetLaunchField { text, .. } if text.contains('\0') => {
            inner.notice = Some(core::Notice::warning("holds a NUL"));
            inner.launch_refused = Some("holds a NUL".into());
        }
        core::Intent::SetLaunchField { field, text } => {
            inner.launch = with_field(field, &text);
            inner.launch_refused = None;
        }
        core::Intent::Detach => {
            inner.phase = core::Phase::Detached;
            inner.functions = core::Functions::NotLoaded;
        }
        core::Intent::ToggleRecording => {
            return (model, uniflow::Effect::task(async { core::Intent::Kill }));
        }
        core::Intent::Kill => inner.notice = Some(core::Notice::info("killed")),
        _ => {}
    }
    (model, uniflow::Effect::none())
}

/// A launch config of `text` in `field`, as far as these tests need one.
fn with_field(field: LaunchField, text: &str) -> core::LaunchSpec {
    match field {
        LaunchField::Program => core::LaunchSpec::new(text, &[] as &[&str]),
        _ => core::LaunchSpec::new("/bin/demo", text.split(' ').collect::<Vec<_>>()),
    }
}

/// `state` after the TUI's reducer, wrapped around [`app`], has run
/// `actions`.
fn reduce(state: State, actions: impl IntoIterator<Item = Action<core::Intent>>) -> State {
    let (reducer, _) = tui::store::wrap(app, core::Model::default());
    actions
        .into_iter()
        .fold(state, |state, action| reducer(state, action).0)
}

fn tui(intent: Intent) -> Action<core::Intent> {
    Action::Tui(intent)
}

fn focus(pane: Pane) -> Action<core::Intent> {
    tui(Intent::Focus { pane })
}

/// A program to launch, and no process: the launch panel can be edited.
fn configured() -> State {
    support::state(core::Model::new(core::ModelInner {
        launch: support::spec("/bin/demo", &["--calls", "10"], None, &[] as &[&str]).unwrap(),
        ..core::ModelInner::default()
    }))
}

/// [`configured`], typing `text` into its arguments.
fn typing(text: &str) -> State {
    reduce(
        configured(),
        [
            tui(Intent::EditLaunch {
                field: LaunchField::Args,
            }),
            tui(Intent::SetLaunchDraft { text: text.into() }),
        ],
    )
}

// ── focus and the tab shown ─────────────────────────────────────────────────

#[test]
fn the_browser_has_the_focus_until_it_is_moved() {
    let state = State::default();
    assert_eq!(state.tui.focus, Pane::Browser);
    assert_eq!(state.tui.tab, Tab::Symbols);
    let moved = reduce(state, [focus(Pane::Timeline)]);
    assert_eq!(moved.tui.focus, Pane::Timeline);
}

#[test]
fn the_tab_shown_is_the_last_of_the_tabs_panes_to_have_the_focus() {
    let state = reduce(State::default(), [focus(Pane::CallStack)]);
    assert_eq!(state.tui.tab, Tab::CallStack);
    let state = reduce(state, [focus(Pane::Timeline)]);
    assert_eq!(state.tui.tab, Tab::CallStack, "the timeline is no tab");
    let state = reduce(state, [focus(Pane::Launch)]);
    assert_eq!(state.tui.tab, Tab::Launch);
    let state = reduce(state, [focus(Pane::Browser)]);
    assert_eq!(state.tui.tab, Tab::Symbols);
}

// ── typing into the filter ──────────────────────────────────────────────────

#[test]
fn typing_a_filter_takes_the_focus_and_losing_it_stops_the_typing() {
    let state = reduce(State::default(), [focus(Pane::Launch)]);
    let typing = reduce(state, [tui(Intent::EditFilter { on: true })]);
    assert!(typing.tui.filter_editing);
    assert_eq!(typing.tui.focus, Pane::Browser);
    assert_eq!(typing.tui.tab, Tab::Symbols);

    let moved = reduce(typing.clone(), [focus(Pane::Timeline)]);
    assert!(!moved.tui.filter_editing, "the keys went elsewhere");
    let stopped = reduce(typing, [tui(Intent::EditFilter { on: false })]);
    assert!(!stopped.tui.filter_editing);
    assert_eq!(stopped.tui.focus, Pane::Browser, "and the focus stays");
}

#[test]
fn letting_go_of_the_target_stops_typing_into_its_filter() {
    let mut attached = support::state(core::testing::recording(core::testing::capture(
        &[],
        &[],
        0,
        true,
    )));
    std::sync::Arc::make_mut(&mut attached.app).functions = core::Functions::Loading;
    let typing = reduce(attached, [tui(Intent::EditFilter { on: true })]);
    let detached = reduce(typing, [Action::App(core::Intent::Detach)]);
    assert!(!detached.tui.filter_editing);
}

// ── the launch panel ────────────────────────────────────────────────────────

#[test]
fn editing_a_field_starts_from_its_text_and_brings_the_panel_forward() {
    let state = reduce(
        configured(),
        [tui(Intent::EditLaunch {
            field: LaunchField::Args,
        })],
    );
    assert_eq!(state.tui.focus, Pane::Launch);
    assert_eq!(state.tui.tab, Tab::Launch);
    assert_eq!(state.tui.launch_panel.field, LaunchField::Args);
    assert_eq!(state.tui.launch_panel.draft.as_deref(), Some("--calls 10"));
}

#[test]
fn selecting_a_field_moves_the_panels_cursor_only() {
    let state = reduce(
        configured(),
        [tui(Intent::SelectLaunchField {
            field: LaunchField::Cwd,
        })],
    );
    assert_eq!(state.tui.launch_panel.field, LaunchField::Cwd);
    assert_eq!(state.tui.launch_panel.draft, None);
}

#[test]
fn a_draft_is_set_only_while_a_field_is_being_edited() {
    let state = reduce(
        configured(),
        [tui(Intent::SetLaunchDraft {
            text: "stray".into(),
        })],
    );
    assert_eq!(state.tui.launch_panel.draft, None);
    assert_eq!(
        typing("--calls 2").tui.launch_panel.draft.as_deref(),
        Some("--calls 2")
    );
}

#[test]
fn a_kept_edit_sets_the_field_and_a_dropped_one_does_not() {
    let kept = reduce(
        typing("--calls 2"),
        [tui(Intent::FinishLaunchEdit { keep: true })],
    );
    assert_eq!(kept.tui.launch_panel.draft, None);
    let args: Vec<_> = kept.app.launch.args.iter().map(|a| &**a).collect();
    assert_eq!(args, ["--calls", "2"]);

    let dropped = reduce(
        typing("--calls 2"),
        [tui(Intent::FinishLaunchEdit { keep: false })],
    );
    assert_eq!(dropped.tui.launch_panel.draft, None);
    assert_eq!(dropped.app.launch, configured().app.launch);
}

#[test]
fn text_the_application_refuses_stays_to_be_put_right() {
    let refused = reduce(
        typing("--calls\0"),
        [tui(Intent::FinishLaunchEdit { keep: true })],
    );
    assert_eq!(refused.tui.launch_panel.draft.as_deref(), Some("--calls\0"));
    assert_eq!(refused.app.launch, configured().app.launch);
    assert!(refused.app.notice.is_some(), "the application says why");
}

#[test]
fn leaving_the_panel_drops_what_was_being_typed() {
    let left = reduce(typing("--calls 2"), [focus(Pane::Timeline)]);
    assert_eq!(left.tui.launch_panel.draft, None);
    assert_eq!(left.app.launch, configured().app.launch);
}

#[test]
fn the_launch_config_is_not_edited_under_an_attached_process() {
    let mut attached = configured();
    std::sync::Arc::make_mut(&mut attached.app).phase = core::Phase::Idle;
    let state = reduce(
        attached,
        [tui(Intent::EditLaunch {
            field: LaunchField::Args,
        })],
    );
    assert_eq!(state.tui.launch_panel.draft, None);
    assert_eq!(state.tui.focus, Pane::Browser, "nothing came forward");
}

// ── the application's reducer, wrapped ──────────────────────────────────────

#[test]
fn an_application_action_and_its_effects_reach_the_application() {
    use uniflow::{Dispatch, Read};

    support::harness::init();
    let store = uniflow::Store::builder_with_effects(core::Model::default(), app)
        .wrap(tui::store::wrap)
        .build();
    store.dispatch(Action::from(Request::App(core::Intent::ToggleRecording)));
    // The reducer runs, then its effect, then the action the effect sent.
    for _ in 0..4 {
        uniflow::manual_spawner::step();
    }
    let notice = store.reader().get().app.notice.clone();
    assert_eq!(notice, Some(core::Notice::info("killed")));
}

#[test]
fn a_request_is_an_application_intent_or_one_of_the_tuis() {
    let app: Request = serde_json::from_str(r#""ToggleRecording""#).unwrap();
    assert_eq!(app, Request::App(core::Intent::ToggleRecording));
    let own: Request = serde_json::from_str(r#"{"Focus":{"pane":"Timeline"}}"#).unwrap();
    assert_eq!(
        own,
        Request::Tui(Intent::Focus {
            pane: Pane::Timeline
        })
    );
    assert!(matches!(
        Action::<core::Intent>::from(own),
        Action::Tui(Intent::Focus { .. })
    ));
}

#[test]
fn the_state_reads_as_one_object_the_two_models_side_by_side() {
    let state = reduce(State::default(), [tui(Intent::EditFilter { on: true })]);
    let json = serde_json::to_value(&state).unwrap();
    assert_eq!(json["focus"], "Browser");
    assert_eq!(json["filter_editing"], true);
    assert_eq!(json["phase"], "Detached");
    assert!(json["launch_panel"].is_object());
}

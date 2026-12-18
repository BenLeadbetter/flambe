//! The TUI's part of the store: its [`Model`] beside the application's, and a
//! reducer for its [`Intent`]s wrapped around the application's reducer.
//!
//! The TUI does not know the application's reducer, its actions or its
//! services: it wraps whatever reducer it is given over a
//! [`flambe_core::Model`], with [`uniflow::StoreBuilder::wrap`]. The binary
//! composes the two:
//!
//! ```ignore
//! let store = uniflow::Store::builder_with_deps(core::Model::default(), app::reducer, deps)
//!     .wrap(tui::store::wrap)
//!     .build();
//! let shell = tui::Shell::new(select::shell(&store.reader()), store.context().map(tui::store::Action::from));
//! ```
//!
//! An application action passes through to the application's reducer, and its
//! effects come back wrapped as [`Action::App`]. A TUI intent changes the
//! TUI's model, reading the application's where it needs to. Neither changes
//! the other's state, with one exception: [`Intent::FinishLaunchEdit`] hands
//! the text typed to the application, as the application intent
//! `SetLaunchField`, and keeps it if the application refused it, as its
//! model's `launch_refused` says.

use std::sync::Arc;

use flambe_core as core;

use core::{Functions, Phase, launch::LaunchField};

use crate::{
    intent::{Intent, Request},
    model::{Model, Pane, Tab},
};

/// The whole state the store holds: the application's model and the TUI's.
///
/// It serialises as one object, the two flattened together, so a remote
/// client sees `phase` and `focus` side by side.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize)]
pub struct State {
    #[serde(flatten)]
    pub app: core::Model,
    #[serde(flatten)]
    pub tui: Model,
}

/// What the composed store's reducer takes: an action of the application's
/// reducer, or one of the TUI's intents.
#[derive(Debug, Clone, PartialEq)]
pub enum Action<A> {
    App(A),
    Tui(Intent),
}

impl<A: From<core::Intent>> From<Request> for Action<A> {
    fn from(request: Request) -> Action<A> {
        match request {
            Request::App(intent) => Action::App(intent.into()),
            Request::Tui(intent) => Action::Tui(intent),
        }
    }
}

/// Wrap the application's reducer `inner`, whose state starts as `app`: the
/// middleware [`uniflow::StoreBuilder::wrap`] takes.
pub fn wrap<A, D, R>(
    inner: R,
    app: core::Model,
) -> (impl uniflow::EffectReducer<State, Action<A>, D>, State)
where
    A: From<core::Intent> + Send + 'static,
    D: uniflow::Deps,
    R: uniflow::EffectReducer<core::Model, A, D>,
{
    let state = State {
        app,
        tui: Model::default(),
    };
    let reducer = move |state: State, action: Action<A>| match action {
        Action::App(action) => reduce_app(&inner, state, action),
        Action::Tui(intent) => reduce_tui(&inner, state, intent),
    };
    (reducer, state)
}

/// Run `action` through the application's reducer, and keep the TUI's state
/// in step with what it did.
fn reduce_app<A, D, R>(inner: &R, state: State, action: A) -> (State, uniflow::Effect<Action<A>, D>)
where
    A: Send + 'static,
    D: uniflow::Deps,
    R: uniflow::EffectReducer<core::Model, A, D>,
{
    let State { app, mut tui } = state;
    let before = Arc::clone(&app);
    let (app, effect) = inner(app, action);
    // Text being typed into the filter stops with the list it filters.
    if forgot_target(&before, &app) {
        tui.filter_editing = false;
    }
    (State { app, tui }, effect.map(Action::App))
}

/// Whether the application let go of its target and its functions with it,
/// between `before` and `after`.
fn forgot_target(before: &core::ModelInner, after: &core::ModelInner) -> bool {
    let detached = before.phase != Phase::Detached && after.phase == Phase::Detached;
    detached && after.functions == Functions::NotLoaded
}

/// Apply one of the TUI's intents.
fn reduce_tui<A, D, R>(
    inner: &R,
    state: State,
    intent: Intent,
) -> (State, uniflow::Effect<Action<A>, D>)
where
    A: From<core::Intent> + Send + 'static,
    D: uniflow::Deps,
    R: uniflow::EffectReducer<core::Model, A, D>,
{
    let State { app, mut tui } = state;
    match intent {
        Intent::Focus { pane } => focus(&mut tui, pane),
        Intent::EditFilter { on } => edit_filter(&mut tui, on),
        Intent::SelectLaunchField { field } => tui.launch_panel.field = field,
        Intent::EditLaunch { field } => edit_launch(&mut tui, &app, field),
        Intent::SetLaunchDraft { text } => {
            if tui.launch_panel.draft.is_some() {
                tui.launch_panel.draft = Some(text.into());
            }
        }
        Intent::FinishLaunchEdit { keep } => return finish_launch_edit(inner, app, tui, keep),
    }
    (State { app, tui }, uniflow::Effect::none())
}

/// Move the keys to `pane`, and show the tab it lives in.
fn focus(tui: &mut Model, pane: Pane) {
    tui.focus = pane;
    match pane {
        Pane::Browser => tui.tab = Tab::Symbols,
        Pane::CallStack => tui.tab = Tab::CallStack,
        Pane::Launch => tui.tab = Tab::Launch,
        Pane::Timeline => {}
    }
    // Text being typed keeps every key, so it stops when its pane loses
    // them.
    if pane != Pane::Browser {
        tui.filter_editing = false;
    }
    if pane != Pane::Launch {
        tui.launch_panel.draft = None;
    }
}

/// Start or stop typing into the filter. Starting brings the browser forward.
fn edit_filter(tui: &mut Model, on: bool) {
    tui.filter_editing = on;
    if on {
        tui.focus = Pane::Browser;
        tui.tab = Tab::Symbols;
    }
}

/// Start typing into a field of the launch panel, which comes forward, from
/// the field's text. Not while a process is attached: what to launch cannot
/// change under it.
fn edit_launch(tui: &mut Model, app: &core::ModelInner, field: LaunchField) {
    if !app.phase.is_unattached() {
        return;
    }
    focus(tui, Pane::Launch);
    tui.launch_panel.field = field;
    tui.launch_panel.draft = Some(core::launch::field_text(&app.launch, field).into());
}

/// Stop typing into the launch panel, handing the text to the application if
/// `keep`. Text the field cannot take stays, to be put right: the application
/// says why in `launch_refused`, and in its notice.
fn finish_launch_edit<A, D, R>(
    inner: &R,
    app: core::Model,
    mut tui: Model,
    keep: bool,
) -> (State, uniflow::Effect<Action<A>, D>)
where
    A: From<core::Intent> + Send + 'static,
    D: uniflow::Deps,
    R: uniflow::EffectReducer<core::Model, A, D>,
{
    let Some(draft) = tui.launch_panel.draft.take().filter(|_| keep) else {
        return (State { app, tui }, uniflow::Effect::none());
    };
    let set = core::Intent::SetLaunchField {
        field: tui.launch_panel.field,
        text: draft.to_string(),
    };
    let (app, effect) = inner(app, set.into());
    if app.launch_refused.is_some() {
        tui.launch_panel.draft = Some(draft);
    }
    (State { app, tui }, effect.map(Action::App))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names `value` serialises its fields under.
    fn fields(value: impl serde::Serialize) -> Vec<String> {
        let json = serde_json::to_value(value).expect("serialises");
        let object = json.as_object().expect("a struct serialises as an object");
        object.keys().cloned().collect()
    }

    #[test]
    fn no_field_of_the_tuis_model_shares_a_name_with_one_of_the_applications() {
        let app = fields(core::Model::default());
        let tui = fields(Model::default());
        assert!(app.iter().any(|f| f == "phase"), "{app:?}");
        assert!(tui.iter().any(|f| f == "focus"), "{tui:?}");
        for field in &tui {
            assert!(
                !app.contains(field),
                "`{field}` is in both models: flattened into one state, one \
                 would hide the other"
            );
        }
    }
}

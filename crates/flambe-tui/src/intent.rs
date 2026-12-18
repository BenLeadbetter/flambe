//! What the TUI can ask for: the application's intents, and its own.
//!
//! A component asks for things as a [`Request`]: either an application
//! [`Intent`](flambe_core::Intent), which any UI could send, or one of the
//! TUI's own [`Intent`]s, which change only the TUI's [`Model`](crate::Model).
//!
//! A request is also the remote-control wire format, so it derives
//! `Deserialize` and `JsonSchema`. It is untagged: on the wire a request is the
//! intent it holds, in serde's default form for an enum, so `"ToggleRecording"`
//! and `{"Focus":{"pane":"Timeline"}}` are both requests.
//!
//! ```
//! use flambe_core as core;
//! use flambe_tui::{Intent, Request, model::Pane};
//!
//! let parse = |s| serde_json::from_str::<Request>(s);
//! assert_eq!(parse(r#""ToggleRecording""#)?, Request::App(core::Intent::ToggleRecording));
//! assert_eq!(
//!     parse(r#"{"Focus":{"pane":"Timeline"}}"#)?,
//!     Request::Tui(Intent::Focus { pane: Pane::Timeline })
//! );
//! assert!(parse(r#""Detached""#).is_err(), "no intent of either kind");
//! # Ok::<_, serde_json::Error>(())
//! ```

use flambe_core as core;

use core::launch::LaunchField;

use crate::model::Pane;

/// What the TUI can ask of its own state. Each changes only the TUI's
/// [`Model`](crate::Model), apart from [`FinishLaunchEdit`](Intent::FinishLaunchEdit),
/// which hands the text typed to the application.
///
/// A variant's doc comment is user-facing: it is what an MCP client is shown.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum Intent {
    /// Give the keys to a pane: `"Timeline"` (the lanes and the flame chart),
    /// `"Browser"` (the symbol browser), `"CallStack"` (how the selected
    /// call was reached) or `"Launch"` (the launch panel). The state's `focus`
    /// is the pane that has them, and its `tab` the one of the browser, the
    /// call stack and the launch panel that is shown.
    Focus { pane: Pane },
    /// Start (`on: true`) or stop typing into the symbol browser's filter.
    /// Starting brings the browser forward. The state's `filter_editing` is
    /// what was set.
    EditFilter { on: bool },
    /// Select a field of the launch panel: `"Program"`, `"Args"`, `"Cwd"` or
    /// `"Env"`. The state's `launch_panel.field` is the field selected.
    SelectLaunchField { field: LaunchField },
    /// Start typing into a field of the launch panel, from its text. The
    /// state's `launch_panel.draft` is the text while it is being typed. Not
    /// while a process is attached.
    EditLaunch { field: LaunchField },
    /// The text typed into the launch panel's field so far, whole.
    SetLaunchDraft { text: String },
    /// Stop typing into the launch panel: with `keep`, the field takes the
    /// text (arguments and environment split as a shell would); without it,
    /// the text is dropped. Text that is no field's stays, with a notice.
    FinishLaunchEdit { keep: bool },
}

/// Anything a component, or a remote client, can ask for.
///
/// NOTE: untagged, so a name both kinds of intent had would always parse as
/// the application's, and the TUI's could never be sent. A test below keeps
/// the two apart.
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
#[serde(untagged)]
pub enum Request {
    /// For the application.
    App(core::Intent),
    /// For the TUI's own state.
    Tui(Intent),
}

impl From<core::Intent> for Request {
    fn from(intent: core::Intent) -> Request {
        Request::App(intent)
    }
}

impl From<Intent> for Request {
    fn from(intent: Intent) -> Request {
        Request::Tui(intent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The variant names of the externally tagged enum `T`, from its schema:
    /// a unit variant is a string, any other an object of one property.
    fn variants<T: schemars::JsonSchema>() -> Vec<String> {
        let schema = schemars::schema_for!(T);
        let value = schema.as_value();
        let alternatives = value
            .get("oneOf")
            .or_else(|| value.get("anyOf"))
            .and_then(|v| v.as_array())
            .expect("an enum's schema lists its variants");
        alternatives.iter().flat_map(names_of).collect()
    }

    /// The variant names one alternative of an enum's schema accepts.
    fn names_of(alternative: &serde_json::Value) -> Vec<String> {
        let strings = |v: &serde_json::Value| -> Vec<String> {
            let one = v.as_str().map(|s| vec![s.to_string()]);
            let many = v.as_array().map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str().map(str::to_string))
                    .collect()
            });
            one.or(many).unwrap_or_default()
        };
        let mut names = Vec::new();
        for key in ["const", "enum", "required"] {
            if let Some(v) = alternative.get(key) {
                names.extend(strings(v));
            }
        }
        names
    }

    #[test]
    fn no_intent_of_the_tuis_shares_a_name_with_one_of_the_applications() {
        let app = variants::<core::Intent>();
        let tui = variants::<Intent>();
        // NOTE: guards the walk of the schema, which would otherwise pass
        // vacuously if schemars changed its shape.
        assert!(app.iter().any(|n| n == "ToggleRecording"), "{app:?}");
        assert!(app.iter().any(|n| n == "SetFilter"), "{app:?}");
        assert!(tui.iter().any(|n| n == "Focus"), "{tui:?}");
        assert_eq!(tui.len(), 6, "{tui:?}");
        for name in &tui {
            assert!(
                !app.contains(name),
                "{name} is both an application intent and the TUI's: \
                 a request of it would always reach the application"
            );
        }
    }
}

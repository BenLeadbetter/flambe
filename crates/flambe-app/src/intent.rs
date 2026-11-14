//! What a user can ask for: the actions a keypress or a remote client may send.
//!
//! [`Action`] mixes two kinds of thing. Some are requests from the user
//! (`ToggleRecording`, `SelectCall`); the rest are results only an effect may
//! produce (`Attached`, `CaptureAdvanced`). An [`Intent`] is the first kind and
//! nothing else, so anything that turns outside input into an action — the
//! TUI's key map, remote control — goes through this type and cannot forge a
//! result.
//!
//! It is also the remote-control wire format. It derives `Deserialize`, so a new
//! key binding is a new variant here and reaches remote clients with no
//! further work, and its `JsonSchema` is what an MCP client is shown. Keep it
//! that way: a variant must be plain data, and its doc comment is user-facing.
//!
//! On the wire an intent is serde's default form for an enum: a variant with
//! no fields is its name, and one with fields is an object keyed by its name.
//! Each becomes the action of the same name.
//!
//! ```
//! use flambe_app::{Action, Intent};
//!
//! let parse = |s| serde_json::from_str::<Intent>(s);
//! assert_eq!(parse(r#""ToggleRecording""#)?, Intent::ToggleRecording);
//! assert_eq!(parse(r#"{"Attach":{"pid":42}}"#)?, Intent::Attach { pid: 42 });
//!
//! let intent = parse(r#"{"SelectCall":{"thread":7,"depth":1,"index":0}}"#)?;
//! assert!(matches!(
//!     Action::from(intent),
//!     Action::SelectCall(Some(call)) if call.thread.0 == 7 && call.depth == 1
//! ));
//!
//! // `Detached` is an action, but only an effect produces it. It is not an
//! // intent, so no client can forge it.
//! assert!(parse(r#""Detached""#).is_err());
//! # Ok::<_, serde_json::Error>(())
//! ```

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use flambe_aquisition::{CallRef, ThreadId};

use crate::action::Action;
use crate::model::Pane;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum Intent {
    /// Attach to a running process by pid.
    Attach { pid: u32 },
    /// Let go of the process.
    Detach,
    /// `space`: start recording when idle, freeze when recording.
    ToggleRecording,
    /// Give the keys to a pane: `"Timeline"` (the lanes and the flame chart)
    /// or `"Browser"` (the symbol browser). The model's `focus` is the pane
    /// that has them.
    Focus { pane: Pane },
    /// Select a call in the flame chart: the `index`th call, in time order, at
    /// `depth` (outermost `0`) on `thread`. Only in a frozen capture. The
    /// model's `selected` is the selected call.
    SelectCall {
        thread: u32,
        depth: usize,
        index: usize,
    },
    /// Select no call.
    ClearCall,
    /// Show only the functions whose name contains `text`, ignoring case, in
    /// the symbol browser. The selection moves to the first one shown if the
    /// selected function is filtered out.
    SetFilter { text: String },
    /// Start (`on: true`) or stop typing into the symbol browser's filter.
    EditFilter { on: bool },
    /// Select the function at `address` in the symbol browser. The model's
    /// `browser.selected` is the address of the selected function.
    SelectFunction { address: u64 },
    /// Add the function at `address` to the instrumented set on the live
    /// target. Its calls appear in captures recorded from then on.
    Instrument { address: u64 },
    /// Remove the function at `address` from the instrumented set.
    Uninstrument { address: u64 },
    /// Detach and exit.
    Quit,
}

impl From<Intent> for Action {
    fn from(intent: Intent) -> Action {
        match intent {
            Intent::Attach { pid } => Action::Attach(pid),
            Intent::Detach => Action::Detach,
            Intent::ToggleRecording => Action::ToggleRecording,
            Intent::Focus { pane } => Action::Focus(pane),
            Intent::SelectCall {
                thread,
                depth,
                index,
            } => Action::SelectCall(Some(CallRef {
                thread: ThreadId(thread),
                depth,
                index,
            })),
            Intent::ClearCall => Action::SelectCall(None),
            Intent::SetFilter { text } => Action::SetFilter(text.into()),
            Intent::EditFilter { on } => Action::EditFilter(on),
            Intent::SelectFunction { address } => Action::SelectFunction(address),
            Intent::Instrument { address } => Action::Instrument(address),
            Intent::Uninstrument { address } => Action::Uninstrument(address),
            Intent::Quit => Action::Quit,
        }
    }
}

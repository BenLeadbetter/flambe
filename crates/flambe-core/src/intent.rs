//! What a user can ask for: the actions a keypress or a remote client may send.
//!
//! `flambe-app`'s `Action` mixes two kinds of thing. Some are requests from the
//! user (`ToggleRecording`, `SelectCall`); the rest are results only an effect
//! may produce (`Attached`, `CaptureAdvanced`). An [`Intent`] is the first kind
//! and nothing else, so anything that turns outside input into an action — a
//! UI's key map, remote control — goes through this type and cannot forge a
//! result.
//!
//! These are the application's intents, which any UI can send. A UI's own
//! state, such as which pane has the keys, has its own intents in its crate.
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
//! use std::time::Duration;
//! use flambe_core::{Intent, viewport::Viewport};
//!
//! let parse = |s| serde_json::from_str::<Intent>(s);
//! assert_eq!(parse(r#""ToggleRecording""#)?, Intent::ToggleRecording);
//! assert_eq!(parse(r#"{"Attach":{"pid":42}}"#)?, Intent::Attach { pid: 42 });
//!
//! // A `Duration` is serde's: whole seconds and the nanoseconds past them.
//! let shown = parse(
//!     r#"{"SetViewport":{"viewport":{"At":{
//!         "start":{"secs":1,"nanos":500000000},
//!         "per_column":{"secs":0,"nanos":10000000}}}}}"#,
//! )?;
//! assert_eq!(
//!     shown,
//!     Intent::SetViewport {
//!         viewport: Viewport::At {
//!             start: Duration::from_millis(1_500),
//!             per_column: Duration::from_millis(10),
//!         },
//!     }
//! );
//!
//! // `Detached` is an action, but only an effect produces it. It is not an
//! // intent, so no client can forge it.
//! assert!(parse(r#""Detached""#).is_err());
//! # Ok::<_, serde_json::Error>(())
//! ```

use crate::{launch::LaunchField, viewport::Viewport};

#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum Intent {
    /// Attach to a running process by pid.
    Attach { pid: u32 },
    /// Let go of the process.
    Detach,
    /// `space`: start recording when idle, freeze when recording. With no
    /// process, run the launch config's program (as `Launch` does), and after
    /// it has exited, run it again.
    ToggleRecording,
    /// Select a call in the flame chart: the `index`th call, in time order, at
    /// `depth` (outermost `0`) on `thread`. Only in a frozen capture. The
    /// model's `selected` is the selected call. With `viewport`, the timeline
    /// moves there too, as it does to bring a call into view.
    SelectCall {
        thread: u32,
        depth: usize,
        index: usize,
        #[serde(default)]
        viewport: Option<Viewport>,
    },
    /// Select no call.
    ClearCall,
    /// Select a frame in the call-stack tab: the `frame`th caller (nearest
    /// `0`) in the `stack`th way the selected call's function was reached
    /// (most common `0`), as the model's `call_stack.ways` lists them. The
    /// model's `call_stack.selected` is the selected frame. A frame's
    /// `address`, when it has one, is what `Instrument` takes to trace it.
    /// With `extend: true` the selection becomes a range of the frames listed,
    /// across stacks, from `call_stack.anchor` (where the range began: the
    /// selected frame, when there was no range) to this one. Without it, the
    /// range is dropped.
    SelectFrame {
        stack: usize,
        frame: usize,
        #[serde(default)]
        extend: bool,
    },
    /// Select no frame in the call-stack tab, and no range.
    ClearFrame,
    /// What the timeline shows: `"Fit"` (the whole capture), `{"Follow":
    /// {"per_column": d}}` (the newest time, `d` per column) or `{"At":
    /// {"start": s, "per_column": d}}` (from `s` after the capture's start).
    /// The zoom is put on the nearest step (1, 2 or 5 of a power of ten, 100 ns
    /// to 10 s) and the start on a column boundary. The model's `viewport` is
    /// what was set.
    SetViewport { viewport: Viewport },
    /// Show only the functions whose name contains `text`, ignoring case, in
    /// the symbol browser. The selection moves to the first one shown if the
    /// selected function is filtered out. It combines with
    /// `FilterInstrumented`. The list is filtered in the background: it has
    /// settled when the model's `browser.shown_for` is `text` and
    /// `browser.partial` is false.
    SetFilter { text: String },
    /// List only the functions in the instrumented set (`on: true`) in the
    /// symbol browser, or all of them again. It combines with `SetFilter`: with
    /// both, the instrumented functions whose name contains the text. The
    /// model's `browser.only_instrumented` is what was set. With it on, the
    /// list settles at once, and follows the set: a function leaves it when it
    /// has been uninstrumented.
    FilterInstrumented { on: bool },
    /// Select the function at `address` in the symbol browser. The model's
    /// `browser.selected` is the address of the selected function. With
    /// `extend: true` the selection becomes a range of the functions listed,
    /// from `browser.anchor` (where the range began: the selected function,
    /// when there was no range) to `address`. Without it, the range is
    /// dropped. A new filter drops it too.
    SelectFunction {
        address: u64,
        #[serde(default)]
        extend: bool,
    },
    /// Add the function at `address` to the instrumented set on the live
    /// target. Its calls appear in captures recorded from then on.
    Instrument { address: u64 },
    /// Remove the function at `address` from the instrumented set.
    Uninstrument { address: u64 },
    /// Add every function in `addresses` to the instrumented set, as one
    /// batch. Each is added as `Instrument` would add it: those already in the
    /// set, or on their way in or out, are left as they are.
    InstrumentAll { addresses: Vec<u64> },
    /// Remove every function in `addresses` from the instrumented set, as one
    /// batch. Those not in it, or on their way in or out, are left as they are.
    UninstrumentAll { addresses: Vec<u64> },
    /// Set the launch config: the `program` to run (a path), its `args`, the
    /// working directory `cwd` (Flambé's own when left out) and `env`,
    /// `NAME=VALUE` variables added to the environment it inherits. Over remote
    /// control this lets a client run any program as the user Flambé runs as,
    /// the same trust as `Attach`. With nothing attached, the program's
    /// functions are read from disk for the symbol browser, so functions can
    /// be chosen before it runs. A new program empties the instrumented set,
    /// whose functions were the last program's. The model's `launch` is the
    /// config set, and its `launch_refused` why a config was not taken, or
    /// `null` when it was.
    SetLaunch {
        program: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        env: Vec<String>,
    },
    /// Set one field of the launch config (see `SetLaunch`) from `text`, as it
    /// would be typed: `"Program"` and `"Cwd"` as they are, `"Args"` and
    /// `"Env"` split as a shell would split them. Text that is no field's
    /// leaves the config as it was, with a notice saying why. The model's
    /// `launch` is the config set, and its `launch_refused` why text was not
    /// taken, or `null` when it was.
    SetLaunchField { field: LaunchField, text: String },
    /// Run the launch config's program (see `SetLaunch`). It starts
    /// suspended; the instrumented set goes on, a capture starts, and only
    /// then does it run, so the capture holds every call from its first
    /// instruction to its exit. Then the phase is `Exited`, with the capture
    /// kept. After it has exited this runs it again, with the same set: a
    /// function is kept by where it is in its module, the same in every run.
    Launch,
    /// End the program Flambé launched, at once, keeping what it recorded.
    /// A process Flambé attached to is not its to end.
    Kill,
    /// Detach and exit. A program Flambé launched is killed.
    Quit,
    /// Put `text` on the system clipboard, as `y` does with a launch field or
    /// a function's name. Over remote control this is the clipboard of the
    /// Mac Flambé runs on.
    Copy { text: String },
}

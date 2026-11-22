//! The application model: everything the UI shows, as one value.
//!
//! Every field is plain data, an `Arc`, or a persistent structure, so cloning a
//! [`Model`] is reference-count bumps and comparing one is cheap. The capture in
//! particular compares by `(id, generation)`, never by its events — see
//! [`Capture`](flambe_aquisition::Capture)'s `PartialEq`. `tests/value.rs` asserts both properties.
//!
//! The model is also what remote control reports: it derives `Serialize`, so a
//! new field reaches remote clients with no further work. A capture serialises
//! as a summary, never its events — see `Capture`'s `Serialize`.

use std::sync::Arc;

use serde::Serialize;

use crate::{browser::Browser, callstack::CallStack, viewport::Viewport};

/// Where the attachment and the recording are.
///
/// The in-between phases (`Attaching`, `Starting`, `Freezing`, `Detaching`)
/// exist because every acquisition call is asynchronous: between asking and
/// hearing back, a second `space` must not start a second operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub enum Phase {
    #[default]
    Detached,
    Attaching {
        pid: u32,
    },
    /// Attached, not recording.
    Idle,
    Starting,
    Recording {
        capture: flambe_aquisition::CaptureId,
    },
    Freezing,
    Detaching,
}

impl Phase {
    pub fn is_recording(&self) -> bool {
        matches!(self, Phase::Recording { .. })
    }
}

/// The process we are attached to.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Target {
    pub pid: u32,
    pub backend: flambe_aquisition::BackendInfo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Severity {
    Warning,
    Error,
}

/// The last thing worth telling the user that is not part of the capture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Notice {
    pub severity: Severity,
    pub message: Arc<str>,
}

impl Notice {
    pub fn warning(message: impl Into<Arc<str>>) -> Notice {
        Notice {
            severity: Severity::Warning,
            message: message.into(),
        }
    }

    pub fn error(message: impl Into<Arc<str>>) -> Notice {
        Notice {
            severity: Severity::Error,
            message: message.into(),
        }
    }
}

/// The target's functions, as the symbol browser lists them.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub enum Functions {
    /// Not attached, so there is nothing to list.
    #[default]
    NotLoaded,
    /// Being read from the executable on disk.
    Loading,
    /// Serialises as a summary: see [`FunctionList`](flambe_aquisition::FunctionList).
    Loaded(flambe_aquisition::FunctionList),
    Failed(Arc<str>),
}

impl Functions {
    pub fn loaded(&self) -> Option<&flambe_aquisition::FunctionList> {
        match self {
            Functions::Loaded(list) => Some(list),
            _ => None,
        }
    }
}

/// The panes that take keys: one has the focus at a time.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum Pane {
    /// The thread lanes and the flame chart.
    Timeline,
    /// The symbol browser.
    #[default]
    Browser,
    /// The call-stack tab: how the selected call was reached.
    CallStack,
}

/// Which of the tabs beside the inspector is shown: the last of them to have
/// had the focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub enum Tab {
    #[default]
    Symbols,
    CallStack,
}

/// A function in the instrumented set, or on its way in or out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Probe {
    /// Asked for; the target has not answered yet.
    Adding,
    /// On the live target.
    On(#[serde(serialize_with = "probe_index")] flambe_aquisition::ProbeId),
    /// Asked to come off; the target has not answered yet.
    Removing(#[serde(serialize_with = "probe_index")] flambe_aquisition::ProbeId),
}

fn probe_index<S: serde::Serializer>(
    probe: &flambe_aquisition::ProbeId,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_u32(probe.0)
}

#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct Model {
    pub phase: Phase,
    pub target: Option<Target>,
    /// The latest snapshot while recording, or the last frozen capture.
    pub capture: Option<Arc<flambe_aquisition::Capture>>,
    /// The call selected in the flame chart, in the capture on screen. Only
    /// ever one, and only in a frozen capture.
    pub selected: Option<flambe_aquisition::CallRef>,
    /// How the selected call was reached, for the call-stack tab. Built
    /// when a call is selected, and `None` when none is.
    pub call_stack: Option<CallStack>,
    /// The pane the keys go to.
    pub focus: Pane,
    /// The tab shown below the inspector.
    pub tab: Tab,
    /// What part of the capture the timeline shows. Kept snapped to the grid
    /// and the zoom steps.
    pub viewport: Viewport,
    pub notice: Option<Notice>,
    /// The target's functions, for the symbol browser.
    pub functions: Functions,
    pub browser: Browser,
    /// The instrumented set, keyed by function address.
    pub instrumented: rpds::HashTrieMapSync<u64, Probe>,
    /// The user asked to quit. The binary exits once this is set and the phase
    /// is back to [`Phase::Detached`], so the target is let go of first.
    pub quitting: bool,
}

impl Model {
    /// True once it is safe for the binary to exit.
    pub fn finished(&self) -> bool {
        self.quitting && self.phase == Phase::Detached
    }
}

//! The application model: everything the UI shows, as one value.
//!
//! Every field is plain data, an `Arc`, or a persistent structure, so cloning a
//! [`Model`] is reference-count bumps and comparing one is cheap. The capture in
//! particular compares by `(id, generation)`, never by its events — see
//! [`Capture`](flambe_acquisition::Capture)'s `PartialEq`. `tests/value.rs` asserts both properties.
//!
//! The model is also what remote control reports: it derives `Serialize`, so a
//! new field reaches remote clients with no further work. A capture serialises
//! as a summary, never its events — see `Capture`'s `Serialize`.

use std::sync::Arc;

use serde::Serialize;

use flambe_acquisition as acquisition;

use crate::{browser::Browser, callstack::CallStack, viewport::Viewport};

/// Where the attachment and the recording are.
///
/// The in-between phases (`Attaching`, `Launching`, `Starting`, `Freezing`,
/// `Killing`, `Detaching`) exist because every acquisition call is
/// asynchronous: between asking and hearing back, a second `space` must not
/// start a second operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub enum Phase {
    #[default]
    Detached,
    Attaching {
        pid: u32,
    },
    /// Starting the launch config's program suspended, putting the
    /// instrumented set on it and starting a capture. It has not run yet.
    Launching,
    /// Attached, not recording.
    Idle,
    Starting,
    Recording {
        capture: acquisition::CaptureId,
    },
    Freezing,
    /// Killing a program Flambé launched, and freezing what it recorded.
    Killing,
    Detaching,
    /// A program Flambé launched has ended. Its capture stays, and nothing is
    /// attached. It says nothing of how the program ended: issue #16.
    Exited {
        pid: u32,
    },
}

impl Phase {
    /// Nothing is attached, and nothing is on its way to being.
    pub fn is_unattached(&self) -> bool {
        matches!(self, Phase::Detached | Phase::Exited { .. })
    }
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
    pub backend: acquisition::BackendInfo,
    pub kind: TargetKind,
}

/// How Flambé came to be attached to a process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum TargetKind {
    /// It was running already. Flambé lets go of it, and never ends it.
    Attached,
    /// Flambé launched it, and ends it when it lets go.
    Launched,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Severity {
    /// Something done as asked, such as a copy.
    Info,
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
    pub fn info(message: impl Into<Arc<str>>) -> Notice {
        Notice {
            severity: Severity::Info,
            message: message.into(),
        }
    }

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
    /// Serialises as a summary: see [`FunctionList`](flambe_acquisition::FunctionList).
    Loaded(acquisition::FunctionList),
    Failed(Arc<str>),
}

impl Functions {
    pub fn loaded(&self) -> Option<&acquisition::FunctionList> {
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
    /// The launch panel: the program to run, its arguments, directory and
    /// environment.
    Launch,
}

/// Which of the tabs beside the inspector is shown: the last of them to have
/// had the focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub enum Tab {
    #[default]
    Symbols,
    CallStack,
    Launch,
}

/// The launch panel's state: the field selected, and the text being typed
/// into it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct LaunchPanel {
    pub field: crate::launch::LaunchField,
    /// The field's text while it is being edited, `None` when it is not.
    pub draft: Option<Arc<str>>,
}

/// A function, by where it is in its module: the same in every run of a
/// program, wherever the module is loaded. What the instrumented set holds,
/// since a runtime address is wrong in the next run (issue #17).
///
/// It serialises, and displays, as `module+0xoffset`.
///
/// ```
/// use flambe_acquisition::{FunctionEntry, FunctionList};
/// use flambe_app::Function;
///
/// let entry = FunctionEntry { name: "update".into(), address: 0x1_0000_3f5c };
/// let list = FunctionList::new("demo".into(), vec![entry]).with_base(0x1_0000_0000);
/// let function = Function::listed(&list, 0x1_0000_3f5c);
/// assert_eq!(function.to_string(), "demo+0x3f5c");
/// assert_eq!(function.address_in(&list), Some(0x1_0000_3f5c));
/// assert_eq!(serde_json::to_value(&function)?, "demo+0x3f5c");
/// # Ok::<_, serde_json::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Function {
    pub module: Arc<str>,
    pub offset: u64,
}

impl Function {
    /// The function at `address` in `list`, a module's functions as read at
    /// its base.
    pub fn listed(list: &acquisition::FunctionList, address: u64) -> Function {
        Function {
            module: Arc::clone(list.module()),
            offset: address.wrapping_sub(list.base()),
        }
    }

    /// Where it is in `list`, if `list` is its module's.
    pub fn address_in(&self, list: &acquisition::FunctionList) -> Option<u64> {
        (*self.module == **list.module()).then(|| list.base() + self.offset)
    }

    /// How the acquisition layer names it.
    pub fn spec(&self) -> acquisition::FunctionSpec {
        acquisition::FunctionSpec::ModuleOffset {
            module: Arc::clone(&self.module),
            offset: self.offset,
        }
    }
}

impl std::fmt::Display for Function {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}+{:#x}", self.module, self.offset)
    }
}

impl Serialize for Function {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// A function in the instrumented set, or on its way in or out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Probe {
    /// Chosen with no process to put it on: it goes on as the next launch
    /// starts.
    Chosen,
    /// Asked for; the target has not answered yet.
    Adding,
    /// On the live target.
    On(#[serde(serialize_with = "probe_index")] acquisition::ProbeId),
    /// Waiting for its module to load, and goes on as it does (issue #18).
    Waiting(#[serde(serialize_with = "probe_index")] acquisition::ProbeId),
    /// Asked to come off; the target has not answered yet.
    Removing(#[serde(serialize_with = "probe_index")] acquisition::ProbeId),
}

impl Probe {
    /// The probe on the target, placed or waiting, that is not on its way out.
    pub fn standing(&self) -> Option<acquisition::ProbeId> {
        match self {
            Probe::On(probe) | Probe::Waiting(probe) => Some(*probe),
            Probe::Chosen | Probe::Adding | Probe::Removing(_) => None,
        }
    }
}

/// The instrumented set, as a map from `module+0xoffset` to its probe.
fn by_function<S: serde::Serializer>(
    set: &rpds::HashTrieMapSync<Function, Probe>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_map(set.iter().map(|(f, p)| (f.to_string(), p)))
}

fn probe_index<S: serde::Serializer>(
    probe: &acquisition::ProbeId,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_u32(probe.0)
}

/// The whole application state, as the store holds it and every reader sees it.
///
/// A value, shared: a copy is one reference count however large the state is,
/// and the reducer changes it by copy on write
/// ([`reduce`](crate::reducer::reduce)). Read through it as through the
/// [`ModelInner`] it shares.
pub type Model = Arc<ModelInner>;

/// What a [`Model`] shares.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct ModelInner {
    pub phase: Phase,
    pub target: Option<Target>,
    /// The latest snapshot while recording, or the last frozen capture.
    pub capture: Option<Arc<acquisition::Capture>>,
    /// The call selected in the flame chart, in the capture on screen. Only
    /// ever one, and only in a frozen capture.
    pub selected: Option<acquisition::CallRef>,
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
    /// The program to launch, and how. Kept to run it again.
    pub launch: acquisition::LaunchSpec,
    pub launch_panel: LaunchPanel,
    /// The instrumented set. It serialises as a map from `module+0xoffset`.
    #[serde(serialize_with = "by_function")]
    pub instrumented: rpds::HashTrieMapSync<Function, Probe>,
    /// The user asked to quit. The binary exits once this is set and the phase
    /// is back to [`Phase::Detached`], so the target is let go of first.
    pub quitting: bool,
}

impl ModelInner {
    /// The function at `address`, as the symbol browser or the call stack
    /// lists it: an address is how a key or a remote client names a function,
    /// and the instrumented set holds where it is in its module.
    pub fn function_at(&self, address: u64) -> Option<Function> {
        if let Some(list) = self.functions.loaded()
            && list.position(address).is_some()
        {
            return Some(Function::listed(list, address));
        }
        let frames = self.call_stack.as_ref()?.ways.iter();
        frames
            .flat_map(|way| way.frames.iter().flat_map(|frames| frames.iter()))
            .find(|frame| frame.address == Some(address))?
            .function
            .clone()
    }

    /// True once it is safe for the binary to exit.
    pub fn finished(&self) -> bool {
        self.quitting && self.phase.is_unattached()
    }

    /// Whether the process attached to is one Flambé launched.
    pub fn launched(&self) -> bool {
        self.target
            .as_ref()
            .is_some_and(|target| target.kind == TargetKind::Launched)
    }
}

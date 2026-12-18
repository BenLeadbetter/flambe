//! The TUI's own state: which pane has the keys, which tab is shown, and the
//! text being typed. None of it is the application's: a different UI would
//! keep different state, and `flambe-core`'s model knows nothing of it.
//!
//! It lives in the store beside the application's model (see
//! [`store`](crate::store)), and changes only through the TUI's
//! [`Intent`](crate::Intent)s, so it is still rebuilt from a sequence of
//! actions like the rest of the model.

use std::sync::Arc;

use flambe_core as core;

use core::launch::LaunchField;

/// The panes that take keys: one has the focus at a time.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Default,
    serde::Serialize,
    serde::Deserialize,
    schemars::JsonSchema,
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
pub enum Tab {
    #[default]
    Symbols,
    CallStack,
    Launch,
}

/// The launch panel's state: the field selected, and the text being typed
/// into it.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize)]
pub struct LaunchPanel {
    pub field: LaunchField,
    /// The field's text while it is being edited, `None` when it is not.
    pub draft: Option<Arc<str>>,
}

/// Everything the TUI keeps of its own.
///
/// NOTE: it serialises flattened beside the application's model (see
/// [`State`](crate::store::State)), so no field may share a name with one of
/// `flambe_core::ModelInner`'s.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize)]
pub struct Model {
    /// The pane the keys go to.
    pub focus: Pane,
    /// The tab shown below the inspector.
    pub tab: Tab,
    /// Keys are going into the symbol browser's filter.
    pub filter_editing: bool,
    pub launch_panel: LaunchPanel,
}

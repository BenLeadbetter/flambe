//! What a backend says of itself, and what it is asked to run: the values of
//! acquisition's backend boundary that the application stores.
//!
//! The `Backend` trait itself, and everything that talks to a live target, is a
//! service and lives in `flambe-acquisition`.

use std::sync::Arc;

use crate::{cost::ProbeCost, thread::ThreadIdSpace};

/// Identifies one probe on the live target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProbeId(pub u32);

/// A program for Flambé to start, rather than attach to (launch mode).
///
/// A value, like the instrumented set: the app keeps one in its model to
/// relaunch from. Its lists are `Arc` slices rather than `rpds` vectors: they
/// are replaced whole, never edited, and comparing two (which the model does
/// on every change) allocates nothing.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize)]
pub struct LaunchSpec {
    /// The executable's path.
    pub program: Arc<str>,
    /// Its arguments, not counting the program itself.
    pub args: Arc<[Arc<str>]>,
    /// Where it runs, or Flambé's own working directory.
    pub cwd: Option<Arc<str>>,
    /// Variables added to Flambé's own environment, as `(name, value)`.
    pub env: Arc<[(Arc<str>, Arc<str>)]>,
}

impl LaunchSpec {
    /// Run `program` with `args`, in Flambé's working directory.
    ///
    /// ```
    /// use flambe_core::LaunchSpec;
    ///
    /// let spec = LaunchSpec::new("/bin/echo", ["hello"]);
    /// assert_eq!(&*spec.program, "/bin/echo");
    /// assert_eq!(spec.args.iter().map(|a| &**a).collect::<Vec<_>>(), ["hello"]);
    /// assert_eq!(spec.cwd, None);
    /// ```
    pub fn new<A: AsRef<str>>(program: &str, args: impl IntoIterator<Item = A>) -> LaunchSpec {
        LaunchSpec {
            program: Arc::from(program),
            args: args
                .into_iter()
                .map(|arg| Arc::from(arg.as_ref()))
                .collect(),
            cwd: None,
            env: Arc::new([]),
        }
    }

    /// The same, with `name` set to `value` in the program's environment.
    ///
    /// ```
    /// use flambe_core::LaunchSpec;
    ///
    /// let spec = LaunchSpec::new("/bin/echo", ["hello"]).with_env("LANG", "C");
    /// assert_eq!(spec.env.iter().map(|(k, v)| (&**k, &**v)).collect::<Vec<_>>(), [("LANG", "C")]);
    /// ```
    pub fn with_env(mut self, name: &str, value: &str) -> LaunchSpec {
        let added = (Arc::from(name), Arc::from(value));
        self.env = self.env.iter().cloned().chain([added]).collect();
        self
    }

    /// The first of its strings that holds a NUL, which no program, argument,
    /// directory or environment variable can.
    ///
    /// ```
    /// use flambe_core::LaunchSpec;
    ///
    /// assert_eq!(LaunchSpec::new("/bin/echo", ["hi"]).with_nul(), None);
    /// assert_eq!(LaunchSpec::new("/bin/echo", ["h\0i"]).with_nul(), Some("h\0i"));
    /// ```
    pub fn with_nul(&self) -> Option<&str> {
        let program = std::iter::once(&*self.program);
        let args = self.args.iter().map(|a| &**a);
        let cwd = self.cwd.as_deref();
        let env = self.env.iter().flat_map(|(k, v)| [&**k, &**v]);
        program
            .chain(args)
            .chain(cwd)
            .chain(env)
            .find(|text| text.contains('\0'))
    }
}

/// What a backend can do. Reported rather than assumed, because the two backends
/// M0 characterised differ on every line of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Capabilities {
    /// Whether the backend reports thread run states, for the thread lanes.
    pub thread_states: bool,
    pub instrumentation: bool,
    /// Whether the instrumented set can change while the target runs — the M4
    /// loop depends on this.
    pub live_instrumented_set: bool,
    /// Whether the backend can name addresses we could not resolve from disk.
    pub remote_symbolication: bool,
}

/// How much to trust a [`crate::event::EventKind::ThreadSwitch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum SchedulingFidelity {
    /// From kernel scheduling trace: a transition is observed when it happens.
    Kernel,
    /// Inferred from polled thread state: a transition is observed no sooner
    /// than the next poll, and short ones are missed entirely.
    Polled,
    /// No scheduling information at all.
    None,
}

/// A backend's self-description.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct BackendInfo {
    pub name: Arc<str>,
    /// Version of the underlying engine, for the record.
    pub engine_version: Option<Arc<str>>,
    pub capabilities: Capabilities,
    /// The cost of one instrumented boundary. M0: this is a property of the
    /// backend, not a constant, and it is what the UI must warn from.
    pub probe_cost: ProbeCost,
    pub scheduling_fidelity: SchedulingFidelity,
    /// The identity space the backend's *raw* thread ids are in, before
    /// normalisation. Reported for diagnostics; consumers above this crate only
    /// ever see [`ThreadId`](crate::ThreadId).
    pub raw_thread_id_space: ThreadIdSpace,
    pub requires_root: bool,
}

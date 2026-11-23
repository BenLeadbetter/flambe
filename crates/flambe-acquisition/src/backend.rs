//! The `Backend` trait: the only thing above this crate knows about acquisition.
//!
//! Nothing above `flambe-acquisition` may know whether an event came from Frida,
//! DTrace or the sampler. That is not speculative generality — it is what keeps
//! a Linux or Windows backend possible later, and it is what stops the "one
//! timeline" rule from breaking the first time two backends run together.
//!
//! **Normalisation happens here, at the boundary, and not above it.** M0
//! measured that Frida and DTrace agree on neither the clock nor the thread
//! identity, and both disagreements are convertible ([`crate::clock::ClockOffset`],
//! [`crate::thread::ThreadNormaliser`]). A `Backend` that handed raw values
//! upward would silently place instrumentation events ~4.6 days away from the
//! samples they belong with.
//!
//! **Events are pulled, never pushed.** [`Backend::events`] drains whatever has
//! accumulated since the last call. This is M0's finding surfacing as
//! architecture: the `frida` crate's streaming message path is unsound in
//! 0.17.2, and independently, a push interface would deliver events at event
//! rate to a consumer that can only run at UI rate.

use std::sync::Arc;

use crate::{
    callers::StackRef,
    clock::Nanos,
    cost::ProbeCost,
    event::RunState,
    symbols::{Module, ModuleMap, ResolvedFrame, SymbolError},
    thread::{ThreadId, ThreadIdSpace},
};

/// Identifies one probe on the live target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProbeId(pub u32);

/// How to name the function the user wants instrumented.
///
/// Names are `Arc<str>`: a spec is part of the application's instrumented-set
/// state, and state in Flambé clones by pointer. See the crate docs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FunctionSpec {
    /// By symbol name, mangled or not. What `flambe instrument foo` gives us.
    Name(Arc<str>),
    /// By runtime address. What selecting a frame in a sampled stack gives us,
    /// and the form that survives a function having no name at all.
    Address(u64),
    /// By module and offset from its base — ASLR-independent, so this is the
    /// form a saved instrumented-set can be restored from.
    ModuleOffset { module: Arc<str>, offset: u64 },
}

impl std::fmt::Display for FunctionSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FunctionSpec::Name(n) => write!(f, "{n}"),
            FunctionSpec::Address(a) => write!(f, "{a:#x}"),
            FunctionSpec::ModuleOffset { module, offset } => write!(f, "{module}+{offset:#x}"),
        }
    }
}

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
    /// use flambe_acquisition::LaunchSpec;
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
    /// use flambe_acquisition::LaunchSpec;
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
    /// use flambe_acquisition::LaunchSpec;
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

/// A function currently being traced on the live target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstrumentedFunction {
    pub probe: ProbeId,
    /// What the user asked for.
    pub spec: FunctionSpec,
    /// Where it resolved to.
    pub address: u64,
    pub resolved: ResolvedFrame,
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
    /// ever see [`ThreadId`].
    pub raw_thread_id_space: ThreadIdSpace,
    pub requires_root: bool,
}

/// One event as a backend produces it: already normalised in time and thread,
/// but still addressed by runtime address rather than by the capture's interned
/// ids, because interning is the recorder's job and not the backend's.
///
/// `Sample` borrows its frames so that draining a million samples allocates
/// nothing per sample.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RawEvent<'a> {
    Enter {
        probe: ProbeId,
        thread: ThreadId,
        timestamp: Nanos,
        /// The stack the call was made from, if the probe took one. Its frames
        /// come in a [`RawEvent::Stack`], perhaps in an earlier drain or a
        /// later one: see [`crate::callers`].
        stack: Option<StackRef>,
    },
    Exit {
        probe: ProbeId,
        thread: ThreadId,
        timestamp: Nanos,
    },
    /// A sampled call stack, **leaf first**, as runtime addresses.
    Sample {
        thread: ThreadId,
        timestamp: Nanos,
        frames: &'a [u64],
        state: RunState,
        /// True when the unwinder hit its frame limit, so this stack is a
        /// prefix of the real one rather than the whole of it.
        truncated: bool,
        /// True when the thread belongs to the instrumentation agent rather
        /// than to the program being profiled.
        agent_thread: bool,
    },
    ThreadState {
        thread: ThreadId,
        timestamp: Nanos,
        state: RunState,
    },
    /// The name a thread has given itself, reported when it is first seen and
    /// whenever it changes. Rare: a control event, not per-sample data.
    ThreadName { thread: ThreadId, name: &'a str },
    /// A stack a probe took at a function's entry, sent once and referred to
    /// by `id` from then on.
    ///
    /// `frames` are return addresses, **leaf first**: the first is in the
    /// function that made the call. They run out to the thread's entry point,
    /// or, when `parent` is set, to the instrumented call this one is nested
    /// in, whose own stack is the rest. Rare: once per distinct stack.
    Stack {
        id: StackRef,
        parent: Option<StackRef>,
        thread: ThreadId,
        frames: &'a [u64],
    },
    /// A probe that was waiting for its module (see
    /// [`Backend::instrument_when_loaded`]) went on at `address` as the module
    /// loaded. It comes before any of the probe's calls.
    ProbePlaced { probe: ProbeId, address: u64 },
}

/// Where drained events go. Implemented by the recorder side; the backend only
/// pushes.
pub trait EventSink {
    fn accept(&mut self, event: RawEvent<'_>);
}

/// What one call to [`Backend::events`] produced.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DrainReport {
    pub events: u64,
    /// Events the target's ring buffer overwrote before we drained it. Non-zero
    /// means the capture is incomplete and has to say so.
    pub dropped: u64,
}

pub type Result<T> = std::result::Result<T, AcquisitionError>;

#[derive(Debug, thiserror::Error)]
pub enum AcquisitionError {
    #[error("could not attach to pid {pid}: {message}")]
    Attach { pid: u32, message: String },

    #[error("could not launch {program}: {message}")]
    Launch { program: String, message: String },

    #[error("not attached to a process")]
    NotAttached,

    #[error("backend is not recording")]
    NotStarted,

    #[error("no symbol named {0:?} in the target or its modules")]
    SymbolNotFound(String),

    #[error("{spec} resolved to {address:#x} but a probe could not be placed: {message}")]
    ProbeFailed {
        spec: FunctionSpec,
        address: u64,
        message: String,
    },

    #[error("no probe with id {0:?}")]
    NoSuchProbe(ProbeId),

    #[error("agent call {call} failed: {message}")]
    Agent { call: String, message: String },

    #[error("agent returned something unexpected from {call}: {message}")]
    Protocol { call: String, message: String },

    #[error("{0} is not supported by this backend")]
    Unsupported(String),

    #[error(transparent)]
    Symbol(#[from] SymbolError),

    #[error(transparent)]
    Io(#[from] std::io::Error),

    /// The target is gone. Nothing more can be drained from it, but what
    /// already was is still good.
    #[error("the target process (pid {pid}) has exited")]
    TargetExited { pid: u32 },

    /// A call into the target got no answer in time. The backend cannot tell
    /// a dead target from a stopped one here, and either way it will not ask
    /// again.
    #[error("the target process (pid {pid}) stopped answering: {call} took over {after:?}")]
    Unresponsive {
        pid: u32,
        call: &'static str,
        after: std::time::Duration,
    },
}

impl AcquisitionError {
    /// True when the session can do nothing more with its target, so the
    /// caller should freeze what it has and let go.
    ///
    /// ```
    /// use std::time::Duration;
    /// use flambe_acquisition::AcquisitionError;
    ///
    /// assert!(AcquisitionError::TargetExited { pid: 1 }.ends_session());
    /// let after = Duration::from_secs(2);
    /// assert!(AcquisitionError::Unresponsive { pid: 1, call: "drain", after }.ends_session());
    /// assert!(!AcquisitionError::NotStarted.ends_session());
    /// ```
    pub fn ends_session(&self) -> bool {
        matches!(
            self,
            AcquisitionError::TargetExited { .. } | AcquisitionError::Unresponsive { .. }
        )
    }
}

/// An acquisition engine: thread states, instrumentation, or both.
///
/// Implementors are private to this crate. The trait is public so the
/// application can hold `Box<dyn Backend>` without knowing which one it has.
pub trait Backend: Send {
    fn info(&self) -> &BackendInfo;

    /// Begin producing events. Idempotent.
    fn start(&mut self) -> Result<()>;

    /// Stop producing events. Probes stay in place, so a subsequent `start`
    /// resumes the same instrumented set — which is what "recording is a window,
    /// not a session" means at this layer.
    fn stop(&mut self) -> Result<()>;

    /// Place a probe on a function.
    fn instrument(&mut self, spec: &FunctionSpec) -> Result<InstrumentedFunction>;

    /// Place a probe on a function in a module that may not be loaded yet:
    /// now if it is, or as it loads (launch mode, issue #18).
    ///
    /// Only a [`FunctionSpec::ModuleOffset`] can wait. It names its module, so
    /// a function waiting for one is meant; a name that is in no module may
    /// be a typo, and stays an error. The probe's events start with a
    /// [`RawEvent::ProbePlaced`] saying where it went, and until then it is
    /// in [`Backend::waiting`], not [`Backend::instrumented`]. It is removed
    /// with [`Backend::uninstrument`], placed or not.
    fn instrument_when_loaded(&mut self, spec: &FunctionSpec) -> Result<ProbeId> {
        let _ = spec;
        Err(AcquisitionError::Unsupported(
            "waiting for a module to load".into(),
        ))
    }

    /// The probes waiting for their module to load.
    fn waiting(&self) -> Vec<(ProbeId, FunctionSpec)> {
        Vec::new()
    }

    /// Remove a probe.
    fn uninstrument(&mut self, probe: ProbeId) -> Result<()>;

    /// The functions currently traced on the live target.
    fn instrumented(&self) -> Vec<InstrumentedFunction>;

    /// Drain everything accumulated since the last call.
    ///
    /// This is the pull in "pull, don't push". Called at UI rate by the session's
    /// drain loop, never by the reducer.
    fn events(&mut self, sink: &mut dyn EventSink) -> Result<DrainReport>;

    /// Drain what can still be read once the target has gone, without asking
    /// it for anything.
    ///
    /// A backend whose events reach the host only by asking the target has
    /// nothing to give, which is the default. One that shares memory with the
    /// target can still read it: the mapping outlives the process.
    fn final_events(&mut self, sink: &mut dyn EventSink) -> DrainReport {
        let _ = sink;
        DrainReport::default()
    }

    /// The target's loaded modules. May change as the target `dlopen`s.
    fn modules(&mut self) -> Result<ModuleMap>;

    /// The target's main executable, if the backend knows which module it is.
    fn main_module(&self) -> Option<Module> {
        None
    }

    /// Name addresses that could not be resolved from disk — system dylibs in
    /// the dyld shared cache, mostly. Backends without the capability return
    /// `Unsupported` rather than a vector of `None`s, so the caller can tell the
    /// two apart.
    fn symbolicate_remote(&mut self, addresses: &[u64]) -> Result<Vec<Option<ResolvedFrame>>> {
        let _ = addresses;
        Err(AcquisitionError::Unsupported("remote symbolication".into()))
    }

    /// Resolve a symbol name to a runtime address using whatever the backend
    /// itself can see.
    ///
    /// The caller resolves host-side first — reading the Mach-O from disk sees
    /// the whole symbol table, including the local symbols an ordinary Rust
    /// function compiles to. This is the second attempt, for code the host has
    /// no file to read: on macOS 15 some system dylibs exist on disk and some
    /// live only in the dyld shared cache, and only the target can see inside
    /// the latter.
    ///
    /// `Ok(None)` means "looked, not found"; the default implementation means
    /// "this backend cannot look".
    fn resolve_symbol(&mut self, name: &str) -> Result<Option<u64>> {
        let _ = name;
        Ok(None)
    }

    /// End a target this backend launched, at once.
    ///
    /// Only a launched target can be killed: an attached one is not Flambé's
    /// to end, which is the default.
    fn kill(&mut self) -> Result<()> {
        Err(AcquisitionError::Unsupported(
            "killing a target it did not launch".into(),
        ))
    }

    /// Whether the target is still there, without asking it anything.
    ///
    /// For noticing that a target has gone while nothing is recording, when no
    /// drain would. An error that [ends the session] says it has gone.
    ///
    /// [ends the session]: AcquisitionError::ends_session
    fn alive(&mut self) -> Result<()> {
        Ok(())
    }

    /// Let a target that was started suspended run.
    ///
    /// Only a launched target starts suspended; a backend that attached has
    /// nothing to resume, which is the default.
    fn resume(&mut self) -> Result<()> {
        Err(AcquisitionError::Unsupported(
            "resuming a target it did not launch".into(),
        ))
    }

    /// Turn thread-state polling on or off for subsequent captures.
    ///
    /// Separate from instrumentation because they are separate decisions: the
    /// thread lanes need polling, and a measurement of probe cost alone does
    /// not want it.
    fn set_polling_enabled(&mut self, enabled: bool) -> Result<()> {
        let _ = enabled;
        Err(AcquisitionError::Unsupported("thread-state polling".into()))
    }

    /// Set the thread-state poll interval. Returns the interval actually
    /// achieved, which may be coarser than asked for.
    fn set_poll_interval(&mut self, interval: std::time::Duration) -> Result<std::time::Duration> {
        let _ = interval;
        Err(AcquisitionError::Unsupported("thread-state polling".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spec_prints_as_the_user_wrote_it() {
        assert_eq!(FunctionSpec::Name("B".into()).to_string(), "B");
        assert_eq!(
            FunctionSpec::Address(0x1020de0c0).to_string(),
            "0x1020de0c0"
        );
        assert_eq!(
            FunctionSpec::ModuleOffset {
                module: "target".into(),
                offset: 0x20c0
            }
            .to_string(),
            "target+0x20c0"
        );
    }

    #[test]
    fn unsupported_is_distinguishable_from_failure() {
        let e = AcquisitionError::Unsupported("sampling".into());
        assert_eq!(e.to_string(), "sampling is not supported by this backend");
    }
}

//! Thread identity, normalised at the backend boundary.
//!
//! macOS gives a thread two unrelated identities and M0 measured both backends
//! picking a different one: Frida reports the **Mach thread port name**
//! (`mach_thread_self()`, e.g. `259`), DTrace reports `pthread_threadid_np()`
//! (e.g. `14346879`). Correlating a sample with an instrumentation event means
//! they must agree, so one is canonical and the other is converted before it
//! leaves its backend.

use std::collections::HashMap;

/// The canonical thread identity: the **Mach thread port name** in the target
/// task.
///
/// Chosen over `pthread_threadid_np` because it is what the instrumentation
/// probe can read for free — `gum_invocation_context_get_thread_id()` returns
/// it, and asking the probe body to convert would put a `pthread` call on the
/// hot path M0 measured at 85 ns.
///
/// Caveat worth knowing: a port *name* is scoped to the task and is recycled
/// after a thread exits, so a long capture across many short-lived threads can
/// see the same `ThreadId` refer to two different threads. Nothing in M1 relies
/// on the id being unique for all time; a capture that needs to distinguish
/// them will have to pair the id with a first-seen timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
#[serde(transparent)]
pub struct ThreadId(pub u32);

impl std::fmt::Display for ThreadId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Which of macOS's two thread identities a backend's raw ids are expressed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum ThreadIdSpace {
    /// Mach thread port name — the canonical space. Frida.
    MachPort,
    /// `pthread_threadid_np` — a 64-bit system-wide id. DTrace.
    PthreadThreadId,
}

/// Translates a backend's raw thread ids into [`ThreadId`]s.
///
/// A backend already in the canonical space gets [`ThreadNormaliser::identity`]
/// and pays nothing. One that is not carries a mapping learned from the target,
/// which is why the M0 spike target prints both identities for every thread: it
/// is the only place where the pairing is observable.
#[derive(Debug, Clone)]
pub struct ThreadNormaliser {
    space: ThreadIdSpace,
    /// Only populated for non-canonical spaces.
    to_mach: HashMap<u64, ThreadId>,
}

impl ThreadNormaliser {
    /// For a backend that already reports Mach thread ports.
    pub fn identity() -> Self {
        ThreadNormaliser {
            space: ThreadIdSpace::MachPort,
            to_mach: HashMap::new(),
        }
    }

    /// For a backend reporting `pthread_threadid_np` values.
    pub fn pthread() -> Self {
        ThreadNormaliser {
            space: ThreadIdSpace::PthreadThreadId,
            to_mach: HashMap::new(),
        }
    }

    pub fn space(&self) -> ThreadIdSpace {
        self.space
    }

    /// Record that `pthread_threadid` and `mach_port` are the same thread.
    ///
    /// Ignored for a canonical backend, so a caller need not branch on the space.
    pub fn learn(&mut self, pthread_threadid: u64, mach_port: ThreadId) {
        if self.space != ThreadIdSpace::MachPort {
            self.to_mach.insert(pthread_threadid, mach_port);
        }
    }

    /// Normalise one raw id.
    ///
    /// Returns `None` when the pairing has not been learned, rather than
    /// inventing an id: an event attributed to the wrong thread is worse than
    /// an event we admit we cannot place, because it corrupts the per-thread
    /// stack discipline every projection depends on.
    pub fn normalise(&self, raw: u64) -> Option<ThreadId> {
        match self.space {
            ThreadIdSpace::MachPort => u32::try_from(raw).ok().map(ThreadId),
            ThreadIdSpace::PthreadThreadId => self.to_mach.get(&raw).copied(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_canonical_backend_passes_ids_straight_through() {
        let n = ThreadNormaliser::identity();
        assert_eq!(n.normalise(259), Some(ThreadId(259)));
        assert_eq!(
            n.normalise(u64::from(u32::MAX) + 1),
            None,
            "not a port name"
        );
    }

    #[test]
    fn a_pthread_backend_needs_the_pairing_before_it_can_place_an_event() {
        // The numbers are M0's measured pair for one thread.
        let mut n = ThreadNormaliser::pthread();
        assert_eq!(n.normalise(14_346_879), None, "unlearned id is not guessed");
        n.learn(14_346_879, ThreadId(259));
        assert_eq!(n.normalise(14_346_879), Some(ThreadId(259)));
        assert_eq!(n.normalise(14_346_881), None);
    }

    #[test]
    fn learning_is_a_no_op_for_a_canonical_backend() {
        let mut n = ThreadNormaliser::identity();
        n.learn(14_346_879, ThreadId(999));
        assert_eq!(n.normalise(259), Some(ThreadId(259)), "still the raw port");
    }
}

//! The selection every projection is taken through.
//!
//! A [`Window`] is the `<------ selected window ------>` of the interaction
//! sketch: a time range and a set of threads. Every projection in this crate —
//! [`calls`](crate::calls::calls), [`function_stats`](crate::capture::function_stats),
//! [`CallTree`](crate::calltree::CallTree), the Gecko exporter — takes one, so
//! "zoom in" and "select this thread" are one concept applied uniformly rather
//! than a parameter each projection invents for itself.
//!
//! It is a value. It ends up in the application model next to the
//! `Arc<Capture>` it selects from, so it is built from `rpds` and plain old
//! data, is cheap to clone, and compares structurally — a `Window` is small
//! enough that a real `PartialEq` is the right one, unlike a capture.

use rpds::HashTrieSetSync;

use crate::capture::Capture;
use crate::clock::Nanos;
use crate::event::Event;
use crate::thread::ThreadId;

/// A time range and thread selection over a capture.
///
/// `Window::all()` selects everything the user's program did; note that this
/// still excludes the profiler's own threads, which are opt-in rather than
/// default. See [`Window::include_agent_threads`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Window {
    /// Inclusive time range on the capture clock, or `None` for the whole
    /// capture. Inclusive at both ends because a capture's
    /// [`span`](Capture::span) is inclusive, and a window built from one must
    /// select every event in it.
    range: Option<(Nanos, Nanos)>,
    /// The threads to include, or `None` for all of them.
    ///
    /// A set and not a vector: this is tested once per event, and the answer is
    /// membership rather than order.
    threads: Option<HashTrieSetSync<ThreadId>>,
    /// Whether to include threads belonging to the instrumentation agent rather
    /// than to the program being profiled.
    ///
    /// Off by default, because the user asked to profile their program. On
    /// demand, because "the profiler's own overhead" is something a profiling
    /// workbench should be able to show you — which is why
    /// [`ThreadInfo::is_agent`](crate::capture::ThreadInfo::is_agent) flags
    /// those threads instead of dropping them at the source.
    include_agent_threads: bool,
}

impl Default for Window {
    fn default() -> Self {
        Window::all()
    }
}

impl Window {
    /// The whole capture, every thread of the profiled program.
    pub fn all() -> Window {
        Window {
            range: None,
            threads: None,
            include_agent_threads: false,
        }
    }

    /// Restrict to an inclusive time range.
    ///
    /// A backwards range selects nothing rather than silently correcting
    /// itself: a UI that computed one has a bug, and a window that quietly
    /// swapped its ends would hide it behind plausible output.
    pub fn between(mut self, from: Nanos, to: Nanos) -> Window {
        self.range = Some((from, to));
        self
    }

    /// Restrict to a set of threads.
    pub fn on_threads(mut self, threads: impl IntoIterator<Item = ThreadId>) -> Window {
        let mut set = HashTrieSetSync::new_sync();
        for id in threads {
            set.insert_mut(id);
        }
        self.threads = Some(set);
        self
    }

    /// Include the instrumentation agent's own threads.
    pub fn with_agent_threads(mut self) -> Window {
        self.include_agent_threads = true;
        self
    }

    pub fn range(&self) -> Option<(Nanos, Nanos)> {
        self.range
    }

    pub fn includes_agent_threads(&self) -> bool {
        self.include_agent_threads
    }

    /// Whether this window selects every thread rather than a named set. Agent
    /// threads are a separate question — see [`Window::includes_agent_threads`].
    pub fn is_all_threads(&self) -> bool {
        self.threads.is_none()
    }

    /// Whether the window admits this timestamp.
    pub fn contains_time(&self, at: Nanos) -> bool {
        match self.range {
            Some((from, to)) => at >= from && at <= to,
            None => true,
        }
    }

    /// Whether the window admits this thread, given what the capture knows
    /// about it.
    pub fn contains_thread(&self, thread: ThreadId, capture: &Capture) -> bool {
        if !self.include_agent_threads && capture.thread(thread).is_some_and(|info| info.is_agent) {
            return false;
        }
        match &self.threads {
            Some(set) => set.contains(&thread),
            None => true,
        }
    }

    /// Whether the window admits this event.
    pub fn contains(&self, event: &Event, capture: &Capture) -> bool {
        self.contains_time(event.timestamp) && self.contains_thread(event.thread, capture)
    }

    /// The events of `capture` this window selects, in arrival order.
    ///
    /// Arrival order is not timestamp order across threads; projections that
    /// need time order sort what they selected.
    pub fn events<'a>(&'a self, capture: &'a Capture) -> impl Iterator<Item = Event> + 'a {
        capture.events().filter(move |e| self.contains(e, capture))
    }

    /// The threads of `capture` this window selects.
    pub fn threads<'a>(&'a self, capture: &'a Capture) -> impl Iterator<Item = ThreadId> + 'a {
        capture
            .threads()
            .map(|info| info.id)
            .filter(move |&id| self.contains_thread(id, capture))
    }

    /// The window's effective time range against a capture: its own range, or
    /// the capture's span when it has none.
    pub fn resolved_range(&self, capture: &Capture) -> Option<(Nanos, Nanos)> {
        self.range.or_else(|| capture.span())
    }
}

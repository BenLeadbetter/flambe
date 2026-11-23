//! The services effects can reach. Never part of the model.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use flambe_acquisition as acquisition;

use crate::acquisition::Acquisition;

/// How a module's functions are read: from its file on disk in the binary, a
/// fixed list in tests.
///
/// A service rather than a session call because reading and demangling a
/// large binary's symbol table takes a while. The effect runs it on a blocking
/// thread, so it stalls neither the acquisition thread's polls nor a tokio
/// worker.
pub type FunctionSource =
    Arc<dyn Fn(&acquisition::Module) -> Result<acquisition::FunctionList, String> + Send + Sync>;

/// Which scan of the function list is the latest, so that one overtaken by a
/// newer filter can stop: its answer would only be dropped.
///
/// A scan's ticket is the reducer's count ([`Browser::scan`]), not the order
/// the scans happen to start in: effects start on any worker, in any order.
///
/// [`Browser::scan`]: crate::Browser::scan
///
/// ```
/// use flambe_app::deps::FilterScans;
///
/// let scans = FilterScans::default();
/// scans.begin(1);
/// assert!(scans.is_latest(1));
/// scans.begin(3);
/// assert!(!scans.is_latest(1), "overtaken");
/// scans.begin(2);
/// assert!(!scans.is_latest(2), "started late, and already overtaken");
/// assert!(scans.is_latest(3));
/// ```
#[derive(Debug, Clone, Default)]
pub struct FilterScans {
    latest: Arc<AtomicU64>,
}

impl FilterScans {
    /// Start the scan with this ticket, overtaking every earlier one.
    pub fn begin(&self, ticket: u64) {
        self.latest.fetch_max(ticket, Ordering::Relaxed);
    }

    pub fn is_latest(&self, ticket: u64) -> bool {
        self.latest.load(Ordering::Relaxed) == ticket
    }
}

/// uniflow's `Deps`: `Clone + Send + Sync`, and cheap to clone, because the
/// store hands a copy to every effect.
#[derive(Clone)]
pub struct Deps {
    pub acquisition: Acquisition,
    pub functions: FunctionSource,
    pub scans: FilterScans,
}

impl Deps {
    /// Acquisition as given, with functions read from disk.
    pub fn new(acquisition: Acquisition) -> Deps {
        Deps {
            acquisition,
            functions: Arc::new(|module| {
                acquisition::read_functions(module).map_err(|e| e.to_string())
            }),
            scans: FilterScans::default(),
        }
    }
}

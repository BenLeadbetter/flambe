//! The services effects can reach. Never part of the model.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use flambe_acquisition as acquisition;
use flambe_core as core;

use crate::acquisition::Acquisition;

/// How a module's functions are read: from its file on disk in the binary, a
/// fixed list in tests.
///
/// A service rather than a session call because reading and demangling a
/// large binary's symbol table takes a while. The effect runs it on a blocking
/// thread, so it stalls neither the acquisition thread's polls nor a tokio
/// worker.
pub type FunctionSource =
    Arc<dyn Fn(&acquisition::Module) -> Result<core::FunctionList, String> + Send + Sync>;

/// How text goes on the system clipboard: `pbcopy` in the binary, a
/// recorder in tests. It blocks, so the effect runs it on a blocking thread.
pub type Clipboard = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

/// Put `text` on the system clipboard with `pbcopy`.
pub fn pbcopy(text: &str) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    // NOTE: pbcopy takes the pasteboard's encoding from the locale, and
    // garbles anything not ASCII without a UTF-8 one.
    let mut child = Command::new("pbcopy")
        .env("LANG", "en_US.UTF-8")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("pbcopy did not start: {e}"))?;
    let written = child
        .stdin
        .take()
        .map_or(Ok(()), |mut stdin| stdin.write_all(text.as_bytes()));
    let status = child.wait().map_err(|e| format!("pbcopy failed: {e}"))?;
    written.map_err(|e| format!("pbcopy failed: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("pbcopy failed: {status}"))
    }
}

/// Which scan of the function list is the latest, so that one overtaken by a
/// newer filter can stop: its answer would only be dropped.
///
/// A scan's ticket is the reducer's count ([`Browser::scan`]), not the order
/// the scans happen to start in: effects start on any worker, in any order.
///
/// [`Browser::scan`]: flambe_core::browser::Browser::scan
///
/// ```
/// use flambe_app::deps::FilterScans;
///
/// let scans = FilterScans::default();
/// scans.begin(1);
/// assert!(scans.is_latest(1));
/// scans.begin(3);
/// assert!(!scans.is_latest(1), "overtaken");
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
    pub clipboard: Clipboard,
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
            clipboard: Arc::new(pbcopy),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scan_that_starts_late_is_already_overtaken() {
        let scans = FilterScans::default();
        scans.begin(1);
        scans.begin(3);
        scans.begin(2);
        assert!(!scans.is_latest(2));
        assert!(scans.is_latest(3));
    }
}

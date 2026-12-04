//! Where frida-core writes out its helper and agent, and clearing up after a
//! Flambé that did not get to (issue #40).
//!
//! frida-core writes `frida-helper` and `frida-agent.dylib`, ~47 MB together,
//! into a directory of their own under its cache directory, and removes it
//! only when the device manager is closed. A Flambé that is killed, or that
//! skips the close because a target stopped answering (`GAVE_UP`), used to
//! leave the directory behind for good.
//!
//! So Flambé names the directory itself, `flambe-<pid>`, rather than taking
//! frida-core's random `frida-<hex>` ([`claim`]). A directory whose process is
//! gone is then known to be stale: Flambé removes those when it starts
//! ([`sweep_in_background`]), and its own at exit when the close is skipped
//! ([`remove_own`]). Directories other Frida tools made are never touched.
//!
//! NOTE: `frida_temporary_directory_always_use` is exported by frida-core but
//! not declared in `frida-core.h`. frida-server uses it for its `--directory`
//! option. In frida-core 17.9.5 (`src/system.vala`) a directory with a fixed
//! name is still frida-core's own, so it is still removed on close, and any
//! files left in it are unlinked when it is made again. The darwin host makes
//! one per local host session, and Flambé has one device manager per process,
//! so one per process. Check that again when upgrading Frida.

use std::ffi::{CString, OsStr, c_char};
use std::path::{Path, PathBuf};

use tracing::{debug, info, warn};

use crate::backends::frida::process_exists;

/// What a directory Flambé named starts with; the pid of its process follows.
const PREFIX: &str = "flambe-";

unsafe extern "C" {
    fn frida_temporary_directory_always_use(name: *const c_char);
}

/// Have frida-core write this process's helper and agent into `flambe-<pid>`.
///
/// Must run before the device manager is obtained: frida-core names the
/// directory when it opens the local device.
pub(super) fn claim() {
    let name = CString::new(name_for(std::process::id())).expect("a pid has no NUL");
    // SAFETY: frida-core copies the name (`g_strdup`) into a static, and does
    // nothing else, so `name` may go once this returns.
    unsafe { frida_temporary_directory_always_use(name.as_ptr()) };
}

/// Remove this process's directory, without frida-core.
///
/// For when the device manager is not closed at exit (`GAVE_UP`). An orphaned
/// helper may still be running from the directory, which is harmless: a file
/// that a process has mapped outlives its name.
///
/// NOTE: no logging. This runs from `atexit`, after the log's writer thread
/// may have gone.
pub(super) fn remove_own() {
    if let Some(root) = root() {
        let _ = std::fs::remove_dir_all(root.join(name_for(std::process::id())));
    }
}

/// Remove, on a thread of its own, the directories of Flambés that ended
/// without removing theirs.
pub(super) fn sweep_in_background() {
    let Some(root) = root() else {
        debug!("no cache directory for frida, so nothing to sweep");
        return;
    };
    let spawned = std::thread::Builder::new()
        .name("frida-sweep".into())
        .spawn(move || report(&root, sweep(&root, process_exists)));
    if let Err(e) = spawned {
        warn!("could not start sweeping stale frida directories: {e}");
    }
}

/// What a sweep removed.
#[derive(Debug, Default, PartialEq, Eq)]
struct Swept {
    dirs: usize,
    bytes: u64,
}

/// Remove each `flambe-<pid>` directory in `root` whose process is gone.
///
/// A pid that has since been reused keeps its directory until that process
/// has gone too: a stale directory kept is only space, and one removed from
/// under a live Flambé would break its next attach.
fn sweep(root: &Path, exists: impl Fn(u32) -> bool) -> std::io::Result<Swept> {
    let mut swept = Swept::default();
    for entry in std::fs::read_dir(root)?.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let Some(pid) = pid_of(&entry.file_name()) else {
            continue;
        };
        if exists(pid) {
            continue;
        }
        let path = entry.path();
        let bytes = size_of(&path);
        match std::fs::remove_dir_all(&path) {
            Ok(()) => {
                swept.dirs += 1;
                swept.bytes += bytes;
            }
            Err(e) => warn!(
                path = %path.display(),
                "could not remove a stale frida directory: {e}"
            ),
        }
    }
    Ok(swept)
}

/// Log what a sweep of `root` did.
fn report(root: &Path, swept: std::io::Result<Swept>) {
    match swept {
        Ok(Swept { dirs: 0, .. }) => debug!(root = %root.display(), "no stale frida directories"),
        Ok(Swept { dirs, bytes }) => info!(
            root = %root.display(),
            dirs,
            mib = bytes / (1 << 20),
            "removed stale frida directories"
        ),
        // NOTE: frida-core makes the root on its first attach.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            debug!(root = %root.display(), "no frida directories yet");
        }
        Err(e) => warn!(
            root = %root.display(),
            "could not look for stale frida directories: {e}"
        ),
    }
}

/// The directory frida-core makes its own in, as its `get_system_tmp` finds
/// it on macOS: `frida` in glib's user cache directory, or root's home for
/// root.
fn root() -> Option<PathBuf> {
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        return Some(PathBuf::from("/private/var/root"));
    }
    Some(user_cache_dir()?.join("frida"))
}

/// glib's `g_get_user_cache_dir`: `$XDG_CACHE_HOME` if set, else `~/.cache`.
fn user_cache_dir() -> Option<PathBuf> {
    match std::env::var_os("XDG_CACHE_HOME") {
        Some(dir) if !dir.is_empty() => Some(dir.into()),
        _ => Some(PathBuf::from(std::env::var_os("HOME")?).join(".cache")),
    }
}

/// The name of the directory for the Flambé with this pid.
fn name_for(pid: u32) -> String {
    format!("{PREFIX}{pid}")
}

/// The pid in a directory name Flambé gave, or `None` for any other name.
fn pid_of(name: &OsStr) -> Option<u32> {
    let pid: u32 = name.to_str()?.strip_prefix(PREFIX)?.parse().ok()?;
    // NOTE: only the exact form `name_for` writes, so `flambe-+1` or
    // `flambe-01` is someone else's.
    (name_for(pid).as_str() == name).then_some(pid)
}

/// The bytes in the files directly in `dir`, which is all frida-core puts
/// there.
fn size_of(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|entry| entry.metadata().ok())
        .map(|metadata| metadata.len())
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh, empty directory for one test, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(test: &str) -> Scratch {
            let path = std::env::temp_dir()
                .join(format!("flambe-cache-test-{}-{test}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Scratch(path)
        }

        /// Make directory `name` with a file of `bytes` bytes in it.
        fn dir(&self, name: &str, bytes: usize) {
            let dir = self.0.join(name);
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("frida-helper"), vec![0; bytes]).unwrap();
        }

        fn has(&self, name: &str) -> bool {
            self.0.join(name).exists()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_directory_name_gives_the_pid_only_in_the_form_flambe_writes() {
        assert_eq!(pid_of(OsStr::new("flambe-123")), Some(123));
        assert_eq!(pid_of(OsStr::new(&name_for(7))), Some(7));
        assert_eq!(pid_of(OsStr::new("flambe-")), None);
        assert_eq!(pid_of(OsStr::new("flambe-+1")), None);
        assert_eq!(pid_of(OsStr::new("flambe-01")), None);
        assert_eq!(pid_of(OsStr::new("flambe-1x")), None);
        assert_eq!(pid_of(OsStr::new("frida-0b9dd638f8be3e6a")), None);
    }

    #[test]
    fn a_sweep_removes_the_directories_of_processes_that_are_gone() {
        let scratch = Scratch::new("gone");
        scratch.dir("flambe-1", 10);
        scratch.dir("flambe-2", 20);
        scratch.dir("flambe-3", 30);

        let swept = sweep(&scratch.0, |pid| pid == 2).unwrap();

        assert_eq!(swept, Swept { dirs: 2, bytes: 40 });
        assert!(!scratch.has("flambe-1"));
        assert!(scratch.has("flambe-2"));
        assert!(!scratch.has("flambe-3"));
    }

    #[test]
    fn a_sweep_leaves_what_flambe_did_not_name() {
        let scratch = Scratch::new("others");
        scratch.dir("frida-0b9dd638f8be3e6addaa4065c4c6a92f", 10);
        scratch.dir("flambe-01", 10);
        std::fs::write(scratch.0.join("flambe-4"), b"a file").unwrap();

        let swept = sweep(&scratch.0, |_| false).unwrap();

        assert_eq!(swept, Swept::default());
        assert!(scratch.has("frida-0b9dd638f8be3e6addaa4065c4c6a92f"));
        assert!(scratch.has("flambe-01"));
        assert!(scratch.has("flambe-4"));
    }

    #[test]
    fn a_sweep_of_a_root_that_is_not_there_says_so() {
        let scratch = Scratch::new("missing");
        let missing = scratch.0.join("frida");

        let swept = sweep(&missing, |_| false);

        assert_eq!(
            swept.map_err(|e| e.kind()),
            Err(std::io::ErrorKind::NotFound)
        );
    }
}

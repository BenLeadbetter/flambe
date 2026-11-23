//! Finding running processes by name, so a user can say `mixxx` rather than look
//! up its pid.
//!
//! Matching is exact, never partial. A wrong guess here means instrumenting the
//! wrong process.

use std::ffi::{CStr, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// A running process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    /// Its executable, when the system will say. It can refuse for a process
    /// that has exited since it was listed, or for a protected one.
    pub path: Option<PathBuf>,
}

/// Every running process named `name`, in pid order.
///
/// A process's name is its executable's file name, so `mixxx` matches
/// `/Applications/Mixxx.app/Contents/MacOS/mixxx`. When the executable's path
/// cannot be read, the kernel's short name for the process is used instead.
/// The match is exact and case-sensitive.
///
/// ```
/// use flambe_acquisition::process::processes_named;
///
/// let exe = std::env::current_exe()?;
/// let name = exe.file_name().unwrap().to_str().unwrap();
/// let found = processes_named(name);
/// assert!(found.iter().any(|p| p.pid == std::process::id()), "{found:?}");
///
/// assert_eq!(processes_named("no-process-is-called-this"), []);
/// # Ok::<(), std::io::Error>(())
/// ```
pub fn processes_named(name: &str) -> Vec<Process> {
    let mut found: Vec<Process> = all_pids()
        .into_iter()
        .filter_map(|pid| named(pid, name))
        .collect();
    found.sort_unstable_by_key(|process| process.pid);
    found
}

/// The process `pid`, if it is named `name`.
fn named(pid: libc::pid_t, name: &str) -> Option<Process> {
    let path = executable(pid);
    let matches = match &path {
        Some(path) => path.file_name() == Some(OsStr::new(name)),
        None => short_name(pid).as_deref() == Some(name.as_bytes()),
    };
    let pid = u32::try_from(pid).ok()?;
    matches.then_some(Process { pid, path })
}

/// The pids of every running process. Some may have exited by the time they
/// are looked at.
fn all_pids() -> Vec<libc::pid_t> {
    // NOTE: processes can start between asking how many there are and listing
    // them, so leave room for some, and list again if the room ran out.
    let mut room = pid_count() + 64;
    loop {
        let mut pids = vec![0; room];
        let bytes = i32::try_from(size_of_val(pids.as_slice())).unwrap_or(i32::MAX);
        // SAFETY: `pids` is valid for writes of `bytes` bytes, which is its
        // whole length, so the call cannot write past its end.
        let listed = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
        let Ok(listed) = usize::try_from(listed) else {
            tracing::warn!(
                "listing processes failed: {}",
                std::io::Error::last_os_error()
            );
            return Vec::new();
        };
        if listed < room {
            pids.truncate(listed);
            return pids;
        }
        room *= 2;
    }
}

/// How many processes are running, roughly.
fn pid_count() -> usize {
    // SAFETY: with a null buffer the call writes nothing and returns the count.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    usize::try_from(count).unwrap_or(0)
}

/// The path of `pid`'s executable.
fn executable(pid: libc::pid_t) -> Option<PathBuf> {
    let mut buffer = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `buffer` is valid for writes of its whole length, which is the
    // size passed.
    let len = unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    let len = usize::try_from(len).ok().filter(|&len| len > 0)?;
    Some(Path::new(OsStr::from_bytes(&buffer[..len])).to_path_buf())
}

/// The kernel's short name for `pid`, at most 32 bytes.
fn short_name(pid: libc::pid_t) -> Option<Box<[u8]>> {
    let mut buffer = [0u8; 2 * libc::MAXCOMLEN + 1];
    // SAFETY: `buffer` is valid for writes of its whole length, which is the
    // size passed. It is zeroed, and one byte longer than any name, so it
    // stays NUL-terminated.
    let len = unsafe { libc::proc_name(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    if len <= 0 {
        return None;
    }
    let name = CStr::from_bytes_until_nul(&buffer).ok()?;
    Some(name.to_bytes().into())
}

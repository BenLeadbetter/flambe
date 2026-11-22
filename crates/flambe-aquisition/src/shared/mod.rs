//! Memory shared with the target, so events reach the host without an RPC.
//!
//! The agent's rings used to live in memory only the target could see, and every
//! event crossed Frida's RPC boundary as a JSON number. That capped the whole
//! product at ~230k events/s (docs/design.md §9 Q12). Here the host creates a named
//! region, the agent maps the same region and writes its rings into it, and the
//! host reads them where they lie.
//!
//! Two layers, and only the first is per platform:
//!
//! * [`SharedRegion`] creates, maps and names a region of memory. On Unix that
//!   is POSIX shared memory (`shm_open`, `mmap`), which macOS and Linux both
//!   have. Windows has the same shape under other names: a named file mapping,
//!   `CreateFileMappingW(INVALID_HANDLE_VALUE, …, "Local\\flambe-…")` to create
//!   it, `OpenFileMappingW` in the agent to open it, `MapViewOfFile` on both
//!   sides, and nothing to unlink, because a section disappears with its last
//!   handle. That module is not written; elsewhere [`SharedRegion::create`]
//!   reports [`std::io::ErrorKind::Unsupported`], and the backend falls back to
//!   the RPC drain.
//! * [`ring`] is the layout inside a region and the protocol for reading it,
//!   and is the same everywhere.
//!
//! This is a module per platform rather than a trait, as `std::sys` does
//! it: each platform has exactly one way to share memory, so there is nothing
//! to choose between at run time.

pub mod ring;

#[cfg(unix)]
mod posix;
#[cfg(unix)]
use posix as platform;

#[cfg(not(unix))]
mod unsupported;
#[cfg(not(unix))]
use unsupported as platform;

use std::io;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, Ordering};

/// A region of memory that another process can map by name.
///
/// Unmapped when dropped. The name is removed by [`SharedRegion::unlink`], or
/// on drop if nothing did so before: once both processes have mapped a region
/// it needs no name, and removing it early means a crash leaves nothing behind.
#[derive(Debug)]
pub struct SharedRegion {
    name: String,
    base: NonNull<u8>,
    len: usize,
    linked: bool,
}

// SAFETY: the region is plain memory; what is read from it, and how, is the
// business of `ring`, which reads it only through atomics and volatile loads.
unsafe impl Send for SharedRegion {}
// SAFETY: as above. `SharedRegion` itself has no interior mutability.
unsafe impl Sync for SharedRegion {}

impl SharedRegion {
    /// Create a region of `len` bytes, zeroed, under a fresh name.
    pub fn create(len: usize) -> io::Result<SharedRegion> {
        let name = fresh_name();
        let base = platform::create(&name, len)?;
        Ok(SharedRegion {
            name,
            base,
            len,
            linked: true,
        })
    }

    /// Map a region another [`SharedRegion`] created, by its name.
    ///
    /// The agent does this inside the target; the host only needs it in tests,
    /// to stand in for the other process.
    #[cfg(test)]
    pub fn open(name: &str, len: usize) -> io::Result<SharedRegion> {
        let base = platform::open(name, len)?;
        Ok(SharedRegion {
            name: name.to_string(),
            base,
            len,
            // The creator owns the name, so this mapping never removes it.
            linked: false,
        })
    }

    /// The name another process opens the region by.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn as_ptr(&self) -> *mut u8 {
        self.base.as_ptr()
    }

    pub fn len(&self) -> usize {
        self.len
    }

    /// Remove the name. Every existing mapping stays valid; no new one can be
    /// made.
    pub fn unlink(&mut self) -> io::Result<()> {
        if !self.linked {
            return Ok(());
        }
        self.linked = false;
        platform::unlink(&self.name)
    }
}

impl Drop for SharedRegion {
    fn drop(&mut self) {
        if self.linked {
            let _ = platform::unlink(&self.name);
        }
        platform::unmap(self.base, self.len);
    }
}

/// `/flambe-<pid>-<n>`: unique within this process, and between processes.
///
/// NOTE: macOS limits a POSIX shared-memory name to 31 characters
/// (`PSHMNAMLEN`). A pid and a counter both fit in ten digits, so this is at
/// most 29.
fn fresh_name() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("/flambe-{}-{n}", std::process::id())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_second_mapping_sees_what_the_first_writes() {
        let created = SharedRegion::create(4096).unwrap();
        let opened = SharedRegion::open(created.name(), 4096).unwrap();
        // SAFETY: both mappings are 4096 bytes long and live to the end of the test.
        unsafe {
            created.as_ptr().add(100).write_volatile(42);
            assert_eq!(opened.as_ptr().add(100).read_volatile(), 42);
        }
    }

    #[test]
    fn a_new_region_is_zeroed() {
        let region = SharedRegion::create(65536).unwrap();
        // SAFETY: the mapping is `len` bytes long.
        let bytes = unsafe { std::slice::from_raw_parts(region.as_ptr(), region.len()) };
        for (offset, &byte) in bytes.iter().enumerate() {
            assert_eq!(byte, 0, "byte {offset}");
        }
    }

    #[test]
    fn once_unlinked_a_region_cannot_be_opened_but_still_works() {
        let mut created = SharedRegion::create(4096).unwrap();
        let opened = SharedRegion::open(created.name(), 4096).unwrap();
        created.unlink().unwrap();

        assert!(SharedRegion::open(created.name(), 4096).is_err());
        // SAFETY: both mappings are 4096 bytes long and live to the end of the test.
        unsafe {
            opened.as_ptr().write_volatile(7);
            assert_eq!(created.as_ptr().read_volatile(), 7);
        }
    }

    #[test]
    fn dropping_the_creator_removes_the_name() {
        let name = {
            let created = SharedRegion::create(4096).unwrap();
            created.name().to_string()
        };
        assert!(SharedRegion::open(&name, 4096).is_err());
    }

    #[test]
    fn names_fit_the_macos_limit() {
        assert!(fresh_name().len() <= 31);
        assert!(format!("/flambe-{}-{}", u32::MAX, u32::MAX).len() <= 31);
    }
}

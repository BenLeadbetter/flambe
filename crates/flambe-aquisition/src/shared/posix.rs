//! POSIX shared memory: macOS and Linux.

use std::ffi::CString;
use std::io;
use std::ptr::NonNull;

fn c_name(name: &str) -> io::Result<CString> {
    CString::new(name).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in name"))
}

/// Create the name exclusively, size it and map it. A new object reads as zero.
pub(super) fn create(name: &str, len: usize) -> io::Result<NonNull<u8>> {
    let c = c_name(name)?;
    // SAFETY: `c` is a valid C string. `O_EXCL` means we never adopt somebody
    // else's object; 0600 means only our user can open it.
    let fd = unsafe {
        libc::shm_open(
            c.as_ptr(),
            libc::O_CREAT | libc::O_EXCL | libc::O_RDWR,
            0o600 as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mapped = size(fd, len).and_then(|()| map(fd, len));
    // SAFETY: `fd` is ours; the mapping, if any, does not need it open.
    unsafe { libc::close(fd) };
    if mapped.is_err() {
        // SAFETY: as in `create`; the object is ours and nobody has it open.
        unsafe { libc::shm_unlink(c.as_ptr()) };
    }
    mapped
}

/// Map an existing object by name.
#[cfg(test)]
pub(super) fn open(name: &str, len: usize) -> io::Result<NonNull<u8>> {
    let c = c_name(name)?;
    // SAFETY: `c` is a valid C string. Without `O_CREAT` the mode is unused.
    let fd = unsafe { libc::shm_open(c.as_ptr(), libc::O_RDWR, 0 as libc::c_uint) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mapped = map(fd, len);
    // SAFETY: `fd` is ours; the mapping does not need it open.
    unsafe { libc::close(fd) };
    mapped
}

pub(super) fn unlink(name: &str) -> io::Result<()> {
    let c = c_name(name)?;
    // SAFETY: `c` is a valid C string.
    if unsafe { libc::shm_unlink(c.as_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn unmap(base: NonNull<u8>, len: usize) {
    // SAFETY: `base` and `len` are exactly what `map` returned and was asked
    // for, and the owning `SharedRegion` is being dropped.
    unsafe { libc::munmap(base.as_ptr().cast(), len) };
}

fn size(fd: libc::c_int, len: usize) -> io::Result<()> {
    let len = libc::off_t::try_from(len)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "region too large"))?;
    // NOTE: macOS allows this exactly once per object, which is why `open`
    // never sizes.
    // SAFETY: `fd` is an open shared-memory object.
    if unsafe { libc::ftruncate(fd, len) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn map(fd: libc::c_int, len: usize) -> io::Result<NonNull<u8>> {
    // SAFETY: a fresh shared mapping of an open object; nothing else is at the
    // address the kernel chooses.
    let base = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            fd,
            0,
        )
    };
    if base == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    NonNull::new(base.cast()).ok_or_else(|| io::Error::other("mmap returned null"))
}

//! Platforms with no shared-memory implementation yet. The module docs in
//! `shared/mod.rs` say what Windows's would be.

use std::io;
use std::ptr::NonNull;

fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "shared memory is not implemented on this platform",
    )
}

pub(super) fn create(_name: &str, _len: usize) -> io::Result<NonNull<u8>> {
    Err(unsupported())
}

#[cfg(test)]
pub(super) fn open(_name: &str, _len: usize) -> io::Result<NonNull<u8>> {
    Err(unsupported())
}

pub(super) fn unlink(_name: &str) -> io::Result<()> {
    Err(unsupported())
}

pub(super) fn unmap(_base: NonNull<u8>, _len: usize) {}

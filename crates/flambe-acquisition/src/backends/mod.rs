//! Backend implementations.
//!
//! These are private to the crate on purpose: nothing above `flambe-acquisition`
//! may know whether an event came from Frida, DTrace or the sampler. Only
//! [`crate::backend::Backend`] and the capture model are public.

#[cfg(target_os = "macos")]
pub(crate) mod frida;

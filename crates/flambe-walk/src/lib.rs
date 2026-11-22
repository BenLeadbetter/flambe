//! The probe's stack walk, in C and as machine code for the host to copy into
//! the target.
//!
//! Flambé's probe is C, compiled by Frida's tcc inside the target, and tcc does
//! not optimise: its walk of the frame-pointer chain costs ~4x what an
//! optimising compiler's would (issue #35). So the walk is written twice here:
//! in C ([`C_SOURCE`], `walk.c`), which the host puts ahead of the rest of the
//! probe, and in assembly (`arm64.s`), which rustc assembles into the host's
//! own text like any other code. The host reads those bytes back ([`code`])
//! and sends them to the agent, which copies them into an executable page in
//! the target and checks them against the C walk before using them.
//!
//! NOTE: that copy is why the assembly must be position-independent, and is
//! the one unusual thing about this crate. Code pages are readable, and a walk
//! that branches only within itself and touches no data runs wherever it lands.
//!
//! Both walks are also linked into the host: the assembled one is callable
//! here ([`walk`]), and the build script compiles `walk.c` natively. So the
//! tests hold the one to the other, bit for bit, without a target or Frida.
//!
//! Another architecture is one more assembly file behind `cfg(target_arch)`.
//! Where there is none, [`code`] is `None` and the probe uses the C walk.

/// The probe's C walk, `flambe_walk_c()`, which tcc compiles in the target as
/// part of the probe. It defines `PC_MASK` and `MIX` for the rest of the probe
/// too.
pub const C_SOURCE: &str = include_str!("walk.c");

#[cfg(target_arch = "aarch64")]
mod arm64 {
    use std::arch::global_asm;

    unsafe extern "C" {
        /// The walk, defined in `arm64.s`.
        pub fn flambe_walk_arm64(
            lr: usize,
            fp: usize,
            sp: usize,
            top: usize,
            stop_fp: usize,
            frames: *mut usize,
            hash: *mut u64,
            max_frames: usize,
        ) -> u32;

        /// The walk's length in bytes, defined in `arm64.s`.
        pub static flambe_walk_arm64_len: u64;
    }

    // NOTE: the symbols are `sym` operands so that rustc spells them for the
    // platform (with a leading underscore on Mach-O).
    global_asm!(
        include_str!("arm64.s"),
        walk = sym flambe_walk_arm64,
        len = sym flambe_walk_arm64_len,
    );
}

#[cfg(test)]
mod tests;

/// The walk's machine code, and the architecture it is for.
#[derive(Clone, Copy, Debug)]
pub struct Code {
    /// Frida's name for the architecture (`Process.arch`), such as `"arm64"`.
    pub arch: &'static str,
    pub bytes: &'static [u8],
}

/// The walk's machine code for the architecture the host was built for, or
/// `None` if there is no walk for it.
pub fn code() -> Option<Code> {
    #[cfg(target_arch = "aarch64")]
    {
        use arm64::{flambe_walk_arm64, flambe_walk_arm64_len};
        let start = flambe_walk_arm64 as *const u8;
        // SAFETY: `arm64.s` defines the length as the distance from the walk's
        // first instruction to the end of its last, all in the host's text,
        // which is mapped readable for as long as the process runs.
        let bytes = unsafe {
            let len = usize::try_from(flambe_walk_arm64_len).expect("A walk shorter than memory");
            std::slice::from_raw_parts(start, len)
        };
        Some(Code {
            arch: "arm64",
            bytes,
        })
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        None
    }
}

/// Walk the frame-pointer chain from `fp` outwards, as the probe does, into
/// `frames`, and hash what it finds into `hash`. Returns how many frames.
///
/// `frames[0]` is `lr`, and each further frame is the return address in one
/// frame record, a `{saved fp, return address}` pair. Return addresses are
/// masked to 47 bits, dropping any pointer signature. A record is only read if
/// it is 8-byte aligned, at or above `sp` and above the one before, and ends
/// at or below `top`. The walk also ends:
///
/// * at a record whose saved fp is `stop_fp`, unless `stop_fp` is 0;
/// * at a record whose return address is 0, the thread's outermost;
/// * when `frames` is full.
///
/// # Safety
///
/// Every 16 bytes from `sp` to `top` that the chain could reach must be
/// readable, as a thread's stack is.
///
/// # Panics
///
/// If `frames` is empty.
#[cfg(target_arch = "aarch64")]
pub unsafe fn walk(
    lr: usize,
    fp: usize,
    sp: usize,
    top: usize,
    stop_fp: usize,
    frames: &mut [usize],
    hash: &mut u64,
) -> usize {
    assert!(!frames.is_empty(), "The walk always writes lr");
    // SAFETY: frames holds max_frames slots, and the caller vouches for the
    // stack.
    let n = unsafe {
        arm64::flambe_walk_arm64(
            lr,
            fp,
            sp,
            top,
            stop_fp,
            frames.as_mut_ptr(),
            hash,
            frames.len(),
        )
    };
    n as usize
}

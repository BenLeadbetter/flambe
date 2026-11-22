//! The assembled walk against a Rust port of the probe's C walk, on frame
//! chains laid out in memory like a stack.

use super::*;

/// A return address with signature bits above the address, which the walk
/// must mask off.
const LR: usize = 0xa5a5_0000_0000_1000;
const PC_MASK: usize = 0x0000_7fff_ffff_ffff;
const SEED: u64 = 0x0123_4567_89ab_cdef;
const MAX_FRAMES: usize = 16;

/// flambe_walk_c() in flambe-aquisition's probe.c, line for line.
///
/// # Safety
///
/// As [`walk`].
unsafe fn reference(args: &Args, frames: &mut [usize], hash: &mut u64) -> usize {
    let mix = |h: &mut u64, v: usize| {
        *h ^= v as u64;
        *h = h.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        *h ^= *h >> 29;
    };
    let mut h = *hash;
    let mut floor = args.sp;
    let mut f = args.fp;
    let mut n = 1;

    frames[0] = args.lr & PC_MASK;
    mix(&mut h, frames[0]);

    while f & 7 == 0 && f >= floor && f <= args.top.wrapping_sub(16) && n != frames.len() {
        let record = f as *const usize;
        // SAFETY: the record lies between sp and top, which the caller vouches
        // for.
        let (next, ret) = unsafe { (*record, *record.add(1)) };
        if args.stop != 0 && next == args.stop {
            break;
        }
        if ret == 0 {
            break;
        }
        frames[n] = ret & PC_MASK;
        mix(&mut h, frames[n]);
        n += 1;
        floor = f + 16;
        f = next;
    }

    *hash = h;
    n
}

/// A walk's arguments, but for frames and the hash.
#[derive(Clone, Copy, Debug)]
struct Args {
    lr: usize,
    fp: usize,
    sp: usize,
    top: usize,
    stop: usize,
}

/// Frame records laid out like a stack: record i at 16 i bytes, its saved fp
/// the next record's address and its return address `LR + 4 (i + 1)`. The
/// last record is the thread's outermost, returning to 0.
struct Stack {
    words: Box<[usize]>,
}

impl Stack {
    fn new(records: usize) -> Self {
        let mut stack = Stack {
            words: vec![0; 2 * records].into_boxed_slice(),
        };
        for i in 0..records {
            stack.set_fp(i, stack.record(i + 1));
            stack.set_ret(i, LR + 4 * (i + 1));
        }
        stack.set_ret(records - 1, 0);
        stack
    }

    /// The address of record `i`; `i` may be one past the last.
    fn record(&self, i: usize) -> usize {
        self.words.as_ptr() as usize + 16 * i
    }

    fn records(&self) -> usize {
        self.words.len() / 2
    }

    fn set_fp(&mut self, i: usize, fp: usize) {
        self.words[2 * i] = fp;
    }

    fn set_ret(&mut self, i: usize, ret: usize) {
        self.words[2 * i + 1] = ret;
    }

    /// A walk of the whole stack: from record 0, with no stop.
    fn whole(&self) -> Args {
        Args {
            lr: LR,
            fp: self.record(0),
            sp: self.record(0),
            top: self.record(self.records()),
            stop: 0,
        }
    }
}

/// What a walk found: the frame count, the frames and the hash.
#[derive(Debug, PartialEq)]
struct Found {
    n: usize,
    frames: Box<[usize]>,
    hash: u64,
}

/// Run `walk_fn` on `args` with room for `max_frames`.
fn found(
    args: &Args,
    max_frames: usize,
    walk_fn: impl Fn(&Args, &mut [usize], &mut u64) -> usize,
) -> Found {
    let mut frames = vec![0; max_frames].into_boxed_slice();
    let mut hash = SEED;
    let n = walk_fn(args, &mut frames, &mut hash);
    Found {
        n,
        frames: frames[..n].into(),
        hash,
    }
}

/// The assembled walk's findings on `args`, after checking it agrees with the
/// reference's. `stack` holds the memory `args` points into.
fn assembled(_stack: &Stack, args: &Args, max_frames: usize) -> Found {
    // SAFETY: args point into _stack, which is alive, and sp and top bound it.
    let wanted = found(args, max_frames, |a, frames, hash| unsafe {
        reference(a, frames, hash)
    });
    // SAFETY: as above.
    let got = found(args, max_frames, |a, frames, hash| unsafe {
        walk(a.lr, a.fp, a.sp, a.top, a.stop, frames, hash)
    });
    assert_eq!(
        got, wanted,
        "The assembled walk and the C walk's port on {args:x?}"
    );
    got
}

/// The frames a whole-stack walk finds from records 0 to `last`: lr, then each
/// record's return address.
fn frames_to(last: usize) -> Box<[usize]> {
    std::iter::once(LR & PC_MASK)
        .chain((0..=last).map(|i| (LR + 4 * (i + 1)) & PC_MASK))
        .collect()
}

#[test]
fn a_deep_stack_is_walked_to_max_frames_and_no_further() {
    let stack = Stack::new(MAX_FRAMES + 8);
    let got = assembled(&stack, &stack.whole(), MAX_FRAMES);
    assert_eq!(got.frames, frames_to(MAX_FRAMES - 2));
}

#[test]
fn the_outermost_frame_ends_the_walk() {
    let mut stack = Stack::new(MAX_FRAMES + 8);
    stack.set_ret(5, 0);
    let got = assembled(&stack, &stack.whole(), MAX_FRAMES);
    assert_eq!(got.frames, frames_to(4));
}

#[test]
fn the_enclosing_instrumented_call_ends_the_walk() {
    let stack = Stack::new(MAX_FRAMES + 8);
    let args = Args {
        stop: stack.record(4),
        ..stack.whole()
    };
    let got = assembled(&stack, &args, MAX_FRAMES);
    assert_eq!(got.frames, frames_to(2));
}

#[test]
fn a_null_fp_is_no_stop_without_a_stop_fp() {
    let mut stack = Stack::new(MAX_FRAMES + 8);
    stack.set_fp(3, 0);
    let got = assembled(&stack, &stack.whole(), MAX_FRAMES);
    assert_eq!(got.frames, frames_to(3));
}

#[test]
fn a_misaligned_fp_ends_the_walk() {
    let mut stack = Stack::new(MAX_FRAMES + 8);
    stack.set_fp(3, stack.record(4) + 4);
    let got = assembled(&stack, &stack.whole(), MAX_FRAMES);
    assert_eq!(got.frames, frames_to(3));
}

#[test]
fn a_chain_that_runs_downwards_ends_the_walk() {
    let mut stack = Stack::new(MAX_FRAMES + 8);
    stack.set_fp(3, stack.record(1));
    let got = assembled(&stack, &stack.whole(), MAX_FRAMES);
    assert_eq!(got.frames, frames_to(3));
}

#[test]
fn a_record_past_the_top_is_not_read() {
    let stack = Stack::new(MAX_FRAMES + 8);
    let args = Args {
        top: stack.record(6) + 8,
        ..stack.whole()
    };
    // Record 5 ends at record 6, inside top; record 6 would end past it.
    let got = assembled(&stack, &args, MAX_FRAMES);
    assert_eq!(got.frames, frames_to(5));
}

#[test]
fn a_record_below_sp_is_not_read() {
    let stack = Stack::new(MAX_FRAMES + 8);
    let args = Args {
        sp: stack.record(1),
        ..stack.whole()
    };
    let got = assembled(&stack, &args, MAX_FRAMES);
    assert_eq!(got.frames, frames_to(0)[..1].into());
}

#[test]
fn no_records_is_lr_alone() {
    let stack = Stack::new(MAX_FRAMES + 8);
    let args = Args {
        fp: 0,
        ..stack.whole()
    };
    let got = assembled(&stack, &args, MAX_FRAMES);
    assert_eq!(got.frames, frames_to(0)[..1].into());
}

#[test]
fn an_fp_that_would_wrap_past_the_top_is_not_read() {
    let mut stack = Stack::new(MAX_FRAMES + 8);
    stack.set_fp(3, usize::MAX & !7);
    let got = assembled(&stack, &stack.whole(), MAX_FRAMES);
    assert_eq!(got.frames, frames_to(3));
}

#[test]
fn one_frame_is_lr_alone() {
    let stack = Stack::new(MAX_FRAMES + 8);
    let got = assembled(&stack, &stack.whole(), 1);
    assert_eq!(got.frames, frames_to(0)[..1].into());
}

/// A small linear congruential generator: random enough for chains, and the
/// same every run.
struct Lcg(u64);

impl Lcg {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) as usize % n
    }
}

/// A saved fp that breaks the chain in one of the ways a real one might.
fn broken_fp(stack: &Stack, rng: &mut Lcg) -> usize {
    let i = rng.below(stack.records() + 1);
    match rng.below(5) {
        0 => 0,
        1 => stack.record(i) + 4 * (1 + rng.below(3)),
        2 => usize::MAX & !7,
        3 => stack.record(i).wrapping_sub(16 * stack.records()),
        _ => stack.record(i),
    }
}

/// A random stack, broken in a few random places, and a walk of it with
/// random bounds that stay inside it.
fn random_walk(rng: &mut Lcg) -> (Stack, Args) {
    let mut stack = Stack::new(1 + rng.below(40));
    for _ in 0..rng.below(4) {
        let i = rng.below(stack.records());
        if rng.below(2) == 0 {
            let fp = broken_fp(&stack, rng);
            stack.set_fp(i, fp);
        } else {
            stack.set_ret(i, 0);
        }
    }
    let records = stack.records();
    let sp = rng.below(records);
    let args = Args {
        lr: LR + rng.below(1 << 20),
        fp: stack.record(rng.below(records)),
        sp: stack.record(sp),
        top: stack.record(sp + rng.below(records - sp + 1)) + 8 * rng.below(2),
        stop: if rng.below(2) == 0 {
            0
        } else {
            stack.record(rng.below(records + 1))
        },
    };
    (stack, args)
}

#[test]
fn the_assembled_walk_matches_the_c_walk_on_random_chains() {
    let mut rng = Lcg(SEED);
    for _ in 0..20_000 {
        let (stack, mut args) = random_walk(&mut rng);
        // NOTE: top may only be past the stack's end by the 8 bytes no record
        // can use, so every record the walk may read is in it.
        args.top = args.top.min(stack.record(stack.records()));
        assembled(&stack, &args, 1 + rng.below(40));
    }
}

#[test]
fn the_code_is_whole_instructions() {
    let code = code().expect("A walk for aarch64");
    assert_eq!(code.arch, "arm64");
    assert!(!code.bytes.is_empty(), "No bytes");
    assert_eq!(code.bytes.len() % 4, 0, "{} bytes", code.bytes.len());
}

/// The walk's bytes copied into a fresh executable page, as the agent copies
/// them into the target.
#[cfg(target_os = "macos")]
mod copied {
    use super::*;

    unsafe extern "C" {
        fn sys_icache_invalidate(start: *mut libc::c_void, len: libc::size_t);
    }

    type WalkFn =
        unsafe extern "C" fn(usize, usize, usize, usize, usize, *mut usize, *mut u64, usize) -> u32;

    /// A page holding a copy of the walk, unmapped on drop.
    struct Page {
        start: *mut libc::c_void,
        len: usize,
    }

    impl Page {
        fn with_walk() -> Self {
            let bytes = code().expect("A walk for aarch64").bytes;
            // SAFETY: a fresh anonymous mapping, written while writable and
            // then made executable, with the instruction cache invalidated.
            unsafe {
                let len = usize::try_from(libc::sysconf(libc::_SC_PAGESIZE)).expect("A page size");
                let start = libc::mmap(
                    std::ptr::null_mut(),
                    len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANON,
                    -1,
                    0,
                );
                assert_ne!(start, libc::MAP_FAILED, "mmap");
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), start.cast::<u8>(), bytes.len());
                let protected = libc::mprotect(start, len, libc::PROT_READ | libc::PROT_EXEC);
                assert_eq!(protected, 0, "mprotect");
                sys_icache_invalidate(start, bytes.len());
                Page { start, len }
            }
        }

        fn walk_fn(&self) -> WalkFn {
            // SAFETY: the page holds the walk, which has this signature.
            unsafe { std::mem::transmute::<*mut libc::c_void, WalkFn>(self.start) }
        }
    }

    impl Drop for Page {
        fn drop(&mut self) {
            // SAFETY: the page is this one's mapping, and nothing runs from it
            // any more.
            unsafe { libc::munmap(self.start, self.len) };
        }
    }

    #[test]
    fn the_walk_runs_where_it_is_copied_to() {
        let page = Page::with_walk();
        let walk_fn = page.walk_fn();
        let mut rng = Lcg(SEED);
        for _ in 0..2_000 {
            let (stack, mut args) = random_walk(&mut rng);
            args.top = args.top.min(stack.record(stack.records()));
            let max_frames = 1 + rng.below(40);
            let wanted = assembled(&stack, &args, max_frames);
            // SAFETY: as assembled().
            let got = found(&args, max_frames, |a, frames, hash| unsafe {
                walk_fn(
                    a.lr,
                    a.fp,
                    a.sp,
                    a.top,
                    a.stop,
                    frames.as_mut_ptr(),
                    hash,
                    frames.len(),
                ) as usize
            });
            assert_eq!(got, wanted, "The copied walk on {args:x?}");
        }
    }
}

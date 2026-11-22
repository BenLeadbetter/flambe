//! The assembled walk against the C walk itself, walk.c compiled natively by
//! the build script, on frame chains laid out in memory like a stack.
//!
//! The two must agree bit for bit: the same frame count, the same hash, and
//! the same frames buffer, including the slots past the count and guard words
//! past the buffer, which neither may write.

use super::*;

unsafe extern "C" {
    /// The C walk, from walk.c.
    fn flambe_walk_c(
        lr: usize,
        fp: usize,
        sp: usize,
        top: usize,
        stop_fp: usize,
        frames: *mut usize,
        hash: *mut u64,
        max_frames: usize,
    ) -> u32;
}

/// A return address with signature bits above the address, which the walk
/// must mask off.
const LR: usize = 0xa5a5_0000_0000_1000;
const PC_MASK: usize = 0x0000_7fff_ffff_ffff;
const SEED: u64 = 0x0123_4567_89ab_cdef;
const MAX_FRAMES: usize = 16;

/// What fills the frames buffer and its guards before a walk.
///
/// NOTE: it is above 47 bits, so no frame a walk writes, masked, can equal it.
const UNWRITTEN: usize = 0xdead_beef_dead_beef;

/// How many words past the frames buffer no walk may write.
const GUARDS: usize = 4;

/// A walk's inputs, but for the frames buffer.
#[derive(Clone, Copy, Debug)]
struct Args {
    lr: usize,
    fp: usize,
    sp: usize,
    top: usize,
    stop: usize,
    /// The hash before the walk.
    seed: u64,
    max_frames: usize,
}

/// Frame records laid out like a stack: record i at 16 i bytes, its saved fp
/// the next record's address and its return address `LR + 4 (i + 1)`. The
/// last record is the thread's outermost, returning to 0.
///
/// NOTE: one record of zeros follows the last, so that a record that ends at
/// any top up to 8 bytes past the last record is in memory.
struct Stack {
    words: Box<[usize]>,
    records: usize,
}

impl Stack {
    fn new(records: usize) -> Self {
        let mut stack = Stack {
            words: vec![0; 2 * (records + 1)].into_boxed_slice(),
            records,
        };
        for i in 0..records {
            stack.set_fp(i, stack.record(i + 1));
            stack.set_ret(i, ret(i));
        }
        stack.set_ret(records - 1, 0);
        stack
    }

    /// The address of record `i`; `i` may be one past the last.
    fn record(&self, i: usize) -> usize {
        self.words.as_ptr() as usize + 16 * i
    }

    fn fp(&self, i: usize) -> usize {
        self.words[2 * i]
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
            top: self.record(self.records),
            stop: 0,
            seed: SEED,
            max_frames: MAX_FRAMES,
        }
    }
}

/// Record `i`'s return address in a [`Stack::new`] stack.
fn ret(i: usize) -> usize {
    LR + 4 * (i + 1)
}

/// What a walk left: its frame count, its hash, and the whole frames buffer
/// with the guards past it.
#[derive(Debug)]
struct Found {
    n: usize,
    hash: u64,
    buffer: Box<[usize]>,
}

impl Found {
    fn frames(&self) -> &[usize] {
        &self.buffer[..self.n]
    }
}

/// Run `walk_fn` on `args`, into `args.max_frames` slots and the guards past
/// them, all [`UNWRITTEN`] to begin with.
fn found(args: &Args, walk_fn: impl Fn(&Args, &mut [usize], &mut u64) -> usize) -> Found {
    let mut buffer = vec![UNWRITTEN; args.max_frames + GUARDS].into_boxed_slice();
    let mut hash = args.seed;
    let n = walk_fn(args, &mut buffer[..args.max_frames], &mut hash);
    Found { n, hash, buffer }
}

/// The C walk's findings on `args`, which point into `_stack`.
fn c_found(_stack: &Stack, args: &Args) -> Found {
    // SAFETY: args point into _stack, which is alive, and every record between
    // sp and top is in it.
    found(args, |a, frames, hash| unsafe {
        flambe_walk_c(
            a.lr,
            a.fp,
            a.sp,
            a.top,
            a.stop,
            frames.as_mut_ptr(),
            hash,
            frames.len(),
        ) as usize
    })
}

/// The assembled walk's findings on `args`, which point into `_stack`.
fn assembled_found(_stack: &Stack, args: &Args) -> Found {
    // SAFETY: as c_found().
    found(args, |a, frames, hash| unsafe {
        walk(a.lr, a.fp, a.sp, a.top, a.stop, frames, hash)
    })
}

/// Assert that the walk `which` reported 1 to `max_frames` frames and wrote
/// nothing past them. `what` says which of a test's walks this was.
fn assert_in_bounds(which: &str, found: &Found, args: &Args, what: &str) {
    assert!(
        (1..=args.max_frames).contains(&found.n),
        "{which} found {} frames, not 1 to {}, {what}on {args:x?}",
        found.n,
        args.max_frames,
    );
    for (i, &word) in found.buffer.iter().enumerate().skip(found.n) {
        assert_eq!(
            word, UNWRITTEN,
            "{which} wrote slot {i}, past its {} frames, {what}on {args:x?}",
            found.n,
        );
    }
}

/// Assert that the walk `which` left what the C walk left, bit for bit.
fn assert_same(which: &str, got: &Found, wanted: &Found, args: &Args, what: &str) {
    assert_eq!(
        got.n, wanted.n,
        "{which}'s frame count against the C walk's, {what}on {args:x?}"
    );
    assert_eq!(
        got.hash, wanted.hash,
        "{which}'s hash against the C walk's, {what}on {args:x?}"
    );
    assert_eq!(
        got.frames(),
        wanted.frames(),
        "{which}'s frames against the C walk's, {what}on {args:x?}"
    );
    assert_eq!(
        got.buffer, wanted.buffer,
        "{which}'s whole buffer against the C walk's, {what}on {args:x?}"
    );
}

/// The assembled walk's findings on `args`, after checking that both walks
/// stayed in bounds and agree. `what` says which of a test's walks this is.
fn assembled_on(stack: &Stack, args: &Args, what: &str) -> Found {
    let wanted = c_found(stack, args);
    assert_in_bounds("The C walk", &wanted, args, what);
    let got = assembled_found(stack, args);
    assert_in_bounds("The assembled walk", &got, args, what);
    assert_same("The assembled walk", &got, &wanted, args, what);
    got
}

/// As [`assembled_on`], for a test of one walk.
fn assembled(stack: &Stack, args: &Args) -> Found {
    assembled_on(stack, args, "")
}

/// The frames a walk finds from record `records.start` up to, not including,
/// `records.end` of a [`Stack::new`] stack: lr, then each record's return
/// address.
fn frames_of(records: std::ops::Range<usize>) -> Box<[usize]> {
    std::iter::once(LR & PC_MASK)
        .chain(records.map(|i| ret(i) & PC_MASK))
        .collect()
}

#[test]
fn a_deep_stack_is_walked_to_max_frames_and_no_further() {
    let stack = Stack::new(MAX_FRAMES + 8);
    let got = assembled(&stack, &stack.whole());
    assert_eq!(got.frames(), &*frames_of(0..MAX_FRAMES - 1));
}

#[test]
fn the_outermost_frame_ends_the_walk() {
    let mut stack = Stack::new(MAX_FRAMES + 8);
    stack.set_ret(5, 0);
    let got = assembled(&stack, &stack.whole());
    assert_eq!(got.frames(), &*frames_of(0..5));
}

#[test]
fn the_enclosing_instrumented_call_ends_the_walk() {
    let stack = Stack::new(MAX_FRAMES + 8);
    let args = Args {
        stop: stack.record(4),
        ..stack.whole()
    };
    let got = assembled(&stack, &args);
    assert_eq!(got.frames(), &*frames_of(0..3));
}

#[test]
fn a_stop_at_the_first_record_is_lr_alone() {
    let stack = Stack::new(MAX_FRAMES + 8);
    let args = Args {
        stop: stack.fp(0),
        ..stack.whole()
    };
    let got = assembled(&stack, &args);
    assert_eq!(got.frames(), &*frames_of(0..0));
}

#[test]
fn a_null_fp_is_no_stop_without_a_stop_fp() {
    let mut stack = Stack::new(MAX_FRAMES + 8);
    stack.set_fp(3, 0);
    let got = assembled(&stack, &stack.whole());
    assert_eq!(got.frames(), &*frames_of(0..4));
}

#[test]
fn a_misaligned_fp_ends_the_walk() {
    for offset in [1, 4, 12] {
        let mut stack = Stack::new(MAX_FRAMES + 8);
        stack.set_fp(3, stack.record(4) + offset);
        let got = assembled(&stack, &stack.whole());
        assert_eq!(
            got.frames(),
            &*frames_of(0..4),
            "{offset} bytes past a record"
        );
    }
}

#[test]
fn a_chain_that_runs_downwards_ends_the_walk() {
    let mut stack = Stack::new(MAX_FRAMES + 8);
    stack.set_fp(3, stack.record(1));
    let got = assembled(&stack, &stack.whole());
    assert_eq!(got.frames(), &*frames_of(0..4));
}

#[test]
fn a_record_that_points_at_itself_ends_the_walk() {
    let mut stack = Stack::new(MAX_FRAMES + 8);
    stack.set_fp(3, stack.record(3));
    let got = assembled(&stack, &stack.whole());
    assert_eq!(got.frames(), &*frames_of(0..4));
}

#[test]
fn a_record_at_sp_is_read() {
    let stack = Stack::new(MAX_FRAMES);
    let args = Args {
        fp: stack.record(2),
        sp: stack.record(2),
        ..stack.whole()
    };
    let got = assembled(&stack, &args);
    assert_eq!(got.frames(), &*frames_of(2..MAX_FRAMES - 1));
}

#[test]
fn a_record_below_sp_is_not_read() {
    let stack = Stack::new(MAX_FRAMES + 8);
    let args = Args {
        sp: stack.record(1),
        ..stack.whole()
    };
    let got = assembled(&stack, &args);
    assert_eq!(got.frames(), &*frames_of(0..0));
}

#[test]
fn a_record_that_ends_at_the_top_is_read() {
    let stack = Stack::new(MAX_FRAMES + 8);
    let args = Args {
        fp: stack.record(3),
        top: stack.record(4),
        ..stack.whole()
    };
    let got = assembled(&stack, &args);
    assert_eq!(got.frames(), &*frames_of(3..4));
}

#[test]
fn a_record_that_ends_past_the_top_is_not_read() {
    let stack = Stack::new(MAX_FRAMES + 8);
    let args = Args {
        fp: stack.record(3),
        top: stack.record(3) + 8,
        ..stack.whole()
    };
    let got = assembled(&stack, &args);
    assert_eq!(got.frames(), &*frames_of(0..0));
}

#[test]
fn a_record_straddling_the_top_ends_the_walk() {
    let stack = Stack::new(MAX_FRAMES + 8);
    let args = Args {
        top: stack.record(6) + 8,
        ..stack.whole()
    };
    // Record 5 ends at record 6, inside top; record 6 would end past it.
    let got = assembled(&stack, &args);
    assert_eq!(got.frames(), &*frames_of(0..6));
}

#[test]
fn an_fp_that_would_wrap_past_the_top_is_not_read() {
    for fp in [usize::MAX & !7, usize::MAX & !15, usize::MAX - 31] {
        let mut stack = Stack::new(MAX_FRAMES + 8);
        stack.set_fp(3, fp);
        let got = assembled(&stack, &stack.whole());
        assert_eq!(got.frames(), &*frames_of(0..4), "fp {fp:#x}");
    }
}

/// NOTE: a top below 16 is outside the walks' contract, since a stack's top
/// never is, and then top - 16 wraps and bounds nothing. The chain here ends
/// at its outermost record, so the walks stay in memory, and this only pins
/// that they agree.
#[test]
fn a_top_below_16_bounds_nothing_in_either_walk() {
    for top in [0, 8] {
        let stack = Stack::new(8);
        let args = Args {
            top,
            ..stack.whole()
        };
        let got = assembled(&stack, &args);
        assert_eq!(got.frames(), &*frames_of(0..7), "top {top}");
    }
}

#[test]
fn no_records_is_lr_alone() {
    let stack = Stack::new(MAX_FRAMES + 8);
    let args = Args {
        fp: 0,
        ..stack.whole()
    };
    let got = assembled(&stack, &args);
    assert_eq!(got.frames(), &*frames_of(0..0));
}

#[test]
fn one_frame_is_lr_alone() {
    let stack = Stack::new(MAX_FRAMES + 8);
    let args = Args {
        max_frames: 1,
        ..stack.whole()
    };
    let got = assembled(&stack, &args);
    assert_eq!(got.frames(), &*frames_of(0..0));
}

#[test]
fn max_frames_at_and_past_the_chains_length() {
    // Eight records, the last the outermost: lr and seven return addresses.
    let stack = Stack::new(8);
    for max_frames in [7, 8, 9] {
        let args = Args {
            max_frames,
            ..stack.whole()
        };
        let got = assembled(&stack, &args);
        let wanted = frames_of(0..max_frames.min(8) - 1);
        assert_eq!(got.frames(), &*wanted, "max_frames {max_frames}");
    }
}

#[test]
fn a_return_address_of_signature_bits_alone_does_not_end_the_walk() {
    let mut stack = Stack::new(8);
    stack.set_ret(3, 1 << 63);
    let got = assembled(&stack, &stack.whole());
    let mut wanted = frames_of(0..7);
    wanted[4] = 0;
    assert_eq!(got.frames(), &*wanted);
}

#[test]
fn the_hash_depends_on_the_seed() {
    let stack = Stack::new(8);
    let one = assembled(&stack, &stack.whole());
    let args = Args {
        seed: !SEED,
        ..stack.whole()
    };
    let other = assembled(&stack, &args);
    assert_ne!(one.hash, other.hash);
}

/// A small linear congruential generator: random enough for chains, and the
/// same every run.
struct Lcg(u64);

impl Lcg {
    fn step(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0
    }

    /// Below `n`, from the state's high bits, the random ones.
    fn below(&mut self, n: usize) -> usize {
        (self.step() >> 33) as usize % n
    }

    /// Any 64 bits, from two steps' high halves.
    fn any(&mut self) -> u64 {
        (self.step() & 0xffff_ffff_0000_0000) | (self.step() >> 32)
    }
}

/// A return address from all 64 bits, or one of the edges of the walk's mask
/// and of its test for the outermost frame.
fn random_ret(rng: &mut Lcg) -> usize {
    match rng.below(16) {
        0 => 0,
        // Signature bits alone: masks to 0, but is no outermost frame.
        1 => (rng.any() as usize & !PC_MASK) | 1 << 47,
        2 => PC_MASK,
        _ => rng.any() as usize,
    }
}

/// A saved fp, for record `i`, that breaks the chain in one of the ways a
/// real one might, given the walk's `sp` and `top`.
///
/// NOTE: each is either in `stack` or outside sp to top, where the walk must
/// not read it; so if a walk's bounds are wrong, the walks disagree rather
/// than fault.
fn broken_fp(stack: &Stack, i: usize, sp: usize, top: usize, rng: &mut Lcg) -> usize {
    let record = stack.record(i);
    match rng.below(11) {
        0 => 0,
        1 => record + 1,
        2 => record + 4,
        // Aligned, but straddling two records.
        3 => record + 8,
        4 => sp.wrapping_sub(8 * (1 + rng.below(2))),
        // A loop.
        5 => record,
        // Just past the last record that fits below top.
        6 => top.wrapping_sub(16) + 8 * (1 + rng.below(2)),
        // Near 2^64, where f + 16 would wrap.
        7 => usize::MAX - 7 - 8 * rng.below(4),
        // Back down the stack, or anywhere in it.
        8 => stack.record(rng.below(i + 1)),
        9 => stack.record(rng.below(stack.records + 1)),
        _ => rng.any() as usize,
    }
}

/// A stop fp for a walk from record `first`: none, any value, a record's
/// address, or the first record's saved fp, which stops the walk at once.
fn random_stop(stack: &Stack, first: usize, rng: &mut Lcg) -> usize {
    match rng.below(6) {
        0 | 1 => 0,
        2 => rng.any() as usize,
        3 => stack.record(rng.below(stack.records + 1)),
        4 => stack.record(first),
        _ if first < stack.records => stack.fp(first),
        _ => 0,
    }
}

/// A random stack, with random return addresses and broken in a few random
/// places, and a walk of it with random inputs and bounds inside it.
fn random_walk(rng: &mut Lcg) -> (Stack, Args) {
    let mut stack = Stack::new(1 + rng.below(40));
    let records = stack.records;
    for i in 0..records {
        if rng.below(2) == 0 {
            let ret = random_ret(rng);
            stack.set_ret(i, ret);
        }
    }
    let lowest = rng.below(records);
    let sp = stack.record(lowest);
    let top = stack.record(lowest + rng.below(records - lowest + 1)) + 8 * rng.below(2);
    for _ in 0..rng.below(4) {
        let i = rng.below(records);
        let fp = broken_fp(&stack, i, sp, top, rng);
        stack.set_fp(i, fp);
    }
    let first = rng.below(records + 1);
    let fp = if rng.below(8) == 0 {
        broken_fp(&stack, first, sp, top, rng)
    } else {
        stack.record(first)
    };
    let args = Args {
        lr: rng.any() as usize,
        fp,
        sp,
        top,
        stop: random_stop(&stack, first, rng),
        seed: rng.any(),
        max_frames: 1 + rng.below(records + 2),
    };
    (stack, args)
}

/// Which of a random test's walks this is, for its failure messages.
fn nth_walk(i: usize) -> String {
    format!("walk {i} from Lcg({SEED:#x}), ")
}

#[test]
fn the_assembled_walk_matches_the_c_walk_on_random_chains() {
    let mut rng = Lcg(SEED);
    for i in 0..100_000 {
        let (stack, args) = random_walk(&mut rng);
        assembled_on(&stack, &args, &nth_walk(i));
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

        /// The copied walk's findings on `args`, which point into `_stack`.
        fn found(&self, _stack: &Stack, args: &Args) -> Found {
            let walk_fn = self.walk_fn();
            // SAFETY: as c_found().
            found(args, |a, frames, hash| unsafe {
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
            })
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
        let mut rng = Lcg(SEED);
        for i in 0..2_000 {
            let (stack, args) = random_walk(&mut rng);
            let what = nth_walk(i);
            let wanted = c_found(&stack, &args);
            let got = page.found(&stack, &args);
            assert_in_bounds("The copied walk", &got, &args, &what);
            assert_same("The copied walk", &got, &wanted, &args, &what);
        }
    }
}

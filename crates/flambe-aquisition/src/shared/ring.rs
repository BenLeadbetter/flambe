//! A ring of fixed-size records in shared memory: the layout, and how the host
//! reads it while the target writes it.
//!
//! The writer is the agent's compiled-C probe (`backends/frida/probe.c`), and
//! the layout here is the contract between the two. Change one, change the
//! other, and bump [`VERSION`]: the agent checks the header the host wrote and
//! refuses a ring it does not understand.
//!
//! # Layout
//!
//! A 64-byte header, then `capacity` records of 24 bytes:
//!
//! ```text
//! header  0 magic u32   4 version u32   8 capacity u32   12 record_size u32
//!        16 head u64 (atomic: slots ever reserved)
//!        24 epoch u32 (bumped by the reader when it loses records)
//! record  0 tag u32   4 value u32   8 thread u32   12 seq u32   16 ts u64
//! ```
//!
//! # Protocol
//!
//! There are many writers, one per target thread, and one reader. A writer
//! reserves slot `n` by atomically incrementing `head` (a full barrier), fills
//! in the record, then *release*-stores `seq = n + 1`, truncated to 32 bits.
//! The reader, for each slot from its cursor up to `head`:
//!
//! 1. skips what has been lapped already: a slot more than `capacity` behind
//!    `head` has been reused, so it counts as dropped. A lapped reader skips
//!    further, to half a ring behind `head`, and counts those as dropped too:
//!    the oldest slots are the next to be overwritten, so a reader that starts
//!    there races the writers for every record it copies, and loses;
//! 2. stops at the first slot whose `seq` (an acquire load) is not `n + 1`. That
//!    slot is reserved but not yet written, and the next read picks it up;
//! 3. copies the records it can, then loads `head` again. Anything the writers
//!    have lapped since is dropped too, because a copy of it may be torn.
//!
//! Step 3 is sound because a writer increments `head` with a full barrier
//! *before* it overwrites a slot. So a reader that saw any part of an overwrite
//! also sees the increment that came before it.
//!
//! A record that is dropped is counted, never hidden. A capture that lost
//! events has to say so.
//!
//! # The epoch
//!
//! Most writers forget a record once it is committed. The stack writer does
//! not: it sends each stack once and from then on refers to it by id (see
//! `backends/frida/stacks.rs`). A stack lost to a lapped ring would leave every
//! later reference to it pointing at nothing. So the reader bumps the header's
//! `epoch` whenever it loses records ([`RingReader::bump_epoch`]), and a writer
//! that remembers what it sent sends it again once the epoch has moved on.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

use crate::shared::SharedRegion;

pub const MAGIC: u32 = u32::from_le_bytes(*b"FLRB");
pub const VERSION: u32 = 2;
pub const HEADER_SIZE: usize = 64;
pub const RECORD_SIZE: usize = 24;

const HEADER_MAGIC: usize = 0;
const HEADER_VERSION: usize = 4;
const HEADER_CAPACITY: usize = 8;
const HEADER_RECORD_SIZE: usize = 12;
const HEADER_HEAD: usize = 16;
const HEADER_EPOCH: usize = 24;

const RECORD_TAG: usize = 0;
const RECORD_VALUE: usize = 4;
const RECORD_THREAD: usize = 8;
const RECORD_SEQ: usize = 12;
const RECORD_TS: usize = 16;

/// Rings start on this boundary: a page on Apple Silicon, four on most others.
const ALIGN: usize = 16 * 1024;

/// One record, as the host sees it. What `tag` and `value` mean is up to the
/// ring: for instrumentation they are the event kind and the probe index; for
/// thread states, the run state and nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Record {
    pub tag: u32,
    pub value: u32,
    pub thread: u32,
    /// Nanoseconds on the target's clock, as written.
    pub timestamp: u64,
}

/// Where a ring lies in its region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RingLayout {
    /// Bytes from the region's start to the header.
    pub offset: usize,
    /// How many records; a power of two, so a slot is `n & (capacity - 1)`.
    pub capacity: u32,
}

impl RingLayout {
    pub fn len(&self) -> usize {
        HEADER_SIZE + self.capacity as usize * RECORD_SIZE
    }

    fn end(&self) -> usize {
        self.offset + self.len()
    }
}

/// Lay rings of these capacities out one after another, each on a fresh page.
/// Returns them and the size of region they need.
///
/// # Panics
///
/// If a capacity is not a power of two.
pub fn stack<const N: usize>(capacities: [u32; N]) -> ([RingLayout; N], usize) {
    let mut offset = 0;
    let rings = capacities.map(|capacity| {
        assert!(
            capacity.is_power_of_two(),
            "a ring's capacity must be a power of two, not {capacity}"
        );
        let ring = RingLayout { offset, capacity };
        offset = ring.end().next_multiple_of(ALIGN);
        ring
    });
    (rings, offset)
}

/// Write a fresh header for `layout`, with nothing reserved yet.
pub fn init(region: &SharedRegion, layout: RingLayout) -> io::Result<()> {
    check_bounds(region, layout)?;
    let base = region.as_ptr();
    // SAFETY: `check_bounds` put the whole ring inside the mapping, and the
    // header's fields are aligned (the region is page-aligned, the offset is a
    // multiple of `ALIGN`). Nothing is writing to this ring yet: the agent
    // only starts once it has checked the header written here.
    unsafe {
        let header = base.add(layout.offset);
        header.add(HEADER_MAGIC).cast::<u32>().write_volatile(MAGIC);
        header
            .add(HEADER_VERSION)
            .cast::<u32>()
            .write_volatile(VERSION);
        header
            .add(HEADER_CAPACITY)
            .cast::<u32>()
            .write_volatile(layout.capacity);
        header
            .add(HEADER_RECORD_SIZE)
            .cast::<u32>()
            .write_volatile(RECORD_SIZE as u32);
        AtomicU32::from_ptr(header.add(HEADER_EPOCH).cast()).store(0, Ordering::Release);
        AtomicU64::from_ptr(header.add(HEADER_HEAD).cast()).store(0, Ordering::Release);
    }
    Ok(())
}

fn check_bounds(region: &SharedRegion, layout: RingLayout) -> io::Result<()> {
    if !layout.capacity.is_power_of_two()
        || layout.offset % ALIGN != 0
        || layout.end() > region.len()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "a ring of {} records at {:#x} does not fit a region of {} bytes",
                layout.capacity,
                layout.offset,
                region.len()
            ),
        ));
    }
    Ok(())
}

/// What one [`RingReader::read`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReadReport {
    pub read: u64,
    /// Records lapped by the writers before they could be read, or while they
    /// were being read.
    pub dropped: u64,
    /// Reserved but not yet read: written too recently, or not yet written.
    pub pending: u64,
}

/// What to do with a slot that is reserved but not yet written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Uncommitted {
    /// Stop there and read it next time. The normal case: its writer is in the
    /// middle of a probe.
    Wait,
    /// Count it as dropped and carry on. For the last read of a target that is
    /// gone, whose half-written records will never be finished.
    Drop,
}

/// The one reader of one ring.
#[derive(Debug)]
pub struct RingReader {
    region: Arc<SharedRegion>,
    layout: RingLayout,
    cursor: u64,
}

impl RingReader {
    /// Read the ring at `layout` in `region`, from its head as it is now.
    ///
    /// Checks that the header there describes this layout, so a reader is never
    /// built over memory that is not a ring of this version.
    pub fn new(region: Arc<SharedRegion>, layout: RingLayout) -> io::Result<RingReader> {
        check_bounds(&region, layout)?;
        let mut reader = RingReader {
            region,
            layout,
            cursor: 0,
        };
        let (magic, version, capacity, record_size) = reader.header();
        if (magic, version, capacity, record_size)
            != (MAGIC, VERSION, layout.capacity, RECORD_SIZE as u32)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "not a version-{VERSION} ring of {} records: magic {magic:#x}, \
                     version {version}, {capacity} records of {record_size} bytes",
                    layout.capacity
                ),
            ));
        }
        reader.cursor = reader.head().load(Ordering::Acquire);
        Ok(reader)
    }

    /// Move to the head, leaving everything written so far unread.
    pub fn skip_to_head(&mut self) {
        self.cursor = self.head().load(Ordering::Acquire);
    }

    /// Append every record that can be read now to `out`.
    ///
    /// Reads only up to the head as it was on entry, so a target writing
    /// faster than this reads cannot keep it here for ever.
    pub fn read(&mut self, out: &mut Vec<Record>, uncommitted: Uncommitted) -> ReadReport {
        let capacity = u64::from(self.layout.capacity);
        let head = self.head().load(Ordering::Acquire);
        let mut report = ReadReport::default();

        // 1. Lapped before we got here. Leave half a ring of slack.
        if head - self.cursor > capacity {
            let resume = head - capacity / 2;
            report.dropped += resume - self.cursor;
            self.cursor = resume;
        }

        // 2. Copy until a slot that is not written yet.
        let first = self.cursor;
        let start = out.len();
        // Slots given up on as never written, in order. Only a final read has
        // any, so this allocates nowhere that matters.
        let mut skipped = Vec::new();
        while self.cursor < head {
            let n = self.cursor;
            let slot = self.slot(n);
            // SAFETY: `slot` is inside the ring (see `slot`), and `seq` is an
            // aligned u32 that writers only ever store atomically.
            let seq = unsafe { AtomicU32::from_ptr(slot.add(RECORD_SEQ).cast()) };
            if seq.load(Ordering::Acquire) != (n + 1) as u32 {
                match uncommitted {
                    Uncommitted::Wait => break,
                    Uncommitted::Drop => {
                        skipped.push(n);
                        self.cursor += 1;
                        continue;
                    }
                }
            }
            // SAFETY: as above. The fields may be being overwritten by a writer
            // that has lapped us; step 3 throws such a copy away. Volatile,
            // because the compiler must not assume this memory is ours alone.
            out.push(unsafe {
                Record {
                    tag: slot.add(RECORD_TAG).cast::<u32>().read_volatile(),
                    value: slot.add(RECORD_VALUE).cast::<u32>().read_volatile(),
                    thread: slot.add(RECORD_THREAD).cast::<u32>().read_volatile(),
                    timestamp: slot.add(RECORD_TS).cast::<u64>().read_volatile(),
                }
            });
            self.cursor += 1;
        }

        // 3. Lapped while we copied: a copy of any of those may be torn. The
        //    fence keeps the copies above from moving after this load.
        fence(Ordering::Acquire);
        let head_now = self.head().load(Ordering::Relaxed);
        // Slots below this have been reused since we started.
        let boundary = head_now.saturating_sub(capacity).min(self.cursor);
        let lapped_skips = skipped.iter().filter(|&&n| n < boundary).count() as u64;
        let torn = boundary.saturating_sub(first) - lapped_skips;
        out.drain(start..start + torn as usize);
        report.dropped += torn + skipped.len() as u64;
        report.read = (out.len() - start) as u64;
        report.pending = head_now - self.cursor;
        report
    }

    /// Tell the ring's writers that records were lost, so that one which
    /// remembers what it sent sends it again. See the module docs.
    pub fn bump_epoch(&self) {
        self.epoch().fetch_add(1, Ordering::Release);
    }

    fn epoch(&self) -> &AtomicU32 {
        // SAFETY: inside the mapping and 4-aligned (see `header`), and writers
        // only ever read it. The mapping lives as long as `self`.
        unsafe { AtomicU32::from_ptr(self.header_ptr().add(HEADER_EPOCH).cast()) }
    }

    fn header(&self) -> (u32, u32, u32, u32) {
        let header = self.header_ptr();
        // SAFETY: `check_bounds` put the header inside the mapping, aligned.
        unsafe {
            (
                header.add(HEADER_MAGIC).cast::<u32>().read_volatile(),
                header.add(HEADER_VERSION).cast::<u32>().read_volatile(),
                header.add(HEADER_CAPACITY).cast::<u32>().read_volatile(),
                header.add(HEADER_RECORD_SIZE).cast::<u32>().read_volatile(),
            )
        }
    }

    fn head(&self) -> &AtomicU64 {
        // SAFETY: inside the mapping and 8-aligned (see `header`), and writers
        // only ever touch it atomically. The mapping lives as long as `self`.
        unsafe { AtomicU64::from_ptr(self.header_ptr().add(HEADER_HEAD).cast()) }
    }

    fn header_ptr(&self) -> *mut u8 {
        // SAFETY: `check_bounds` put the ring inside the mapping.
        unsafe { self.region.as_ptr().add(self.layout.offset) }
    }

    fn slot(&self, n: u64) -> *mut u8 {
        let index = (n & (u64::from(self.layout.capacity) - 1)) as usize;
        // SAFETY: `index < capacity`, so the record is inside the ring.
        unsafe { self.header_ptr().add(HEADER_SIZE + index * RECORD_SIZE) }
    }
}

/// The agent's write, in Rust, for testing the reader against.
#[cfg(test)]
pub(crate) mod writer {
    use super::*;

    pub struct RingWriter {
        region: Arc<SharedRegion>,
        layout: RingLayout,
    }

    impl RingWriter {
        pub fn new(region: Arc<SharedRegion>, layout: RingLayout) -> RingWriter {
            RingWriter { region, layout }
        }

        /// Reserve the next slot without writing it.
        pub fn reserve(&self) -> u64 {
            self.head().fetch_add(1, Ordering::SeqCst)
        }

        /// Fill in and commit a reserved slot.
        pub fn commit(&self, n: u64, record: Record) {
            let slot = self.slot(n);
            // SAFETY: the slot is inside the ring; this mirrors probe.c.
            unsafe {
                slot.add(RECORD_TAG)
                    .cast::<u32>()
                    .write_volatile(record.tag);
                slot.add(RECORD_VALUE)
                    .cast::<u32>()
                    .write_volatile(record.value);
                slot.add(RECORD_THREAD)
                    .cast::<u32>()
                    .write_volatile(record.thread);
                slot.add(RECORD_TS)
                    .cast::<u64>()
                    .write_volatile(record.timestamp);
                AtomicU32::from_ptr(slot.add(RECORD_SEQ).cast())
                    .store((n + 1) as u32, Ordering::Release);
            }
        }

        /// The epoch as a writer reads it.
        pub fn epoch(&self) -> u32 {
            // SAFETY: as in `RingReader::epoch`.
            unsafe {
                AtomicU32::from_ptr(
                    self.region
                        .as_ptr()
                        .add(self.layout.offset + HEADER_EPOCH)
                        .cast(),
                )
                .load(Ordering::Acquire)
            }
        }

        pub fn write(&self, record: Record) -> u64 {
            let n = self.reserve();
            self.commit(n, record);
            n
        }

        fn head(&self) -> &AtomicU64 {
            // SAFETY: as in `RingReader::head`.
            unsafe {
                AtomicU64::from_ptr(
                    self.region
                        .as_ptr()
                        .add(self.layout.offset + HEADER_HEAD)
                        .cast(),
                )
            }
        }

        fn slot(&self, n: u64) -> *mut u8 {
            let index = (n & (u64::from(self.layout.capacity) - 1)) as usize;
            // SAFETY: as in `RingReader::slot`.
            unsafe {
                self.region
                    .as_ptr()
                    .add(self.layout.offset + HEADER_SIZE + index * RECORD_SIZE)
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::shared::ring::writer::RingWriter;

    fn ring(capacity: u32) -> (RingWriter, RingReader) {
        let ([layout], len) = stack([capacity]);
        let region = Arc::new(SharedRegion::create(len).unwrap());
        init(&region, layout).unwrap();
        let reader = RingReader::new(region.clone(), layout).unwrap();
        (RingWriter::new(region, layout), reader)
    }

    fn record(n: u32) -> Record {
        Record {
            tag: n % 2,
            value: n,
            thread: 7,
            timestamp: u64::from(n) * 10,
        }
    }

    #[test]
    fn records_come_back_in_order() {
        let (writer, mut reader) = ring(16);
        for n in 0..10 {
            writer.write(record(n));
        }
        let mut out = Vec::new();
        let report = reader.read(&mut out, Uncommitted::Wait);
        assert_eq!(out, (0..10).map(record).collect::<Vec<_>>());
        assert_eq!(
            report,
            ReadReport {
                read: 10,
                dropped: 0,
                pending: 0
            }
        );

        out.clear();
        assert_eq!(reader.read(&mut out, Uncommitted::Wait).read, 0);
    }

    #[test]
    fn a_lapped_reader_counts_what_it_lost_and_resumes_half_a_ring_behind() {
        let (writer, mut reader) = ring(16);
        for n in 0..40 {
            writer.write(record(n));
        }
        let mut out = Vec::new();
        let report = reader.read(&mut out, Uncommitted::Wait);
        assert_eq!(report.dropped, 32);
        assert_eq!(out, (32..40).map(record).collect::<Vec<_>>());
    }

    #[test]
    fn a_ring_that_is_full_but_not_lapped_loses_nothing() {
        let (writer, mut reader) = ring(16);
        for n in 0..16 {
            writer.write(record(n));
        }
        let mut out = Vec::new();
        let report = reader.read(&mut out, Uncommitted::Wait);
        assert_eq!(report.dropped, 0);
        assert_eq!(out, (0..16).map(record).collect::<Vec<_>>());
    }

    #[test]
    fn an_unwritten_slot_holds_the_read_until_it_is_committed() {
        let (writer, mut reader) = ring(16);
        writer.write(record(0));
        let held = writer.reserve();
        writer.write(record(2));

        let mut out = Vec::new();
        let report = reader.read(&mut out, Uncommitted::Wait);
        assert_eq!(out, vec![record(0)]);
        assert_eq!(report.pending, 2);

        writer.commit(held, record(1));
        out.clear();
        reader.read(&mut out, Uncommitted::Wait);
        assert_eq!(out, vec![record(1), record(2)]);
    }

    #[test]
    fn a_final_read_drops_an_unwritten_slot_and_carries_on() {
        let (writer, mut reader) = ring(16);
        writer.write(record(1));
        writer.reserve();
        writer.write(record(3));

        let mut out = Vec::new();
        let report = reader.read(&mut out, Uncommitted::Drop);
        assert_eq!(out, vec![record(1), record(3)]);
        assert_eq!(report.dropped, 1);
        assert_eq!(report.pending, 0);
    }

    #[test]
    fn skipping_to_the_head_leaves_old_records_unread() {
        let (writer, mut reader) = ring(16);
        writer.write(record(1));
        reader.skip_to_head();
        writer.write(record(2));
        let mut out = Vec::new();
        reader.read(&mut out, Uncommitted::Wait);
        assert_eq!(out, vec![record(2)]);
    }

    #[test]
    fn a_bumped_epoch_is_seen_by_the_writers() {
        let (writer, reader) = ring(16);
        assert_eq!(writer.epoch(), 0);
        reader.bump_epoch();
        reader.bump_epoch();
        assert_eq!(writer.epoch(), 2);
    }

    #[test]
    fn a_reader_refuses_memory_that_is_not_its_ring() {
        let ([layout], len) = stack([16]);
        let region = Arc::new(SharedRegion::create(len).unwrap());
        assert!(
            RingReader::new(region.clone(), layout).is_err(),
            "no header"
        );

        init(&region, layout).unwrap();
        let wrong = RingLayout {
            capacity: 32,
            ..layout
        };
        assert!(RingReader::new(region, wrong).is_err(), "wrong capacity");
    }

    #[test]
    fn rings_are_stacked_on_page_boundaries() {
        let ([a, b], len) = stack([1 << 18, 1 << 14]);
        assert_eq!(a.offset, 0);
        assert_eq!(b.offset % ALIGN, 0);
        assert!(b.offset >= a.offset + a.len());
        assert_eq!(len % ALIGN, 0);
        assert!(len >= b.offset + b.len());
    }

    /// Many writers and one reader, racing, with the ring small enough to lap.
    /// Whatever the interleaving, every record is read once or counted as
    /// dropped, and no record read is torn.
    #[test]
    fn racing_writers_lose_nothing_uncounted_and_tear_nothing() {
        const THREADS: u32 = 4;
        const EACH: u32 = 200_000;
        let ([layout], len) = stack([1024]);
        let region = Arc::new(SharedRegion::create(len).unwrap());
        init(&region, layout).unwrap();
        let mut reader = RingReader::new(region.clone(), layout).unwrap();

        let writers: Vec<_> = (0..THREADS)
            .map(|thread| {
                let writer = RingWriter::new(region.clone(), layout);
                std::thread::spawn(move || {
                    for i in 0..EACH {
                        // Every field derives from the others, so a torn
                        // record cannot pass the check below.
                        writer.write(Record {
                            tag: i,
                            value: i ^ 0xa5a5_a5a5,
                            thread,
                            timestamp: u64::from(i) << 32 | u64::from(thread),
                        });
                    }
                })
            })
            .collect();

        let mut out = Vec::new();
        let mut total = ReadReport::default();
        let mut tally = |report: ReadReport| {
            total.read += report.read;
            total.dropped += report.dropped;
        };
        while writers.iter().any(|w| !w.is_finished()) {
            tally(reader.read(&mut out, Uncommitted::Wait));
        }
        for writer in writers {
            writer.join().unwrap();
        }
        tally(reader.read(&mut out, Uncommitted::Wait));

        for r in &out {
            assert_eq!(r.value, r.tag ^ 0xa5a5_a5a5, "torn: {r:?}");
            assert_eq!(
                r.timestamp,
                u64::from(r.tag) << 32 | u64::from(r.thread),
                "torn: {r:?}"
            );
        }
        assert_eq!(total.read, out.len() as u64);
        assert_eq!(
            total.read + total.dropped,
            u64::from(THREADS * EACH),
            "every record is read or counted as dropped"
        );
    }
}

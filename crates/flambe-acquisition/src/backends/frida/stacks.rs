//! The stacks ring: how the probe sends the stacks it takes at a function's
//! entry, and how the host puts them back together.
//!
//! A stack travels as ordinary 24-byte ring records (`shared/ring.rs`), so the
//! ring's reader, its lap and torn-read handling and its drop accounting all
//! apply unchanged. A stack of `n` frames is `n + 1` records in consecutive
//! slots, reserved together by the probe:
//!
//! ```text
//! head   tag (id << 1) | 0   value n       thread   ts parent id (0: none)
//! frame  tag (id << 1) | 1   value index   thread   ts return address
//! ```
//!
//! Every frame record names its stack and its place in it, so a stack with a
//! record missing or out of place is seen to be broken and thrown away. A
//! stack is delivered whole or not at all: never short and passed off as
//! whole.
//!
//! The probe sends a stack once per thread and refers to it by id from then on
//! (docs/spike-call-stacks.md). A stack thrown away here would leave those
//! references pointing at nothing, so the host bumps the ring's epoch when it
//! throws one away or the ring is lapped, and the probe sends again whatever it
//! sent before the bump.

use flambe_core as core;

use crate::{
    backend::{EventSink, RawEvent},
    shared::ring::Record,
};
use core::{callers::StackRef, thread::ThreadId};

/// The most frames the probe walks. Baked into the probe's C, and the most a
/// head record may claim.
pub(super) const MAX_FRAMES: u32 = 64;

/// A stack whose head has been read and whose frames are still coming.
#[derive(Debug)]
struct Partial {
    id: StackRef,
    parent: Option<StackRef>,
    thread: ThreadId,
    len: u32,
}

/// Puts stacks back together from the ring's records, which may stop part way
/// through one and carry on at the next read.
#[derive(Debug, Default)]
pub(super) struct StackAssembler {
    partial: Option<Partial>,
    frames: Vec<u64>,
    /// Stacks thrown away since [`StackAssembler::take_discarded`].
    discarded: u64,
}

impl StackAssembler {
    /// Take one record, in ring order. A stack it completes goes to `sink`.
    pub(super) fn push(&mut self, record: &Record, sink: &mut dyn EventSink) {
        let id = StackRef::new(record.tag >> 1);
        if record.tag & 1 == 0 {
            if self.partial.is_some() {
                self.discard();
            }
            let parent = u32::try_from(record.timestamp).ok();
            let (Some(id), Some(parent)) = (id, parent) else {
                self.discarded += 1;
                return;
            };
            if record.value == 0 || record.value > MAX_FRAMES {
                self.discarded += 1;
                return;
            }
            self.frames.clear();
            self.partial = Some(Partial {
                id,
                parent: StackRef::new(parent),
                thread: ThreadId(record.thread),
                len: record.value,
            });
            return;
        }

        let Some(partial) = &self.partial else {
            // A frame whose head was lost, to a lap or a read that
            // began part way through.
            self.discarded += 1;
            return;
        };
        if id != Some(partial.id) || record.value as usize != self.frames.len() {
            self.discard();
            return;
        }
        self.frames.push(record.timestamp);
        if self.frames.len() == partial.len as usize {
            sink.accept(RawEvent::Stack {
                id: partial.id,
                parent: partial.parent,
                thread: partial.thread,
                frames: &self.frames,
            });
            self.partial = None;
        }
    }

    /// Records were lost between the last one taken and the next, so a stack
    /// part way through cannot be finished.
    pub(super) fn lost(&mut self) {
        if self.partial.is_some() {
            self.discard();
        }
    }

    /// How many stacks have been thrown away since this was last asked.
    pub(super) fn take_discarded(&mut self) -> u64 {
        std::mem::take(&mut self.discarded)
    }

    fn discard(&mut self) {
        self.partial = None;
        self.discarded += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stack as delivered: its id, its parent's, and its frames.
    type Delivered = (u32, Option<u32>, Vec<u64>);

    #[derive(Default)]
    struct Stacks(Vec<Delivered>);

    impl EventSink for Stacks {
        fn accept(&mut self, event: RawEvent<'_>) {
            if let RawEvent::Stack {
                id, parent, frames, ..
            } = event
            {
                self.0
                    .push((id.get(), parent.map(StackRef::get), frames.to_vec()));
            }
        }
    }

    fn head(id: u32, len: u32, parent: u64) -> Record {
        Record {
            tag: id << 1,
            value: len,
            thread: 259,
            timestamp: parent,
        }
    }

    fn frame(id: u32, index: u32, address: u64) -> Record {
        Record {
            tag: id << 1 | 1,
            value: index,
            thread: 259,
            timestamp: address,
        }
    }

    fn assemble(records: &[Record]) -> (Vec<Delivered>, u64) {
        let mut assembler = StackAssembler::default();
        let mut sink = Stacks::default();
        for record in records {
            assembler.push(record, &mut sink);
        }
        (sink.0, assembler.take_discarded())
    }

    #[test]
    fn a_stack_is_its_head_and_its_frames() {
        let (stacks, discarded) = assemble(&[
            head(1, 2, 0),
            frame(1, 0, 0x10),
            frame(1, 1, 0x20),
            head(2, 1, 1),
            frame(2, 0, 0x30),
        ]);
        assert_eq!(
            stacks,
            [(1, None, vec![0x10, 0x20]), (2, Some(1), vec![0x30])]
        );
        assert_eq!(discarded, 0);
    }

    #[test]
    fn a_stack_can_be_finished_by_the_next_read() {
        let mut assembler = StackAssembler::default();
        let mut sink = Stacks::default();
        assembler.push(&head(1, 2, 0), &mut sink);
        assembler.push(&frame(1, 0, 0x10), &mut sink);
        assert!(sink.0.is_empty(), "not whole yet");
        assembler.push(&frame(1, 1, 0x20), &mut sink);
        assert_eq!(sink.0, [(1, None, vec![0x10, 0x20])]);
    }

    #[test]
    fn a_stack_with_a_frame_missing_is_thrown_away() {
        let (stacks, discarded) = assemble(&[
            head(1, 3, 0),
            frame(1, 0, 0x10),
            frame(1, 2, 0x30),
            head(2, 1, 0),
            frame(2, 0, 0x40),
        ]);
        assert_eq!(stacks, [(2, None, vec![0x40])], "only the whole one");
        assert_eq!(discarded, 1);
    }

    #[test]
    fn a_stack_cut_off_by_the_next_head_is_thrown_away() {
        let (stacks, discarded) = assemble(&[
            head(1, 2, 0),
            frame(1, 0, 0x10),
            head(2, 1, 0),
            frame(2, 0, 0x40),
        ]);
        assert_eq!(stacks, [(2, None, vec![0x40])]);
        assert_eq!(discarded, 1);
    }

    #[test]
    fn frames_of_another_stack_are_not_taken_for_this_ones() {
        let (stacks, discarded) = assemble(&[head(1, 2, 0), frame(1, 0, 0x10), frame(7, 1, 0x20)]);
        assert!(stacks.is_empty());
        assert_eq!(discarded, 1);
    }

    #[test]
    fn frames_whose_head_was_lost_are_thrown_away() {
        let (stacks, discarded) = assemble(&[frame(1, 1, 0x20), head(2, 1, 0), frame(2, 0, 0x40)]);
        assert_eq!(stacks, [(2, None, vec![0x40])]);
        assert_eq!(discarded, 1);
    }

    #[test]
    fn a_head_that_claims_no_frames_or_too_many_is_not_a_stack() {
        let (stacks, discarded) =
            assemble(&[head(1, 0, 0), head(2, MAX_FRAMES + 1, 0), head(0, 1, 0)]);
        assert!(stacks.is_empty());
        assert_eq!(discarded, 3);
    }

    #[test]
    fn a_loss_part_way_through_a_stack_throws_it_away() {
        let mut assembler = StackAssembler::default();
        let mut sink = Stacks::default();
        assembler.push(&head(1, 2, 0), &mut sink);
        assembler.push(&frame(1, 0, 0x10), &mut sink);
        assembler.lost();
        assembler.push(&frame(1, 1, 0x20), &mut sink);
        assert!(sink.0.is_empty());
        assert_eq!(
            assembler.take_discarded(),
            2,
            "the stack, then its orphaned frame"
        );

        assembler.lost();
        assert_eq!(assembler.take_discarded(), 0, "nothing was part way");
    }
}

//! How each instrumented function was reached: the stacks its calls were made
//! from, captured by the probe as each call began.
//!
//! The probe walks the frame-pointer chain at a function's entry and names the
//! stack with an id of its own, a [`StackRef`] (docs/spike-call-stacks.md). It
//! sends a stack's frames once, the first time its thread reaches it, and from
//! then on each call carries only the id. So a call knows its stack by
//! reference, and the reference is turned into an interned [`StackId`] when the
//! capture freezes: see [`Session::freeze`](crate::Session::freeze).
//!
//! A stack holds the **callers** of the function, leaf first: the innermost
//! frame is the function that made the call, not the function called. Callers
//! that are not instrumented are in it; that is what it is for.

use std::num::NonZeroU32;
use std::sync::Arc;

use rpds::RedBlackTreeMapSync;

use crate::intern::{FuncId, StackId};

/// A stack as the backend named it, before it is interned into a capture.
///
/// Unique for the whole session, not per capture or per thread: a stack sent
/// during one capture may be referred to by calls in the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StackRef(NonZeroU32);

impl StackRef {
    /// The backend's id for a stack, or `None` for 0, which means "no stack".
    pub fn new(id: u32) -> Option<StackRef> {
        NonZeroU32::new(id).map(StackRef)
    }

    pub fn get(self) -> u32 {
        self.0.get()
    }

    /// Where this stack goes in a table indexed by id.
    ///
    /// A backend hands ids out from a counter starting at 1 (see
    /// `new_stack_id` in the Frida probe), so a session's ids are dense and a
    /// `Vec` indexed by them needs no hashing.
    pub(crate) fn index(self) -> usize {
        (self.get() - 1) as usize
    }

    /// The stack at `index` in a table indexed by id: the inverse of
    /// [`StackRef::index`].
    pub(crate) fn from_index(index: usize) -> StackRef {
        let id = u32::try_from(index + 1).expect("a stack index from a u32 id");
        StackRef::new(id).expect("index + 1 is not 0")
    }
}

/// One way a function was reached, and how many of its calls came that way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caller {
    /// The callers, leaf first, or `None` for calls whose stack was not
    /// captured: lost to a lapped ring, or never taken.
    pub stack: Option<StackId>,
    pub calls: u64,
}

/// Every instrumented function's [`Caller`]s in one capture.
///
/// Filled in when the capture freezes, so a recording capture's is empty.
/// Persistent, so cloning a capture copies a pointer.
#[derive(Debug, Clone, Default)]
pub struct Callers {
    by_function: RedBlackTreeMapSync<FuncId, Arc<[Caller]>>,
}

impl Callers {
    /// Group a capture's counted calls by function, most common stack first.
    ///
    /// Two references to the same interned stack are one stack: threads each
    /// send their own copy of a stack they share.
    pub(crate) fn new(
        counted: impl IntoIterator<Item = (FuncId, Option<StackId>, u64)>,
    ) -> Callers {
        use flambe_flat::FlatEntry;

        let mut grouped: flambe_flat::FlatMap<FuncId, Vec<Caller>> = Default::default();
        for (func, stack, calls) in counted {
            let callers = grouped.entry(func).or_insert_default();
            match callers.iter_mut().find(|c| c.stack == stack) {
                Some(caller) => caller.calls += calls,
                None => callers.push(Caller { stack, calls }),
            }
        }
        Callers {
            by_function: grouped
                .into_iter()
                .map(|(func, mut callers)| {
                    // NOTE: ties broken by stack, so the order is the same on
                    // every run, and calls with no stack last.
                    callers
                        .sort_by_key(|c| (std::cmp::Reverse(c.calls), c.stack.is_none(), c.stack));
                    (func, Arc::from(callers))
                })
                .collect(),
        }
    }

    /// How `func` was reached, most common stack first. Empty for a function
    /// with no calls in the capture.
    pub fn of(&self, func: FuncId) -> &[Caller] {
        self.by_function.get(&func).map_or(&[], |c| c)
    }

    pub fn is_empty(&self) -> bool {
        self.by_function.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_is_no_stack() {
        assert_eq!(StackRef::new(0), None);
        assert_eq!(StackRef::new(7).map(StackRef::get), Some(7));
    }

    #[test]
    fn callers_merge_by_stack_and_come_most_common_first() {
        let (f, g) = (FuncId(1), FuncId(2));
        let (a, b) = (Some(StackId(10)), Some(StackId(11)));
        let callers = Callers::new([(f, a, 3), (f, b, 5), (f, a, 4), (f, None, 1), (g, b, 2)]);
        assert_eq!(
            callers.of(f),
            [
                Caller { stack: a, calls: 7 },
                Caller { stack: b, calls: 5 },
                Caller {
                    stack: None,
                    calls: 1
                },
            ]
        );
        assert_eq!(callers.of(g), [Caller { stack: b, calls: 2 }]);
        assert_eq!(callers.of(FuncId(3)), []);
    }
}

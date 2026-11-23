//! The call-stack tab's state: how the selected call's function was reached.
//!
//! The second of the two ways to choose what to instrument (docs/design.md
//! §5). The symbol browser chooses by name; this chooses from the picture:
//! "this call is slow, how did we get here?"
//!
//! When the flame chart's selection changes, the reducer builds a
//! [`CallStack`] from the frozen capture: every distinct stack the function's
//! calls were made from, each with how many calls came that way. It is built
//! once per selection, at UI rate, and is a stored value, so the tab draws it
//! and a remote client reads it with no walk of the capture.

use std::ops::RangeInclusive;
use std::sync::Arc;

use flambe_acquisition as acquisition;

use crate::model::Function;

/// How the selected call's function was reached, and the frame selected in it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CallStack {
    /// The function called.
    pub function: Arc<str>,
    /// Every way it was reached, most common first.
    pub ways: Arc<[Way]>,
    /// The frame selected in the tab, if any.
    pub selected: Option<FrameRef>,
    /// Where a range of selected frames began. The range is the frames listed
    /// from here to [`selected`](CallStack::selected), across stacks, and the
    /// instrumented set can be changed for all of it at once. `None` is no
    /// range: only the selected frame.
    pub anchor: Option<FrameRef>,
}

/// One distinct stack the function was called from.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Way {
    /// How many of the function's calls in the capture came this way.
    pub calls: u64,
    /// The selected call is one of them.
    pub this_call: bool,
    /// The callers, nearest first, instrumented or not. `None` for calls whose
    /// stack was not captured: lost to a lapped ring, or never taken.
    pub frames: Option<Arc<[Frame]>>,
}

/// One caller in a stack.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Frame {
    pub name: Arc<str>,
    /// Where the function starts, which is what is instrumented. `None` when
    /// that is not known, such as for an unmapped frame: such a frame cannot
    /// be instrumented.
    pub address: Option<u64>,
    /// The function by where it is in its module, which is what the
    /// instrumented set holds. `None` with no module or no offset.
    pub function: Option<Function>,
}

/// A frame in the call-stack tab: the `frame`th caller (nearest `0`) in the
/// `stack`th way the function was reached (most common `0`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub struct FrameRef {
    pub stack: usize,
    pub frame: usize,
}

impl CallStack {
    /// How the function of `call` was reached, in `capture`, with no frame
    /// selected. `None` for a call the capture does not hold.
    ///
    /// ```
    /// use flambe_app::callstack::CallStack;
    /// use flambe_acquisition::testing::{BASE, Scripted, session_with};
    /// use flambe_acquisition::{CallRef, FunctionSpec, ThreadId};
    ///
    /// let enter = |timestamp, stack| Scripted::EnterFrom { probe: 0, thread: 259, timestamp, stack };
    /// let script = vec![
    ///     Scripted::Stack { id: 1, parent: 0, thread: 259, frames: vec![BASE + 0x210, BASE + 0x310] },
    ///     enter(1_000, 1), Scripted::Exit(0, 259, 1_100),
    ///     enter(2_000, 1), Scripted::Exit(0, 259, 2_100),
    ///     // Stack 2 never arrives.
    ///     enter(3_000, 2), Scripted::Exit(0, 259, 3_100),
    /// ];
    /// let mut session = session_with(script, 0);
    /// session.instrument(&FunctionSpec::Address(BASE + 0x100))?;
    /// session.start_capture()?;
    /// let capture = session.freeze()?;
    ///
    /// let last = CallRef { thread: ThreadId(259), depth: 0, index: 2 };
    /// let stack = CallStack::new(&capture, last).unwrap();
    /// assert_eq!(stack.ways.len(), 2);
    /// let names: Vec<_> = stack.ways[0].frames.as_ref().unwrap().iter().map(|f| &*f.name).collect();
    /// assert_eq!(names, ["fake+0x20f", "fake+0x30f"]);
    /// assert_eq!((stack.ways[0].calls, stack.ways[0].this_call), (2, false));
    /// assert_eq!(stack.ways[1].frames, None, "not captured");
    /// assert!(stack.ways[1].this_call, "the selected call's stack never arrived");
    /// # Ok::<_, Box<dyn std::error::Error>>(())
    /// ```
    pub fn new(capture: &acquisition::Capture, call: acquisition::CallRef) -> Option<CallStack> {
        let slot = capture.calls().call(call)?;
        let this = slot.stack.and_then(|stack| capture.stack(stack));
        let ways = capture
            .callers(slot.func)
            .iter()
            .map(|caller| Way {
                calls: caller.calls,
                this_call: caller.stack == this,
                frames: caller.stack.map(|stack| {
                    capture
                        .stack_frames(stack)
                        .map(|func| Frame {
                            name: capture.function_name(func).into(),
                            address: capture.function(func).and_then(|f| f.address),
                            function: function_of(capture, func),
                        })
                        .collect()
                }),
            })
            .collect();
        Some(CallStack {
            function: capture.function_name(slot.func).into(),
            ways,
            selected: None,
            anchor: None,
        })
    }

    /// The frame at `at`, if there is one.
    pub fn frame(&self, at: FrameRef) -> Option<&Frame> {
        self.ways.get(at.stack)?.frames.as_ref()?.get(at.frame)
    }

    /// The selected frame.
    pub fn selected_frame(&self) -> Option<&Frame> {
        self.frame(self.selected?)
    }

    /// The range from the anchor to the selected frame, as positions in
    /// [`frames`](CallStack::frames). `None` with no range.
    ///
    /// ```
    /// # use flambe_app::callstack::{CallStack, Frame, Way};
    /// # use flambe_app::FrameRef;
    /// let frame = |name: &str| Frame { name: name.into(), address: None, function: None };
    /// let way = |names: &[&str]| Way {
    ///     calls: 1,
    ///     this_call: false,
    ///     frames: Some(names.iter().map(|n| frame(n)).collect()),
    /// };
    /// let stack = CallStack {
    ///     function: "c".into(),
    ///     ways: [way(&["b", "main"]), way(&["detour", "main"])].into(),
    ///     selected: Some(FrameRef { stack: 0, frame: 1 }),
    ///     anchor: Some(FrameRef { stack: 1, frame: 0 }),
    /// };
    /// // From `main` in the first stack to `detour` in the second.
    /// assert_eq!(stack.range(), Some(1..=2));
    /// assert_eq!(CallStack { anchor: None, ..stack }.range(), None);
    /// ```
    pub fn range(&self) -> Option<RangeInclusive<usize>> {
        let position = |at: FrameRef| self.frames().position(|(f, _)| f == at);
        let anchor = position(self.anchor?)?;
        let selected = position(self.selected?)?;
        Some(anchor.min(selected)..=anchor.max(selected))
    }

    /// Every frame, in the order the tab lists them: each way's callers,
    /// nearest first, the ways most common first.
    pub fn frames(&self) -> impl Iterator<Item = (FrameRef, &Frame)> {
        self.ways.iter().enumerate().flat_map(|(stack, way)| {
            way.frames
                .iter()
                .flat_map(|frames| frames.iter().enumerate())
                .map(move |(frame, f)| (FrameRef { stack, frame }, f))
        })
    }
}

/// `func` by where it is in its module, if the capture knows both.
fn function_of(capture: &acquisition::Capture, func: acquisition::FuncId) -> Option<Function> {
    let function = capture.function(func)?;
    Some(Function {
        module: capture.string(function.module)?.into(),
        offset: function.module_offset?,
    })
}

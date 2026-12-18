# M4 — close the loop

> **Where the code is now.** Since this was written the values moved to `flambe-core`:
> the capture model and its projections (`navigate`, `flame`, `lanes`, `states`,
> `callindex`, `calls`), the application's model, `viewport`, `callstack` and the
> intents. Paths below are written as they are now. State only the TUI needs (focus, the
> tab shown, typing into the filter, the launch panel's draft) moved out of the model
> into `flambe-tui`'s own model and reducer (`crates/flambe-tui/src/store.rs`); see
> [design.md](design.md#ui-components).

M4 adds the second way to choose what to instrument: from the call stack of a call
the flame chart shows, rather than by name. The stacks come from the probes, which take
one at every instrumented call's entry (docs/m1-acquisition.md, "Stacks at probe
entry"). Pieces so far, newest first:

1. the call-stack tab (issue #6), with a range of frames instrumented as one batch.

# The call-stack tab (issue #6)

Status: **done** (2026-11-21).

## Why

"This call is slow: how did we get here?" A flame-chart call is one instrumented
function, and it may be reached several ways, mostly through callers nobody
instrumented. The tab lists those ways for the selected call's function, each with how
many calls came that way, and any caller can be instrumented from it. The next
recording then shows that caller's calls.

## What exists

| Piece                               | What it does                                                                                                                                                                               | Tested by                                                              |
| ----------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------- |
| `flambe_core::callstack::CallStack` | the selected call's function, its `ways` (most common first: calls, `this_call`, frames nearest first, or `None` if not captured), the frame selected                                      | `flambe-acquisition/tests/session_model.rs`, `tests/reducer.rs`        |
| `Model::call_stack`                 | built by the reducer when a call is selected, from the frozen capture's `callers`. Reselecting the same call keeps the frame                                                               | `tests/reducer.rs`                                                     |
| `Model::tab`, `Pane::CallStack`     | the TUI's: the browser and the tab share their place, and the last of them to have the focus is shown                                                                                      | `flambe-tui/tests/store.rs`, `flambe-tui/tests/shell.rs`               |
| `SelectFrame`, `ClearFrame`         | intents; only a frame the stack lists can be selected. With `extend`, a range from `call_stack.anchor`, across stacks                                                                      | `intent.rs` unit tests, `CallStack::range` doctest, `tests/reducer.rs` |
| `flambe-tui::callstack`             | each way's header (calls, share, `this call`, `stack not captured`) over its frames, marked `X` `+` `-` as in the browser                                                                  | `flambe-tui/tests/callstack.rs`, pure and mounted                      |
| keys                                | `C` focuses the tab. In it, `jk` move by frame, `JK` (or shift-arrows) extend a range, `{}` move by stack, `Home` `End`, `esc` none, `i` toggles a frame or the range, `I` the whole stack | `tests/callstack.rs`, `tests/keybar.rs`                                |
| `Function::address`                 | set only where the function's start is known. A frame without one is drawn dim and cannot be instrumented                                                                                  | `tests/reducer.rs`, `crates/flambe/tests/remote.rs`                    |
| the whole loop, live                | instrument `c`, select a call, take `b` and `a` from its stack as a range, instrument them as one batch; the next recording's outermost calls are `a`'s, reached from `demo_target::work`  | `crates/flambe/tests/remote.rs`                                        |

- **Built at selection, not at draw.** A selection happens at UI rate, and one
  function's stacks are bounded by its callers and 64 frames each. So the reducer
  builds a stored value once, and the tab and a remote client read it with no walk of
  the capture. It serialises in the model, so an agent sees exactly what the tab shows.
- **A way is counted across threads.** Threads that reach a function the same way share
  one way. In the demo target, `c` is reached two ways, once from the main thread's
  `main` and once from the worker's `thread_start`.
- **A range and `I` batch the way `i` does on a browser range.** They instrument every
  frame that is not instrumented, or, if all are, uninstrument them all. A function
  listed twice, by recursion or by two stacks, is counted once. The rule is shared with
  the browser (`browser::toggle_batch`).
- **The range keys are the browser's.** `J` and `K` grow a range in both lists, a frame
  at a time, so moving a stack at a time took `{` and `}`, as vim moves by paragraph. A
  range runs across stacks in the order they are listed, and a new call drops it.
- **Instrumenting needs where a function starts.** A probe goes at a function's first
  instruction. A frame named by a fallback that gives no start, and an unmapped frame,
  have no `address`.
- **No trampoline frame.** The issue asked for `<probe trampoline>` to be resolved to
  its function. The probe's walk stops at the nearest instrumented caller, before the
  trampoline, and the parent's stack continues from that caller's own frame. So an
  instrumented caller is named as itself and no trampoline is ever drawn.

## The live run

On 2026-11-21, debug build, `crates/flambe/tests/remote.rs` against `demo-target`. With
only `flambe_probe_c` instrumented, its call stack had two ways of about 1,250 calls
each: `flambe_probe_b`, `flambe_probe_a`, `demo_target::work`, then `main` and `start`
on one, and the thread entry on the other. Every frame had an address. After `b` and `a`
were instrumented from the stack as one range, the next recording's outermost worker
calls were `flambe_probe_a`, reached from `demo_target::work`.

## Not done, on purpose

- **Not checked live:** the tab in a real terminal. Its keys and drawing are covered at
  the component boundary, and the loop over the socket.
- Library frames that live only in the dyld shared cache are named approximately
  (docs/m1-acquisition.md, "Known gaps"), and instrumenting one from the tab targets the
  approximate symbol's start.
- Number formatting with thousands separators, which the rest of the UI doesn't have
  either.

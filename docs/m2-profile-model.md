# M2 — Profile model and Gecko interop

> **Status: code complete, one claim outstanding.** The projection layer and both
> directions of Gecko interop are implemented and tested. The one thing that cannot be
> asserted in a test — that the Firefox Profiler _accepts_ an exported file — has not been
> done yet. See [Outstanding](#outstanding). M2 is not finished until that line has a date
> in it.

M0 asked whether we can get exact function entry/exit events out of a live process. M1
built the layer that does it. Neither produced anything a person could read: a capture was
an event log and a set of interning tables, and the only way to look at one was a test
assertion.

M2 is the layer that turns a capture into an answer, and the format that carries it
somewhere else.

- **[The projection layer](#the-projection-layer)** — `Window`, `calls`, `CallTree`, and a
  plain-text renderer. Pure functions of a `&Capture`, all of them testable with no
  terminal and no live process.
- **[Gecko interop](#gecko-interop)** — read and write the Firefox Profiler's processed
  profile format, version 71.
- **[The answer to open question 3](#open-question-3-can-gecko-carry-instrumentation)** —
  can the Gecko format carry instrumentation events faithfully, or do we need our own?

## The projection layer

Everything the UI will ever draw is a projection of one event stream. M2 builds the first
three, and fixes the shape the rest will take.

### Every projection takes a window

```rust
pub struct Window { /* time range · thread set · include agent threads */ }
```

`src/window.rs`. A `Window` is a value — `rpds` and plain old data, cheap to clone,
compared structurally — because it ends up in the application model next to the
`Arc<Capture>` it selects from. "Zoom in" and "select this thread" are then one concept
applied uniformly, rather than a parameter each projection invents for itself.

Two decisions worth recording:

**Agent threads are off by default and reachable on request.** The user asked to profile
their program, not ours. But `ThreadInfo::is_agent` exists precisely so that the
profiler's own overhead can be _shown_, so `Window::with_agent_threads()` is one call
away.

**A window narrows events, not threads.** A thread that was idle for the whole window
still existed, so it keeps its lane and the lane is empty. Dropping it would make a
zoomed-in view claim the thread did not exist, which is a different and wrong statement.

### One matcher for enter/exit

`src/calls.rs`. `function_stats` already matched entries to returns per thread; M2 pulled
that out into `calls(capture, window) -> CallMatch` before three consumers needed it —
per-function statistics, the call tree's exact overlay, and the Gecko exporter's markers.
`function_stats` is now a fold over it, and its three original tests passed the refactor
unchanged.

The half-calls are the interesting part. Recording starts and stops while the target is
running, so a capture routinely holds a return whose entry it never saw and an entry that
had not returned when the capture froze. Neither is a call. Each is reported with _why_:

| `UnclosedReason` | What happened                                                                                                          |
| ---------------- | ---------------------------------------------------------------------------------------------------------------------- |
| `NoEntry`        | A return with nothing open on its thread — the capture began mid-call.                                                 |
| `NeverReturned`  | The capture froze with the call still open.                                                                            |
| `Abandoned`      | A return closed a call _below_ this one. The target may have `longjmp`'d or thrown, or the probe was removed mid-call. |

### The call tree

`src/calltree.rs`. Sampled stacks folded per thread, with the exact evidence hung on the
nodes it belongs to.

```
> flambe_probe_a()                       100.0%
  > flambe_probe_b()                      98.1%  [exact: 412 calls, 89.3ms, mean 216us]
    > flambe_probe_c()                    61.4%  [exact: 412 calls, 41.1ms]
```

A node's `self_samples`/`total_samples` are _statistical_ — a count of times a ~1 kHz
sampler caught the thread there. Its `exact` is _measured_ — real call counts and
durations from entry/exit events. They are not two numbers for the same thing, and the
renderer does not average them. Being able to see a sampled estimate and an exact
measurement side by side, and notice when they disagree, is the entire point of the
workbench.

`exact` is `None` for a function that was never instrumented. That is deliberately
different from a zeroed `FunctionStats`: no evidence is not the same as measuring zero.

`CallTree::build` merges every thread the window selects; `CallTree::per_thread` gives one
tree each. Merging is the right answer for "where does this program spend its time" and
the wrong one for "what is this thread doing", so both exist rather than one being derived
from the other.

**A tree compares by provenance, not by contents.** `uniflow` dedupes `Reader` updates
with `PartialEq`, and a derived comparison here would walk the node array on every UI
tick — the same mistake `Capture` avoids, for the same reason. So a `CallTree` compares by
the `(capture id, generation, window, thread)` it was built from. Two trees from the same
capture snapshot through the same window are the same tree, and nothing else needs
establishing. This also answers half of open question 10: the model _can_ hold a
`CallTree` and a `Reader` over it will dedupe correctly.

`render()` returns a `String` and does not print it. Nothing in this crate may write to
stdout or stderr; the examples do the printing.

## Gecko interop

`src/gecko/`. Hand-written in both directions, no new dependency.

### Why version 71, and why hand-rolled

`fxprof-processed-profile` — samply's crate, and the writer whose output the profiler is
known to accept — is **serialize-only**. There is no reader. Using it would have bought
export correctness at the price of two representations of one format in the crate, so
both directions are ours, with that crate as the field-by-field reference.

Version 71 is not merely the current one. It moved `stackTable`, `frameTable`, `funcTable`
and `stringArray` out of each thread and into one profile-global `shared` object — which
is exactly the shape of Flambé's `Tables`. We intern strings, functions and stacks once
per capture, not once per thread; an older per-thread-table version would have meant
splitting one interner into N and reconciling them on the way back. The alignment is the
reason for the choice.

The number is pinned in `schema::PROCESSED_PROFILE_VERSION` and asserted in `tests/gecko.rs`,
so a bump is a deliberate act that has to be re-verified against the profiler.

**Two things in this format that are easy to get wrong**, both found by reading the
reference writer rather than by guessing:

- `stackTable` has **no `prefix` column**. It has `prefixOffset`, which is `index - prefix_index`,
  with `0` meaning "root". A reader that treats it as a prefix index produces a plausible,
  wrong tree.
- A thread's `pid` and `tid` are **strings**, not numbers.

### The mapping

| Flambé                                        | Gecko v71                               | Note                                         |
| --------------------------------------------- | --------------------------------------- | -------------------------------------------- |
| `Tables.strings`                              | `shared.stringArray`                    | 1:1                                          |
| `Tables.functions`                            | `shared.funcTable`                      | 1:1                                          |
| —                                             | `shared.frameTable`                     | one frame per function, `frame.func[i] == i` |
| `Tables.stacks`                               | `shared.stackTable`                     | `prefixOffset = i - prefix`, `0` for a root  |
| `Function.module`                             | `shared.resourceTable`                  | one resource per distinct module             |
| `ThreadInfo`                                  | `threads[]`                             | `tid`/`pid` as strings                       |
| `EventKind::Sample`                           | `samples.stack` + `samples.timeDeltas`  | one row per sample                           |
| `EventKind::ThreadSwitch`                     | `samples.threadCPUDelta`                | see below                                    |
| a matched `Call`                              | marker, phase 1 (interval)              | schema `FlambeCall`                          |
| a half-seen call                              | marker, phase 2 or 3                    | shown as the half we saw                     |
| `meta.instrumented`                           | category `Instrumented` on those frames |                                              |
| `ThreadInfo.is_agent`                         | category `Profiler overhead`            |                                              |
| `probe_cost`, `dropped`, the instrumented set | `meta.flambe`                           | a private extension — see below              |

Three decisions in there are load-bearing.

**`libs` is deliberately empty and `meta.symbolicated` is `true`.** Flambé resolves symbols
before an event is ever recorded, so names are already in `funcTable` and the profiler has
nothing to look up. That also means we do not have to invent the `breakpadId` we do not
have. Module names still reach the UI, through `resourceTable`.

**`ThreadSwitch` becomes `threadCPUDelta`, not markers.** The ingest path records a
`Sample` _and_ a `ThreadSwitch` at the same instant for every sample, so at 1 kHz across
eight threads a marker per switch would be 8 000 markers a second of noise. But the
pairing is a gift: a `Running` sample contributes the elapsed time to `threadCPUDelta`, a
non-running one contributes zero. That is precisely what the field means, and it makes the
profiler's activity graph correct instead of flat.

**Categories are invented at export.** Flambé's model has no notion of one, and M2 is not
where it acquires one. Three exist — `Other`, `Instrumented`, `Profiler overhead` — so the
profiler can colour a frame by whether we were tracing it, which is the distinction that
actually matters here.

### Import

`import()` drives a `Recorder` — the same path a live session uses — so an imported
capture is indistinguishable from a recorded one and every projection works on it
unchanged. The call tree does not need to know where its capture came from.

The version gate runs **first**, before anything is interned. Reading a format we do not
understand would not fail loudly; it would produce a capture that looks fine and is wrong.
The profiler's own upgrader is not implemented — an unexpected version is a refusal that
names both numbers.

**Time.** Gecko stores milliseconds relative to the start of the profile; the capture clock
is `CLOCK_UPTIME_RAW` nanoseconds since boot. A profile Flambé wrote records the origin in
`meta.flambe`, so its timestamps are restored exactly. A **foreign** profile has no such
reference, so its capture starts at zero — meaning its `Nanos` are not comparable with a
live capture's. Durations and ordering are correct either way; absolute instants are not.

## What one real capture looks like

Recorded against the `tests/support/target.c` demo on macOS 15.7.7 / arm64, 2026-09-21,
unprivileged with SIP enabled:

```
cargo run --release --example m2-export -- --seconds 3
cargo run --release --example m2-calltree -- flambe.json
```

```
483574 events · 2 threads · 3.020s · backend frida

> start()                                     49.9%
  > main()                                    49.9%
    > <probe trampoline>()                    49.6%
      > <probe trampoline>()                  49.5%
        > flambe_probe_c()                    49.5%  [exact: 120117 calls, 5.99s, mean 49.9us, 40 unclosed]
> pthread_cond_broadcast()                    49.7%
  > _pthread_cond_wait()                      49.7%
    > worker()                                49.7%
      > <probe trampoline>()                  49.4%
        > <probe trampoline>()                49.3%
          > flambe_probe_c()                  49.3%  [exact: 120117 calls, 5.99s, mean 49.9us, 40 unclosed]
```

That output is the round trip, not the capture: it was exported to JSON, read back with no
live process, and projected. Four things in it are worth reading carefully.

**The two `<probe trampoline>` frames are M1's finding showing up in the UI.** Instrumenting
a function costs one frame of every stack sampled through it, because Gum replaces the
return address with a trampoline pointer and hides that memory from range enumeration. Two
instrumented functions, two trampoline frames, and `flambe_probe_b` does not appear as a
node at all — its frame _is_ the trampoline. This is the first time that has been visible
rather than asserted, and it is not cosmetic: a user reading this tree cannot see that
`flambe_probe_b` is on the stack. M4 has to deal with it.

**`flambe_probe_c` totalling 5.99s in a 3.02s capture is right, not a bug.** Two threads
were each in it for ~3s; the total is thread-time, not wall-clock.

**`40 unclosed`** is the calls that were open when the capture started or froze, across two
threads — correctly reported rather than rounded away.

**The sampled and exact halves agree**, which is the claim M2 exists to make checkable:
~49.5% of samples landed in `flambe_probe_c`, and instrumentation independently measured it
at 5.99s of 6.04s of thread-time.

### Markers are faithful but expensive

The same run, measured:

|                                     |                  |
| ----------------------------------- | ---------------- |
| Exported file                       | 23,553,961 bytes |
| ...without the marker tables        | 86,844 bytes     |
| Markers                             | 240,290          |
| Samples                             | 2,998            |
| Bytes per marker                    | 97.7             |
| The same calls as Flambé event rows | 11,533,920 bytes |
| Expansion                           | 2.0×             |

**99.6% of that file is markers.** Three seconds of two instrumented functions at ~40k
calls/s each produced 24 MB, and the sampled half of the same capture is 87 KB. A marker
costs ~98 bytes against the 48 bytes Flambé spends on the same call (two 24-byte event
rows), and it is JSON rather than a flat array, so it is slow to parse as well as large.

This is a property of the format, not of our writer — a marker is a row in six parallel
arrays plus a JSON object — and it bears directly on the verdict below.

_(That run is also above M0's overhead budget: ~40k calls/s per function against the ~59k
calls/s a single compiled-C probe sustains for ~1% overhead, with two functions
instrumented. The demo target is deliberately busy. It is a fine stress case for the format
and a poor one for trusting the timings to three significant figures.)_

## Open question 3: can Gecko carry instrumentation?

> Can the Gecko format carry instrumentation events faithfully (markers?), or do we need
> our own capture format with Gecko as export-only?

**Answered, and the answer turns on who is reading the file.**

### For any consumer

Markers carry instrumentation **faithfully for display**. One interval marker per matched
call, on the right thread, at the right times, with a registered `FlambeCall` schema so the
profiler's marker chart and marker table render them properly. Half-seen calls ride as
interval-start or interval-end markers rather than being invented into whole ones or
dropped. The sampled half maps exactly — Flambé's prefix-tree stack table _is_ Gecko's
`stackTable`.

Four things have nowhere to go:

1. **The link between a call and the sample stack it sits inside.** A marker and a sample
   are separate rows. That this `flambe_probe_b` marker contains those forty samples is
   something Flambé knows and the file does not say.
2. **`RunState`.** Compressed into `threadCPUDelta`, which is a number of nanoseconds and
   not a state — `Waiting` and `Uninterruptible` become the same zero.
3. **The instrumented set and the probe cost.** Properties of the recording; `meta` has no
   field for them.
4. **Dropped events.** A capture that lost events must say so, and a Gecko profile has no
   way to.

### For Flambé

Three of those four survive, because the writer also fills in a private `meta.flambe`
object. The Firefox Profiler ignores `meta` keys it does not know, so such a file is still
an ordinary Gecko profile to everyone else and a complete capture to us.

**`RunState` is the exception, and it is lost even for us.** The private extension carries
per-_capture_ metadata, not a per-event column; adding one would mean writing a second copy
of the whole event stream into the file. `ImportReport::run_states_not_recovered` counts
what went, rather than letting it go quietly.

### The verdict

**Gecko is the interchange format and the escape hatch, and it is good enough to be the
save format too — with one gap to close.** The original framing of the question assumed
the choice was between "faithful" and "export-only". It is neither: a Gecko file plus a
documented private extension round-trips a capture losslessly except for scheduling state.

But **the size measurement is what actually decides M5**, and it points the other way from
the fidelity argument. A three-second capture of two functions is 24 MB of JSON, 99.6% of
it markers, at 2.0× the bytes Flambé spends in memory. Gecko is a fine interchange format —
you export a window you care about and hand it to someone — and a bad one to save every
capture in.

So the verdict M5 inherits is: **keep Gecko as the escape hatch, and expect to need a
native format for save/load — for size, not for fidelity.** That is a different reason than
the question anticipated, and a much easier one to act on. The two things a native format
has to beat are both now numbers: 98 bytes per call, and no home for `RunState`.

The `RunState` gap has visible options either way: carry it as a fourth `samples` column
under `meta.flambe`, accept the loss, or reconstruct `Running` from a non-zero
`threadCPUDelta` and accept that the first sample of each thread is indistinguishable from
an idle one.

The claim that this is lossless is asserted, not assumed: `tests/gecko.rs` round-trips a
capture and checks that the rendered call tree is byte-identical, that every call keeps its
`(thread, start, end)`, that half-seen calls are still half-seen, and that the dropped
count, probe cost and instrumented set all come back.

## What M2 does not establish

- **That the Firefox Profiler accepts the file.** See below. This is the one claim in this
  document that has no evidence behind it yet.
- **That import works against a real foreign profile.** Every import test reads something
  this crate wrote. A profile from samply or from the profiler's own export has not been
  tried, and it is the case most likely to find a field we guessed wrong.
- **Anything about scale.** The projections are linear passes over the event stream, run
  eagerly, with no caching between frames. At M1's measured drain ceiling that is fine; a
  long capture at the UI's refresh rate has not been measured.
- **Inverted/caller trees, flamegraph layout, or re-attributing samples using exact call
  boundaries.** M3 and M4.

## A new consequence of a known M1 defect

M1 recorded that `frida-helper` processes leak. M2 found what that costs in practice: a
helper **inherits the tool's stdout**, so a shell pipeline hangs after the tool itself has
exited —

```sh
cargo run --release --example m2-export | tail -40   # never terminates
```

— because `tail` waits for an EOF that the leaked helper is still holding open. Twelve
helpers were alive on this machine during M2's work, the oldest from 8 September. The
exported file is written and complete; only the pipeline hangs. Fixed by closing the
device manager at exit (issue #2; see `docs/m1-acquisition.md`): pipelines now finish.

## Outstanding

**Load an exported profile in the Firefox Profiler and record the result here.**

```sh
cargo run --release --example m2-export          # writes flambe.json
```

Then open <https://profiler.firefox.com> and load the file. Record, in this section: the
profiler version, the date, and what actually rendered — call tree, stack chart, marker
chart, thread names, and whether the `FlambeCall` markers appear as intervals on the right
thread at the right times. **A failure is a finding and gets written up as one**; the most
likely places for one are the fields the reference writer emits that we had to reason
about rather than copy — `frameTable.originalLocation`, `shared.sources` and
`shared.sourceLocationTable`.

> _Result: not yet run._

## Reproducing

```sh
cargo test                                            # 100 tests, 6 of them attach to a live process
cargo clippy --all-targets                            # the workspace denies all clippy lints
cargo run --release --example m2-export               # record a live capture, write flambe.json
cargo run --release --example m2-calltree flambe.json # and read it back, with no live process
```

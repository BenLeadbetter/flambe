# Flambé — Project Plan

> **Status:** M0, M1 and M2 are done — the acquisition layer exists and is tested against
> live processes, and a capture now projects into a call tree and round-trips through the
> Firefox Profiler's format. (M2 has one outstanding manual check; see its milestone.)
> M3 is under way: its first slice — the store, acquisition as an effect, logging and
> `space` record/freeze in a bare TUI — is done, and its second — thread lanes with a time
> selection — passes its tests and awaits a live run. The flame graph, the call tree and
> everything after are still design intent. This document captures that intent and the order in which to attack it.

## 1. What we are building

Flambé is an interactive **profiling workbench** for macOS: a terminal-first tool for
the loop

```
record → inspect → select a function → instrument it → record again → repeat
```

The important claim is that this is **not "a TUI flamegraph viewer"**. A conventional
flamegraph tool does `samples → aggregate stacks → picture`. Flambé does _progressive
disclosure_:

> collect just enough information to decide what information to collect next.

Level 0 — **system observation.** Cheap, broad, statistical: sampled stacks, per-thread
lanes, CPU/core scheduling.

Level 1 — **function instrumentation.** Expensive, narrow, exact: entry/exit events for
the handful of functions you have decided you care about.

Level 2 — **deeper instrumentation.** You discovered `mysterious_expensive_thing()`
inside the exact trace; instrument that too, and go round again.

This is the workflow the (now unmaintained) [Orbit profiler](https://orbitprofiler.com/)
converged on — sampling plus dynamic instrumentation, no recompilation of the target.
Orbit targeted Windows/Linux. Nothing on macOS offers this loop as a first-class
interaction.

### Why this doesn't already exist on macOS

| Tool                    | Sampling | Timeline | Per-thread | Selective instrumentation | Attach to running | CLI/TUI       |
| ----------------------- | -------- | -------- | ---------- | ------------------------- | ----------------- | ------------- |
| Instruments / `xctrace` | ✓        | ✓        | ✓          | partial                   | ✓                 | ✓ (awkward)   |
| `samply`                | ✓        | ✓        | ✓          | ✗                         | ✓                 | ✓ (CLI only)  |
| Frida                   | ✗        | ✗        | —          | ✓✓                        | ✓                 | ✓ (scripting) |
| Tracy                   | ✓        | ✓        | ✓          | build-time                | ~                 | ✗             |
| DTrace                  | ✓        | ✓        | ✓          | ✓                         | ✓                 | ✓ (raw)       |
| **Flambé**              | ✓        | ✓✓       | ✓✓         | ✓✓                        | ✓✓                | ✓✓            |

The pieces exist. The **orchestration and interaction layer does not** — that is the
whole product. We stand on other people's acquisition engines rather than writing a
sampler from scratch.

Instruments is the benchmark for the integrated Apple solution, but it ties you to the
Xcode environment and does not give you "instrument exactly these functions, now,
without relaunching".

## 2. Non-goals

- **Not** a replacement for the `flamegraph` crate or for `samply`. Where possible we
  consume them.
- **Not** a new profile file format if the Gecko/Firefox Profiler format will do.
- **Not** a whole-program tracer. Instrumenting everything is the thing we are
  deliberately avoiding.
- **Not** cross-platform on day one. macOS (Apple Silicon) first; the architecture keeps
  the door open (see §7) but we do not pay for portability up front.
- **Not** a reverse-engineering tool. We attach to processes the user owns and can build.

## 3. The risk that decides the project

Everything interesting depends on one question:

> **Can we obtain exact function entry/exit events for a chosen subset of functions in
> an already-running Mach process, on current macOS, under normal developer
> permissions, without relaunching or recompiling the target?**

If yes, the rest is a (large but ordinary) UI and data-modelling project. If no, Flambé
degrades to "a nicer samply frontend", which is worth much less.

**So we answer this before writing any TUI code.** See Milestone 0.

### Candidate acquisition backends

**A. DTrace** — `pid$target:binary::function:entry` / `:return` probes. Already present
in macOS, no runtime injected into the target, gives sampling _and_ selective probes and
kernel-side scheduling information. Risk: SIP, code-signing and permission restrictions
have eroded what the `pid` provider can do on modern macOS; needs `sudo` and usually a
target without hardened runtime.

**B. Frida** — `Interceptor.attach()` on arbitrary native addresses in a running
process, plus a Profiler API whose design ("choose functions → instrument → measure on
entry/return") maps almost exactly onto our UI. Risk: heavyweight dependency, injects a
runtime, relies on `task_for_pid`, and high-frequency entry/exit events may be
expensive. Rust bindings exist (`frida` crate).

**C. Mach-level instrumentation of our own** — most interesting, largest project. Not a
starting point.

**D. Cooperative instrumentation** — an opt-in macro for targets we control:

```rust
#[flambe::instrumentable]
fn foo() {}
```

An acceleration path and a fallback, never the foundation.

Expectation: **Frida wins for the first prototype**, DTrace is the better long-term
native substrate if permissions permit, and we keep both behind one trait.

## 4. Architecture

```
                            flambe                    the binary: CLI, logging, wiring
                              │
                          flambe-tui                  ratatui + crossterm
             ┌───────────────┼───────────────┐
          flame          timeline           threads   projections of one event stream
             └───────────────┼───────────────┘
                              │   Reader<T> down, Action up
                          flambe-app                  uniflow store · tokio · rpds
                              │   acquisition driven as an Effect
                      flambe-aquisition               capture model · formats
             ┌───────────────┼───────────────┐
          sampler          Frida             DTrace   behind the Backend trait
```

The **profile model** is the load-bearing abstraction, and the design rule is:

> Sampling and instrumentation are two kinds of _evidence about the same timeline_, not
> two different products.

```rust
struct Event {
    timestamp: Nanos,
    thread: ThreadId,
    cpu: Option<CoreId>,
    kind: EventKind,
}

enum EventKind {
    Sample(StackId),          // statistical, cheap, always on
    FunctionEnter(FuncId),    // exact, from instrumentation
    FunctionExit(FuncId),
    ThreadSwitch { .. },      // scheduling / core occupancy
}
```

Everything the UI shows is a projection of that stream: flame graph, call tree, thread
lanes, CPU lanes, call-stack inspector, per-function statistics (call count, total,
median). Samples and exact calls **overlay on the same lane** — that combination is the
thing no existing tool shows.

### Crate layout

```
flambe-aquisition   Backend trait + Frida / DTrace / sampler implementations.
                    The capture and event model, symbolication, the projections over
                    it (window, call matching, call tree), and the formats that carry
                    a capture (Gecko import/export, on-disk).
flambe-app          The application proper: tokio runtime, uniflow store, the app
                    data model, acquisition driven as a side effect.
flambe-tui          ratatui/crossterm frontend over flambe-app's model, including
                    the zoomable flamegraph widget.
flambe              The binary: CLI parsing, logging setup, wiring.
flambe-ipc          (planned) Remote control of a running store: intents in, model
                    views and screen text out, over a local socket. See "Remote
                    control" under the milestones.
```

This replaces an earlier five-crate proposal. `flambe-core` and `flambe-gecko` are
folded into `flambe-aquisition`: the capture model and the formats that carry it are one
concern, and separating them bought nothing but a dependency edge. The split that
_matters_ is `app` from `tui` — it is what lets the application model be tested without a
terminal, and what a future GUI would reuse.

Note the crate name is spelt `flambe-aquisition` on disk today, missing the second `c`.

Folding the model in does **not** relax the rule that nothing above `flambe-aquisition`
knows which backend produced an event. The backends stay private to the crate; only the
`Backend` trait and the capture model are public.

### Application model

`flambe-app` is a [uniflow](https://github.com/BenLeadbetter/uniflow) store — Redux/Elm
by way of lager — on a multi-threaded tokio runtime.

- **Every user interaction is an action.** A keypress becomes an `Action`, the reducer is
  a pure function of `(State, Action) -> (State, Effect)`, and there is no second path
  from input to model. The payoff is not architectural tidiness: it is that the whole
  interaction history becomes a stream of values, so a session can be logged, replayed
  and asserted on without a terminal or a live process.
- **The app model is plain data with value semantics.** Persistent structures from
  [`rpds`](https://crates.io/crates/rpds) — the `Sync` variants, since the model crosses
  tokio worker threads — keep a clone of the model cheap, which is what makes a pure
  reducer affordable at all. This is a whole-project convention, not a rule for one
  crate; see [Value semantics everywhere state is stored](#value-semantics-everywhere-state-is-stored).
- **Acquisition is a side effect, not a subsystem the UI talks to.** The live session,
  the `Backend` and its symbol tables live in uniflow's `Deps`, reachable only from inside
  an `Effect`. The reducer stays pure and knows nothing about Frida, pids or `task_for_pid`.
- **The TUI's contract is `Reader<T>` down and `Context<Action>` up**, nothing more. A
  widget takes readers and a context, so it can be driven from a plain `State` in tests.

### The reducer boundary

This is where the redux model and the hot path meet, and getting it wrong would be
expensive to undo.

> **The reducer runs at UI rate. It never runs at event rate.**

Samples arrive at ~1 kHz per thread and instrumentation events far faster — M0 measured a
Frida probe at ~85 ns, so a busy function can produce millions of events per second. A
pure reducer over persistent structures cannot see those, and must not try.

- Events are accumulated **inside `flambe-aquisition`**, on its own threads, in interned
  non-allocating structures. That crate is the only place that touches per-event data.
- A capture crosses into the app model as **one immutable value** — an `Arc<Capture>` —
  at UI rate, tens of times a second. The acquisition `Effect` drains the backend and
  dispatches; this is M0's _pull, don't push_ finding surfacing as architecture, and the
  drain cadence and the reducer cadence are the same number.
- **Actions carry captures, never events.** `CaptureAdvanced(Arc<Capture>)`, not
  `FunctionEntered { .. }`. Dispatching a single event is the shape of the mistake.
- **Anything a `Reader` watches must be cheap to compare.** uniflow dedupes updates with
  `PartialEq`, so a `Capture` reaching the model must compare by identity — pointer or a
  `(CaptureId, generation)` handle — never by deep-comparing its event arrays. A derived
  `PartialEq` on a capture would silently turn every UI tick into a full scan.

### Value semantics everywhere state is stored

The store is only affordable if the values in it are. So the rule is not "the app model
uses `rpds`" — it is:

> **Anything Flambé stores is a value: plain old data, `rpds` persistent structures, or
> `Arc`-wrapped shared data. Anything with behaviour or identity is a service, and lives
> in `Deps`.**

That applies to every crate, `flambe-aquisition` included. A lower crate that reaches for
`String` and `Vec` in its stored types does not stay contained: the day it is wired into
the store, either the model allocates on every clone or someone writes a parallel set of
model types to wrap it. Both are worse than getting it right at the definition.

| Instead of                | Use                               | Because                                      |
| ------------------------- | --------------------------------- | -------------------------------------------- |
| `String`                  | `Arc<str>`                        | cloning the model must not allocate          |
| `Vec<T>`                  | `rpds::VectorSync<T>`             | structural sharing, not O(n) copies          |
| `HashMap<K, V>`           | `rpds::HashTrieMapSync<K, V>`     | ditto, and it can be shared while it grows   |
| `BTreeMap<K, V>`          | `rpds::RedBlackTreeMapSync<K, V>` | ditto, ordered                               |
| `Rc<T>`                   | `Arc<T>`                          | the model crosses tokio worker threads       |
| a handle, a cache, a file | a service in `Deps`               | it is not a value and must not pretend to be |

Always the `Sync` variants. Event-path types are `Copy` plain old data — an `Event`, a
`ThreadId`, a `FuncId`, a `ProbeCost` — so the hot path neither allocates nor drops.

**What is exempt.** Locals inside a function; transient errors; the payload of a command
on its way to a backend. `std`'s collections are faster and are the right choice where
the value never reaches the store.

**The one exception that is state.** The per-event row array inside `EventLog` is a flat
`Vec` of 24-byte POD rows, because it is the only per-event write in the project and a
trie traversal there would be the profiler's own bottleneck. Value semantics are
recovered one level up: a log is sealed at `CHUNK_ROWS`, wrapped in an `Arc` and never
mutated again, so the persistent vector of chunks shares it freely. The rule it bends is
"state is persistent"; the rule it keeps — and the one that actually matters — is "a
published value is immutable".

**How it is enforced.** `flambe-aquisition/tests/value_semantics.rs` counts real
allocations through a wrapping global allocator and asserts that cloning a `Capture`
performs **zero**. Adding a `String` or a `Vec` anywhere inside a capture fails it. The
same file asserts the trait bounds the store needs (`Clone + Send + Sync`), that the
event-path types are `Copy`, and — with a compile-time probe — that `EventLog` and
`Tables` still have _no_ `PartialEq`, so nobody can write the deep comparison by
accident.

**What this bought in M1, concretely.** The interning tables were `HashMap`s. Because a
capture is published by sharing its tables behind an `Arc`, the first interning after
every snapshot hit `Arc::make_mut` and deep-cloned the entire table — a cost proportional
to the number of distinct functions and stacks, paid at UI rate, growing for the whole
life of a capture. With persistent tables that clone is seven reference counts, one per
structure in the table. The
convention was not a tax here; it removed a real leak.

### Logging and diagnostics

[`tracing`](https://crates.io/crates/tracing) throughout, one convention in every crate.
This is for debugging Flambé itself; it is not the profile data and never mixes with it.

**Sinks, both installed by the `flambe` binary:** the macOS unified log (so a session is
visible in Console.app and `log stream` without a file), and a rotating log file.

**Never stdout or stderr.** The TUI owns the terminal; a stray `println!` or a subscriber
writing to stdout corrupts the display. This is a hard rule, not a preference — and it is
why the unified log matters, since `eprintln!` debugging is unavailable in this project.

| Level                        | Use                                                                               |
| ---------------------------- | --------------------------------------------------------------------------------- |
| `error!` + `critical = true` | Unrecoverable: we are aborting, or the session is lost                            |
| `error!`                     | Recoverable failure — an operation failed and we carried on                       |
| `warn!`                      | Anything unexpected that did not actually fail                                    |
| `info!`                      | Significant events: attach, detach, capture start/freeze, instrument/uninstrument |
| `debug!`                     | At least one on most meaningful execution paths                                   |
| `trace!`                     | Reserved; not part of the routine convention                                      |

`tracing` has five levels and no `CRITICAL`, so unrecoverable failures are `error!` with a
`critical = true` field rather than an invented level — filterable, and it does not fight
the ecosystem.

**Do not log in per-event or per-sample paths.** A `debug!` in the drain loop is an
allocation and a lock on the hottest code we have, and it violates the no-allocation rule
for the profile model. Count those paths instead, and report the counters at `info!` when
a capture freezes.

Sessions and captures are natural **spans**, so events carry the pid and capture id
without threading them through by hand.

### Format interop

Investigate consuming _and_ producing Gecko profiles (their processed format already has
tables for resources, frames, functions, stacks, strings, samples and markers). If we
can, we get interoperability nearly free and a first-class escape hatch:

```
record → flambe model → TUI
                     └→ "Open in Firefox Profiler"
```

The TUI is optimised for the fast investigation loop; Firefox Profiler stays available
for the big polished visualisation. Instrumentation events likely ride as **markers**.

## 5. Interaction design

```
┌─ Process: MyApp (48172) ─────────────────────────────────────┐
│ Recording: OFF     1.24s capture     8 threads     10 cores  │
├──────────────────────────────────────────────────────────────┤
│ CPU / scheduling                                             │
│  0  ███████████░░██████████████░░░░████████████              │
│  1  ░░░████████████████░░░░███████████████████               │
│  2  █████████████░░░░░░░░░░░██████████████████               │
│                                                              │
│ Threads                                                      │
│  main       ███████████████████████████████████              │
│  render     ░░█████████████████████████████████              │
│  audio      ███████████████████████████████████              │
│  worker-1   ░░░░░░████████████████████░░░░░░░                │
│             <------ selected window ------>                  │
├──────────────────────────────────────────────────────────────┤
│ Call tree                                                    │
│ > renderFrame()                             38.2%            │
│   > updateScene()                           21.4%            │
│     > updateNodes()                         17.9%            │
│       > foo()                                9.2%            │
│       > bar()                                4.1%            │
├──────────────────────────────────────────────────────────────┤
│ [space] record  [enter] inspect  [i] instrument  [←→] zoom   │
└──────────────────────────────────────────────────────────────┘
```

Principles:

- **Recording is a window, not a session.** `space` starts, `space` freezes. You inspect
  a frozen capture while the target keeps running.
- **Keyboard navigation is the methodology.** No export → open another app → find symbol
  → configure instrument → record. Seconds, not minutes.
- **Zoom in both axes** — time and stack depth.
- **Say "instrument", never "hook".** "Hook" implies we modify behaviour. User-facing
  vocabulary: `instrument`, `trace`, `probe`, `follow`, `watch`. The implementation may
  literally be a function hook; the UI does not say so.

### CLI vocabulary

```
flambe record      # launch or attach and capture
flambe attach      # attach to a running pid
flambe inspect     # open a capture in the TUI
flambe instrument  # add a function to the instrumented set
flambe export      # emit a Gecko profile
```

A GUI is not ruled out later, but the TUI is the product.

## 6. Milestones

### M0 — The viability spike (do this first, before any UI)

Write the smallest possible target:

```cpp
void C() { std::this_thread::sleep_for(50ms); }
void B() { C(); }
void A() { B(); }
```

Then, on **the actual macOS version and Apple Silicon machine we develop on**, attach to
it while it runs — without modifying or relaunching it — and produce:

```
A entry
  B entry
    C entry
    C return
  B return
A return
```

...for **only `B` and `C`**. Try, in order: Frida, DTrace, `xctrace`. Record for each:
does it work, what permissions/entitlements/`sudo`/SIP state were needed, what is the
per-event overhead, and does it survive a hardened-runtime target.

**Exit criterion:** at least one backend does this cleanly. Write the findings up in
`docs/spike-instrumentation.md`. If none does, stop and redesign the project before
spending months on a TUI.

> **Status: done — GO.** Frida clears this unprivileged, with SIP enabled, on
> macOS 15.7.7 / arm64. Findings and their limits:
> [docs/spike-instrumentation.md](docs/spike-instrumentation.md). Reproduce with
> `spikes/m0/run-all.sh`. Outstanding: the SIP-disabled characterisation of DTrace,
> deliberately deferred; it cannot change the verdict.

### M1 — Acquisition layer

- `Backend` trait: `start()`, `stop()`, `instrument(func)`, `uninstrument(func)`,
  `events()`.
- Sampling backend (via samply's machinery or its output).
- The winning M0 instrumentation backend behind the same trait.
- Symbolication: addresses → function names, for the target and its dylibs.

> **Status: done.** `flambe-aquisition` implements all four, unprivileged, with SIP
> enabled and no permission beyond M0's. Findings and measurements:
> [docs/m1-acquisition.md](docs/m1-acquisition.md); reproduce them with
> `cargo run --release --example m1-measure`. The claims are asserted in
> `crates/flambe-aquisition/tests/acquisition.rs`, which attaches to a live process.
>
> The three things worth carrying forward:
>
> - **Sampling rides in the same agent as instrumentation** (Q5, below), so both halves
>   of the stream already share a clock and a thread identity — no conversion at all.
> - **Instrumenting a function costs one frame of every stack sampled through it**, and
>   the frame is named `<probe trampoline>` rather than dropped.
> - **Everything a capture holds is a value**, enforced by an allocation-counting test:
>   publishing one is reference-count bumps and nothing else.
> - The `frida` crate has two more defects beyond M0's: `DeviceManager::drop` closes the
>   _process-wide_ manager, and `Exports::call` deadlocks unless a message handler is
>   registered. Both are worked around; both make the crate work exactly once otherwise.
>
> The measured ceiling is not the probe: it is the **drain**, at ~233k events/s, because
> events cross the RPC boundary as JSON. That is about two instrumented functions at M0's
> 1%-overhead budget, and it is the first thing M4 will hit.

Constraints inherited from M0 — see
[docs/spike-instrumentation.md](docs/spike-instrumentation.md) for the evidence:

- Probe bodies are **compiled C** (Frida `CModule`), never JavaScript callbacks: a JS
  probe costs ~20× more and puts the profile in reach of lying.
- Events are **pulled** via `rpc.exports`, not pushed: the `frida` crate's streaming
  message path is unsound in 0.17.2 (it hands the callback a mistyped pointer). Do not
  shape the trait around pushed messages until that is fixed or bypassed.
- Thread identity is the **Mach thread port**; timestamps are `CLOCK_UPTIME_RAW`
  nanoseconds. Symbol resolution must walk the **symbol table**, not just exports —
  an ordinary Rust function is a local symbol.
- The trait must **normalise time and thread identity at the backend boundary**. The two
  backends we already have disagree on both, measured: DTrace's clock runs at the same
  rate as `CLOCK_UPTIME_RAW` but from a different origin (a constant ~4.6-day offset,
  stable to 0.047 ppm), and it identifies threads by `pthread_threadid_np` where Frida
  uses the Mach thread port. Both are convertible; passing raw values upward would break
  the one-timeline rule the moment both backends are used together.
- Instrumentation cost is a **property of the backend**, not a constant: a DTrace probe
  costs ~7.6× a compiled Frida probe. Whatever surfaces per-function cost in the UI has
  to get the figure from the backend rather than assume one.
- `frida-helper` processes leak one per session and need explicit lifetime management.

### M2 — Profile model + Gecko interop

- The `Event` stream, stack interning, per-thread aggregation.
- Import a Gecko profile; render a call tree from it in plain text.
- Export a Gecko profile; verify it loads in Firefox Profiler.

> **Status: code complete, one claim outstanding.** The projection layer and both
> directions of Gecko interop are built and tested; what has _not_ been done is loading an
> exported file in the Firefox Profiler, which no test can do. M2 is not finished until
> [docs/m2-profile-model.md](docs/m2-profile-model.md) records that with a date. Everything
> else there reproduces with `cargo run --release --example m2-export` followed by
> `cargo run --release --example m2-calltree flambe.json`.
>
> The four things worth carrying forward:
>
> - **Every projection takes a `Window`.** Time range plus thread selection, as one value
>   the app model will hold. "Zoom in" and "select this thread" are one concept, not a
>   parameter each projection invents.
> - **A `CallTree` compares by provenance**, `(capture id, generation, window, thread)`,
>   for the same reason `Capture` compares by identity. This settles half of open question
>   10: the model _can_ hold a tree and a `Reader` will dedupe it correctly.
> - **Gecko markers carry instrumentation faithfully and expensively.** A three-second
>   capture of two functions is 24 MB of JSON, **99.6% of it markers**, at 2.0× the bytes
>   Flambé spends in memory. That, not fidelity, is what decides M5.
> - **The `<probe trampoline>` frame is now visible in a call tree.** M1 asserted it; M2
>   shows it, and shows that the instrumented function's own frame is _replaced_ by it. A
>   user reading the tree cannot see that the function is on the stack. M4 has to deal
>   with this.

### M3 — The application model and the TUI

- `flambe-app`: the uniflow store on tokio, the action set, and acquisition wired in as
  an `Effect`. Build and test this _without_ a terminal first — the point of splitting
  `app` from `tui` is that it can be.
- Thread lanes, coloured by sampled `RunState`, with a selectable time window. (CPU lanes
  were dropped: `Event::cpu` is always `None`, because nothing without kernel scheduling
  data can say which core an event ran on. Run state is the scheduling evidence we
  actually have.)
- Flame graph widget with zoom in both axes.

  **Reference: [flamelens](https://github.com/YS-L/flamelens)** (MIT, v0.4.0 read
  2026-11-10). We do not depend on it: its library API runs its own terminal loop, it
  takes and returns collapsed-stack _text_ (so a selection cannot be mapped back to a
  `FuncId` to instrument), its state is mutable `String`/`Vec`/`HashMap` rather than store
  values, frame colouring is fixed, and it is on ratatui 0.29. Its algorithms are worth
  porting onto `CallTree`: the proportional-width recursive render with zoomed ancestors
  taking full width (`ui.rs`, `render_stacks`), `hjkl` parent/child/sibling navigation and
  zoom-in/zoom-out-to-where-you-were (`view.rs`), keeping the selection by path across a
  rebuilt graph (`state.rs`, `handle_flamegraph_replacement`), and its "top" table of
  functions by own and total time.

- Call tree with call-stack inspection at a chosen point.
- `space` record/freeze against a live process.
- Logging to both sinks, since from here on stdout is unavailable for debugging.

> **Status: slice 1 of 4 done; slice 2 tested, live run pending** — `flambe-app`, the
> `flambe` binary with both log sinks, a `flambe-tui` shell that records and freezes a live
> process, and thread lanes coloured by sampled run state with a cursor and a time
> selection. Findings: [docs/m3-app.md](docs/m3-app.md). Next: the flame graph, then the
> call tree.
>
> The things worth carrying forward from slice 2:
>
> - **One `TimeScale` maps time to columns for both the picture and the cursor**, so a
>   column is the same nanoseconds in each. Two hand-rolled divisions disagree by one.
> - **The model stores the cursor and selection as times; `MoveCursor` carries the lane
>   width.** A resize moves nothing, and the reducer stays pure.
> - **Building the lanes per draw costs ~4.8 ms per million events in release, 85 ms in
>   debug.** Affordable at UI rate for a release build; see open question 10.
>
> From slice 1:
>
> - **The pure reducer returns a `Command`, not an `Effect`.** uniflow's `Effect` is an
>   opaque boxed future, so a test cannot tell what one asked for. A thin layer turns the
>   command into the effect, and every transition is asserted as two values.
> - **Acquisition is one thread owning the `Session`**, reached through a cloneable handle
>   in `Deps`. `Session` is not `Sync` and its `poll` blocks, so it cannot live on a tokio
>   worker; requests are serialised, so a freeze cannot interleave with a poll.
> - **The reducer refuses stale snapshots.** The poll and freeze effects are separate tasks,
>   so a snapshot can land after the freeze. Only a newer generation of the capture being
>   recorded is accepted.
> - **Unloaded, the poll loop runs at 28 Hz with a 1.55 ms drain.** The loaded case — the
>   threading doc's 76–85 ms — needs instrumentation from the TUI, which is M4.

### Remote control — `flambe-ipc`

Not a milestone of its own. It is cross-cutting tooling, and best done before M4, whose
loop (select, instrument, record again) is the hardest thing in the plan to check by hand.

**Why it is cheap.** Every user interaction is already an `Action`, and the model is
already a value, so the whole app can be driven and observed without a terminal. An IPC
server is a second source of actions next to the keyboard and a second reader of the
model next to the TUI. It adds no new path into the reducer.

**What it buys.**

- **E2E tests of the real binary.** `crates/flambe-app/tests/store.rs` already drives the
  store in-process. The new coverage is out-of-process: the real CLI, logging, the
  acquisition thread and a live target, with a test or a script as the user.
- **An agent can drive Flambé.** Today a manual check stops at "ask the user to press
  space". With remote control, an agent can attach, record, freeze, select a window
  and read back what is on screen, then report evidence instead of instructions.

**Sketch** (to be settled when the work starts):

- **Transport: newline-delimited JSON over a Unix domain socket.** It needs no
  framework, a test can speak it with `std` alone, and `socat` can speak it by hand.
  The server is enabled only when `FLAMBE_IPC=<socket path>` is set. The socket is
  created mode `0600`, because whoever can reach it can attach to and instrument
  processes as the user.
- **What goes in: intents, not `Action`.** `Action` mixes what the user asks for
  (`ToggleRecording`, `MoveCursor`, `Attach`) with results that only effects should
  produce (`Attached`, `CaptureAdvanced(Arc<Capture>)`). A remote client must not be able
  to forge the latter, and captures do not serialise. So the protocol carries a
  serialisable intent enum that maps onto the user-facing actions, exactly what a
  keypress can produce and no more. A new key binding should be a new intent, so the two
  stay in step.
- **What comes out:**
  - _A model view_: a small, stable, serialisable summary such as the phase, the capture
    id, generation and sample count, the cursor and the window. It is not the model
    itself, which holds `Arc<Capture>`.
  - _Screen text_ on request: the TUI drawn into ratatui's `TestBackend` at a given
    size, as the lane tests already do. A client then sees what a user would see.
    `flambe-ipc` must not depend on `flambe-tui`, so the binary supplies the renderer.
- **Waiting, not sleeping.** The server can stream a model view on every change (it holds
  a `Reader`, which already dedupes), and clients wait for a condition with a timeout,
  such as "phase is frozen". Tests that sleep and hope are the flaky kind.
- **A headless mode instead of a separate test binary.** `flambe attach <pid> --headless`
  would run the store, acquisition and the IPC server with no terminal. That is the
  "test binary", and it is still the shipped wiring.

**Open:** whether intents should also be replayable from a file, so the same format
serves session replay (see [Application model](#application-model)). Also whether the
model view needs a version number from the start.

### M4 — Close the loop

- Select a function in any view → `i` → it is instrumented on the running target.
- Next capture contains exact calls overlaid on the samples.
- Per-function statistics panel (calls, total, median).
- Instrumented-set management: what is currently instrumented, and its measured cost.

### M5 — Sharpening

- Save/load captures.
- "Open in Firefox Profiler" escape hatch.
- Cooperative `#[flambe::instrumentable]` path.
- Second platform behind the same `Backend` trait, if the abstraction has held up.

## 7. Portability (deliberately deferred)

Keep acquisition behind the trait so this stays possible, and pay nothing for it now:

```
macOS    DTrace / Frida / Mach
Linux    perf / eBPF / Frida
Windows  ETW / hardware tracing / Frida
```

The inspector and the profile model are platform-independent by construction.

## 8. Naming

**Flambé** is the human-facing name; **`flambe`** is the crate, repo and binary — no
accent to type, and `cargo install flambe` / `flambe record` reads well.

Checked (2026-09-06): the `flambe` crate name is **unclaimed on crates.io**. Known
collisions elsewhere, none of them a native systems profiler:

- **Flambe** — deprecated Haxe 2D game engine (superseded by 2DKit).
- **Flambé** — dormant PyTorch experimentation framework (quiet since ~2020).
- **eFlambe** — Erlang/Elixir flamegraph profiler. The closest collision, and the one to
  keep an eye on, but a different ecosystem and low activity.

Verdict: acceptable. Claim `flambe` on crates.io early.

The metaphor is also a genuinely useful distinction to keep in the docs:

> **flamegraph** = the visualisation. **Flambé** = the thing you use to _cook_ a profile.

## 9. Open questions

Answers from M0 are recorded in full in [docs/spike-instrumentation.md](docs/spike-instrumentation.md).

1. ~~Does DTrace's `pid` provider still give us selective entry/return probes under
   normal developer permissions on current macOS, or is Frida mandatory?~~
   **Answered (M0): not under normal permissions, so Frida is mandatory — but DTrace
   earns a place as a privileged secondary.** It fails at initialisation without `sudo`.
   Under `sudo`, with SIP enabled, it traces selectively and correctly, and it reaches
   hardened-runtime targets carrying only `get-task-allow` — which Frida cannot, since it
   must inject an agent and write executable memory. The two are complementary.
2. ~~What is the real per-event cost of instrumentation, and how many functions can be
   instrumented before the target is distorted enough to lie to us?~~
   **Answered (M0), and the question was mis-framed.** Per instrumented boundary:
   ~85 ns with a compiled-C Frida probe, ~648 ns with DTrace, ~1.9 µs with a Frida
   JavaScript callback. The budget is a call _rate_ per function — roughly 59k, 7.7k and
   2.6k calls/s respectively for ~1% overhead — not a count of functions. Ten cold
   functions are free; one function called at 1 MHz ruins the profile on its own.
3. ~~Can the Gecko format carry instrumentation events faithfully (markers?), or do we
   need our own capture format with Gecko as export-only?~~
   **Answered (M2), and the question was mis-framed.** Markers _are_ faithful: one interval
   marker per matched call, on the right thread at the right times, with half-seen calls
   riding as interval-start/end rather than being invented or dropped. Standard Gecko loses
   four things — the link from a call to the sample stack containing it, `RunState`, the
   instrumented set and probe cost, and the dropped-event count — and a private `meta.flambe`
   key (which the profiler ignores) restores all but `RunState` for our own reader. So
   fidelity was never the problem. **Size is:** 98 bytes per call, 2.0× Flambé's in-memory
   cost, and 24 MB for three seconds of two instrumented functions. Verdict: Gecko is the
   interchange format and the escape hatch; M5 should expect to need a native format for
   save/load, and now has two numbers to beat rather than a design question.
   Evidence: [docs/m2-profile-model.md](docs/m2-profile-model.md).
4. ~~How do we handle hardened-runtime / notarised targets — is "you must be able to
   build the target" an acceptable constraint for v1?~~
   **Answered (M0): acceptable, and sharper than stated.** The user must be able to
   _sign_ the target with `com.apple.security.get-task-allow` **and**
   `com.apple.security.cs.allow-unsigned-executable-memory`. Non-hardened targets need
   nothing. A notarised third-party app is out of reach without `sudo`.
5. ~~Do we consume `samply` as a library, shell out to it, or reimplement the sampler
   against its format?~~
   **Answered (M1): none of the three — the sampler rides in the Frida agent.** A thread
   inside the target suspends each of the target's threads in turn, reads
   `ARM_THREAD_STATE64` and walks the frame-pointer chain. The reason is the constraint
   attached to the question: any _external_ sampler reintroduces the clock and thread-id
   conversion that M0 showed is the hard part, whereas one sharing the agent needs none —
   same `CLOCK_UPTIME_RAW`, same Mach thread ports, by construction. `samply`'s macOS
   sampling machinery is also not consumable as a library (it lives in the binary crate,
   not in `framehop`/`wholesym`), and shelling out to it would mean a second
   `task_for_pid` attachment to a process Frida is already inside.

   Gum's own backtracer was tried and rejected on evidence: given a foreign thread's
   context it returns **one frame**, because it cannot establish that thread's stack
   bounds. `Backtracer.FUZZY` returns 6–11 by scanning the stack, which is a guess. The
   frame-pointer walk is legitimate rather than heuristic — Apple's arm64 ABI requires a
   valid frame pointer at every call boundary — and is bounded by the thread's real stack
   from `pthread_get_stackaddr_np`. Measured: 1 kHz per thread, p50 gap 999–1002 µs.

New questions raised by M0:

6. What does Flambé show when the function the user selected was inlined away by the
   optimiser? M0 only proved instrumentation of functions deliberately marked `noinline`.
   (**still open** — M1's integration target marks them `noinline` too, so this is
   untested rather than solved.)
7. Does the picture hold at scale — dozens of instrumented functions across a large
   binary and its dylibs, rather than three functions in a toy target? (**still open** —
   M1 exercised three functions in a 45-module process, which is not scale.)
8. ~~`uniflow` is ours and unpublished (0.4.0, edition 2024). Path dependency, git
   dependency, or publish it before Flambé depends on it?~~
   **Answered (M3): published.** The workspace depends on `uniflow = "0.4.0"` from
   crates.io.
9. ~~Which `tracing` → unified-log bridge, and does it behave under a ratatui frontend that
   owns the terminal? Assume nothing here works until it is seen in `log stream`.~~
   **Answered (M3): `tracing-oslog` 0.3, and yes.** Every event of a live TUI session was
   seen in `log stream` under subsystem `dev.flambe`, and in the rotating file in
   `~/Library/Logs/flambe/`. `info!` lands as unified-log type `Default` and `debug!` as
   `Info`, so `log stream --level debug` is needed for the latter. Evidence:
   [docs/m3-app.md](docs/m3-app.md).
10. Does a frozen capture stay a single `Arc<Capture>` value, or does the app model need
    to hold a window _into_ a capture that the user can scrub without re-dispatching?
    The second is likely, and it decides whether zoom state lives in the model or in the
    widget. (**half-answered** — M2 built the window: `Window` is a value, every projection
    takes one, and a `CallTree` compares by the `(capture, generation, window)` it came
    from, so both the window and the derived tree can live in the model without a `Reader`
    deep-comparing anything. Whether recomputing a projection per frame is affordable is
    answered for the thread lanes (M3 slice 2): one pass over the events, ~4.8 ms per
    million in a release build and 85 ms in a debug one, independent of width. The call
    tree, which walks every sample's stack, is still unmeasured. M1 made the `Arc<Capture>` half cheap: the event log is a
    chain of sealed chunks behind `Arc`s, so a snapshot copies pointers plus one partial
    chunk however long the capture has run.)

New questions raised by M1:

11. **Does the sampler need to strip pointer authentication codes?** Every target tested
    was arm64, where return addresses are unsigned. An arm64e target will unwind badly.
    (**open** — M5, or sooner if a user has one.)
12. **The drain crosses the RPC boundary as JSON numbers**, because the `frida` crate's
    binary message path is the unsound one. Measured throughput is ~230k events/s, which
    is roughly four instrumented functions at M0's 1%-overhead budget. Beyond that the
    host falls behind and the agent's ring drops events — reported, but still lost. Fix
    is a shared-memory or binary drain; blocked on the crate. (**open** — M4.)

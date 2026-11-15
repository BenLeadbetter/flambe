# Flambé — Project Plan

> **Status:** M0, M1 and M2 are done — the acquisition layer exists and is tested against
> live processes, and a capture now projects into a call tree and round-trips through the
> Firefox Profiler's format. (M2 has one outstanding manual check; see its milestone.)
> M3 is under way: its first slice — the store, acquisition as an effect, logging and
> `space` record/freeze in a bare TUI — is done, and so are its second (thread lanes with a
> time selection), third (the symbol browser) and fourth (the flame chart of instrumented
> calls), and its fifth (a call index, so the chart is built at the view's size; key
> focus and one selected call; and time zoom, scroll and follow mode). What comes after
> M3 is still design intent. This document captures that intent and the order in which
> to attack it.
>
> **Direction change (2026-11-13): the views show instrumented calls only.** Sampled
> stacks no longer feed any view. A fresh capture is empty except for the thread lanes,
> and you choose what to see from a symbol browser and a call-stack tab, not from
> samples. §1, §5, M3, M4 and launch mode are written to that model. Earlier milestone
> write-ups still describe the sampler, because they describe what was built.

## 1. What we are building

Flambé is an interactive **profiling workbench** for macOS: a terminal-first tool for
the loop

```
browse symbols → instrument a few → record → inspect → follow the call stack → instrument more → record again
```

The important claim is that this is **not "a TUI flamegraph viewer"**. A conventional
flamegraph tool does `samples → aggregate stacks → picture`. Flambé does _progressive
disclosure_:

> collect just enough information to decide what information to collect next.

**The views show only what you instrumented.** A capture with nothing instrumented is
empty apart from the thread lanes. Instrument a function and its calls appear in the
flame graph, with exact times and nesting, and nothing else does. There are no sampled
stacks in any view. A function you have not instrumented is never drawn, so you cannot
pick the next function from the picture. There are two ways to choose instead:

Level 0 — **thread overview.** Cheap and always on: per-thread lanes showing whether
each thread is running, blocked or waiting. No stacks.

Level 1 — **chosen functions.** You pick functions from the **symbol browser**, a
filterable list of every function in the binary with an "instrumented" column you toggle
in place. Their calls, and only theirs, make up the flame graph.

Level 2 — **how did we get here.** You select a call in the flame graph that takes
longer than it should. The **call-stack tab** shows the stacks it was called from,
uninstrumented callers included, captured when the probe fired. Instrument some or all
of that stack and go round again.

Dynamic instrumentation without recompiling the target is what the (now unmaintained)
[Orbit profiler](https://orbitprofiler.com/) offered on Windows/Linux, alongside
sampling. Flambé keeps the instrumentation and drops sampling from the views. Nothing on
macOS offers this loop as a first-class interaction.

### Why this doesn't already exist on macOS

| Tool                    | Sampling | Timeline | Per-thread | Selective instrumentation | Attach to running | CLI/TUI       |
| ----------------------- | -------- | -------- | ---------- | ------------------------- | ----------------- | ------------- |
| Instruments / `xctrace` | ✓        | ✓        | ✓          | partial                   | ✓                 | ✓ (awkward)   |
| `samply`                | ✓        | ✓        | ✓          | ✗                         | ✓                 | ✓ (CLI only)  |
| Frida                   | ✗        | ✗        | —          | ✓✓                        | ✓                 | ✓ (scripting) |
| Tracy                   | ✓        | ✓        | ✓          | build-time                | ~                 | ✗             |
| DTrace                  | ✓        | ✓        | ✓          | ✓                         | ✓                 | ✓ (raw)       |
| **Flambé**              | — ¹      | ✓✓       | ✓✓         | ✓✓                        | ✓✓                | ✓✓            |

¹ Deliberately: the views show instrumented calls only. See above.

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
- **Not** a sampling profiler. `samply` and Instruments already do that well. M1 built a
  stack sampler into the agent; it was replaced by a thread-state poll on 2026-11-13.
- **Not** cross-platform on day one. macOS (Apple Silicon) first; the architecture keeps
  the door open (see §7) but we do not pay for portability up front.
- **Not** a reverse-engineering tool. We attach to processes the user owns and can build.

## 3. The risk that decides the project

Everything interesting depends on one question:

> **Can we obtain exact function entry/exit events for a chosen subset of functions in
> an already-running Mach process, on current macOS, under normal developer
> permissions, without relaunching or recompiling the target?**

If yes, the rest is a (large but ordinary) UI and data-modelling project. If no, there is
no Flambé: every view is built from instrumented calls. (M0 answered yes.)

**So we answer this before writing any TUI code.** See Milestone 0.

Launching a target under Flambé (see [Launch mode](#launch-mode)) does not change this
premise. It is a second way in, for programs that exit before you could attach to them.
Attaching is still the first-class case, and nothing in the loop may _require_ a relaunch.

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
      thread-state poll    Frida             DTrace   behind the Backend trait
```

The **profile model** is the load-bearing abstraction, and the design rule is:

> Every event lands on one timeline, on one clock. The views draw only what the user
> chose to instrument.

(Until 2026-11-13 this rule read "sampling and instrumentation are two kinds of evidence
about the same timeline". The event model below still carries `Sample`, for Gecko
import and export. The live backend no longer produces it, and no view draws it.)

```rust
struct Event {
    timestamp: Nanos,
    thread: ThreadId,
    cpu: Option<CoreId>,
    kind: EventKind,
}

enum EventKind {
    Sample(StackId),          // statistical; produced, not drawn
    FunctionEnter(FuncId),    // exact, from instrumentation
    FunctionExit(FuncId),
    ThreadSwitch { .. },      // run state, for the thread lanes
}
```

Everything the UI shows is a projection of that stream: the flame graph of instrumented
calls, thread lanes, the call-stack tab, per-function statistics (call count, total,
median). The symbol browser is the one view that does not come from the stream: it reads
the target's symbol tables.

### Crate layout

```
flambe-aquisition   Backend trait + Frida / DTrace implementations.
                    The capture and event model, symbolication, the projections over
                    it (window, call matching, call tree), and the formats that carry
                    a capture (Gecko import/export, on-disk).
flambe-app          The application proper: tokio runtime, uniflow store, the app
                    data model, acquisition driven as a side effect.
flambe-tui          ratatui/crossterm frontend over flambe-app's model, including
                    the zoomable flamegraph widget.
flambe-ipc          Remote control of a running store: intents in, the model and
                    screen text out, over a Unix socket. See "Remote control"
                    under the milestones.
flambe              The binary: CLI parsing, logging setup, wiring; `serve`
                    (headless) and `mcp` (an MCP server over flambe-ipc).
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

Thread states arrive at ~1 kHz per thread and instrumentation events far faster — M0 measured a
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

### UI components

Every piece of the TUI is a **component** (`flambe_tui::Component`, policy in
[crates/flambe-tui/README.md](crates/flambe-tui/README.md)). It meets the store at two
uniflow types only:

- **props going down**: a `Reader` zoomed from the model by a pure selector, holding
  stored values (`Arc`, `rpds`);
- **its own action enum going up**: mapped through `Intent` onto the store's `Action`
  with `Context::map`, so a component can ask for nothing a remote client cannot.

Key handling and drawing are pure functions of the props. So every component is
tested exhaustively from a props value, with no store or backend. E2E tests over the
socket then assert on the model, not the screen. Props that are expensive to build zoom
in two stages, so uniflow's `==` dedupe stops a 30 Hz recording poll from rebuilding
them.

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
┌─ Threads · capture 3, frozen ─────────────────────┬─ Symbols ─ Call stack ─────┐
│  main          ███████████████▓███████████████    │ filter: update_            │
│  render        ░░█████████████▓███████████████    │   I  function              │
│  audio         ███████████████▓███████████████    │   X  updateScene           │
│  worker-1      ░░░░░██████████▓█████░░░░░░░       │   X  updateNodes           │
│                               ▓                   │      updateLights          │
│ Flame graph (instrumented) · main                 │      update_bounds         │
│               [renderFrame    ▓        ] [render  │                            │
│               [updateScene  ]·▓  [upd]            │                            │
│               [updateNodes ]  ▓                   │                            │
│                               ^                   │                            │
│ updateNodes on main: 0.401s – 0.412s (11.0 ms)    │                            │
├───────────────────────────────────────────────────┴────────────────────────────┤
│ Process: MyApp (48172)   Recording: OFF   1.24s capture   8 threads            │
│ [space] record  [hl] along  [k] caller  [j] callee  [B] symbols  [+/-] zoom    │
└────────────────────────────────────────────────────────────────────────────────┘
  ▓ = the selected call, reversed in the chart, its time shaded in the lanes
  · = time in code that is not instrumented
```

Principles:

- **Nothing is drawn that you did not ask for.** The flame graph holds instrumented calls
  only, nested by when they ran on each thread. A gap between a call and its instrumented
  children is time spent in code nobody instrumented. It is labelled as that, not
  presented as the parent's own work.
- **Two ways to choose what to instrument, side by side.** The **Symbols** tab is a
  text-filterable list of the target's functions with an "instrumented" column, toggled
  in place with `i`. The **Call stack** tab shows how the call selected in the flame
  graph was reached, and its frames toggle the same way. Both act on the live target at
  once, and removing is as cheap as adding.
- **Recording is a window, not a session.** `space` starts, `space` freezes. You inspect
  a frozen capture while the target keeps running.
- **For a launched target, a run is the default window.** The capture covers the whole
  process lifetime unless `space` freezes it early. "Record again" means "run again", with
  the same instrumented set.
- **Keyboard navigation is the methodology.** No export → open another app → find symbol
  → configure instrument → record. Seconds, not minutes.
- **One time axis.** The thread lanes sit directly over the flame graph, and a column
  is the same span of time in both, so "this thread was blocked here" and "this call
  was running here" line up by eye. The symbol browser and call stack run down the
  right, out of the way of that axis.
- **Zoom in both axes** — time and stack depth. Zooming time zooms the lanes and the
  flame graph together, since they share the axis.
- **Say "instrument", never "hook".** "Hook" implies we modify behaviour. User-facing
  vocabulary: `instrument`, `trace`, `probe`, `follow`, `watch`. The implementation may
  literally be a function hook; the UI does not say so.

### CLI vocabulary

```
flambe             # open with no target; attach or launch from inside
flambe record      # launch or attach and capture
flambe attach      # attach to a running pid
flambe launch      # prepare a program to run under Flambé: flambe launch ./bin -- args
flambe inspect     # open a capture in the TUI
flambe instrument  # add/remove a function in a running session's instrumented set (via flambe-ipc)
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
>
> **2026-11-13:** lifted. The rings are now in memory shared with the host, so no event
> crosses RPC; release builds carry several million events/s with nothing dropped
> (`docs/spike-shared-memory.md`, and §9 Q12).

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
- Thread lanes, coloured by polled `RunState`, on the flame chart's time scale. (CPU lanes
  were dropped: `Event::cpu` is always `None`, because nothing without kernel scheduling
  data can say which core an event ran on. Run state is the scheduling evidence we
  actually have.) Run state comes from a **thread-state poll** in the agent: `thread_info`
  per thread at 1 kHz, with no suspension, no stack walk and no `Sample` events. It
  replaced M1's stack sampler in slice 3, and costs the target about a quarter of what
  the sampler did (docs/m3-app.md).
- **Symbol browser**, the first way to choose. It is a text-filterable list of every
  function symbol in the target's own binary, with an "Instrumented" column showing `X`.
  `i` toggles the row under the cursor on the live target. The list comes from
  `SymbolIndex`, which reads the Mach-O symbol table the way `nm` does, local symbols
  included. No new research is needed. To plan for:
  - **Names are demangled for display and filtering.** A Rust binary has tens of
    thousands of symbols, one per generic instantiation, and a large C++ one has
    hundreds of thousands. So the filter is scanned for off the store's thread, and
    the browser builds only the rows on screen (docs/m3-app.md, 3c).
  - **Inlining.** A function inlined everywhere has no symbol and cannot appear. A
    function inlined at _some_ call sites has a symbol, but those inlined copies bypass
    the probe, so its call count is silently low. See open question 6.
  - **A stripped binary lists almost nothing.** Flambé says so, not just showing an
    empty list.
  - **Scope.** The executable first. Its dylibs can be listed by module, and the
    shared-cache system libraries only from a live process.
- Flame graph widget with zoom in both axes, built from **instrumented calls only**:
  `FunctionEnter`/`FunctionExit` pairs per thread, nested by time. It needs a new
  projection beside M2's sample-based `CallTree`. `calls.rs` already pairs entries
  with exits.

  **It is a time-ordered flame chart, aligned with the lanes.** The x axis is time, not
  share of total, so the same function called twice is drawn twice where it ran, and
  identical stacks are not merged. That is what lets it sit under the thread lanes on
  the same scale. What keeps the two aligned:

  - **Same clock.** Both come from one capture, on one canonical clock
    (`CLOCK_UPTIME_RAW`, `clock.rs`): the thread-state poll and the probes both run in
    the agent. Nothing needs converting.
  - **One component.** The lanes, the flame chart and the time axis are frameless
    modules of one `Timeline` component (done, docs/m3-app.md 4a). It works out the
    track once (a fixed-width label gutter, then the rest) and hands it to every module,
    then paints the selected call over all of them in one overlay pass: reversed in
    the chart, its span shaded through the lanes and marked on the axis. No module can
    disagree about which column an instant is in. A fixed gutter, not the longest
    label's width, so a thread appearing mid-recording cannot move the axis.
  - **Same range, from the model.** The time range (and later the zoom and scroll
    state) is model state read through the component's `Reader`; the width is layout.
    No shared scale object: the zoom and scroll intents will need the range in the
    reducer too.
  - **Granular props.** The chart's projection is the expensive part. The component's
    `zoom` selects its inputs cheaply (the capture `Arc`, the viewport, the focused
    thread) and rebuilds the chart only when one changes, so selecting a call or a
    browser keystroke costs no rebuild.
  - **Sub-column calls.** At 100 columns over a 3 s capture a column is 30 ms, and most
    calls are narrower. A column that holds calls must still show something at that
    depth (a "several calls" glyph), or the chart claims nothing ran. Zoom is the way in.
  - **Calls cut by the range** draw open-ended at the edge (open question 18).
  - **Which thread.** A flame chart is one thread's calls; the lanes show every thread.
    The chart follows a focused thread, chosen in the lanes (open question 19).

  An aggregated flame graph, where width is the share of total time, cannot share the
  axis. flamelens's proportional render belongs to that kind; if we want it, it is a
  separate mode or the "top" table, not this pane.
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

- **Time zoom and scroll, shared by the lanes and the flame chart** (done,
  docs/m3-app.md 5b-2). A column is a fixed span of time, so a resize shows more or less
  time rather than stretching what is there:

  - **A viewport in the model** (`flambe_app::viewport`): `Fit` (the whole capture),
    `Follow` (the newest time) or `At` a start, each with a zoom as a `Duration` per
    column. The modes that need the terminal's width are resolved when drawn, so the
    model never holds layout. A key works out the new place from the last draw and
    asks for it explicitly, so a remote client can ask for the same.
  - **Columns on a fixed grid.** Column boundaries fall on whole multiples of the zoom
    from the capture's start, and scrolling moves by whole columns. Nothing is
    re-bucketed by scrolling or by the capture growing, so the lanes do not flicker.
  - **Zoom in steps** (1, 2 or 5 of a power of ten, 100 ns to 10 s per column), so "one
    column is 20 ms" stays a round number. `+`/`-` zoom about the selected call, `z`
    fits it, `0` shows the whole capture, and `H`/`L` scroll half a view. Selecting a
    call off-screen scrolls just enough to show it.
  - **Follow mode.** A recording follows the newest time at 10 ms a column, like
    `tail -f`. Scrolling by hand leaves follow mode, and `G` returns to it. A freeze
    fits the whole capture. The defaults are constants until there is a configuration
    (open question 21).
  - **A bearing.** The bottom border is a scrollbar over the whole capture, and the
    lanes' title gives the range shown (open question 20).
  - **Edge cuts.** A call cut by the viewport's edge runs its name to the edge;
    `‹`/`›` stay for calls the capture itself only half saw.
  - **The lanes read a state index**, as the chart reads the call index, so a zoom or a
    scroll costs the view's states and not the capture's events.

- **Key focus and one selected call** (done, docs/m3-app.md 5b-1). The time cursor and
  its marquee selection are gone: a range of time fed nothing, and the loop needs a
  _call_. `T` and `B` give the keys to the timeline or the browser, whose frame turns
  cyan; the key bar lists the focused pane's keys. In the timeline `h`/`l` move along a
  row, `k` to the caller and `j` to the first callee, crossing bands at a band's top or
  bottom (`CallIndex::step`). The selected call is what the Call stack tab (M4) shows
  the callers of, and what zoom is anchored on.

- `space` record/freeze against a live process.
- Logging to both sinks, since from here on stdout is unavailable for debugging.

> **Status: slices 1–5 done (5a, 5b-1, 5b-2).** Built so far:
>
> - `flambe-app`, and the `flambe` binary with both log sinks;
> - a `flambe-tui` shell that records and freezes a live process;
> - thread lanes coloured by polled run state;
> - a symbol browser that instruments and uninstruments functions on the live target;
> - a flame chart of the instrumented calls under the lanes, on their time scale, one
>   band per thread;
> - a call index the recorder keeps as events arrive, from which the chart is built at
>   the view's size, whatever the size of the capture;
> - key focus between the timeline and the browser, and one selected call, walked with
>   `hjkl`;
> - a viewport: zoom, scroll and follow mode over the lanes and the chart, with a
>   scrollbar for a bearing, and the lanes read from a state index.
>
> The TUI is built from components under one policy (§4, UI components). Findings:
> [docs/m3-app.md](docs/m3-app.md). Still open in M3: zoom in the depth axis, which
> the flame chart bullet above asks for; time is the only axis that zooms so far.
>
> The things worth carrying forward from slice 5b-2:
>
> - **Width-dependent modes are resolved at draw time.** The model holds `Fit` or
>   `Follow`, never a start the terminal's width decides; the component turns a key into
>   an explicit `At` from what it last drew.
> - **The plain definitions earned their keep again.** Checking the chart against
>   `from_intervals` on views narrower than the capture found that a still-running call
>   was drawn past the capture's end. The lanes now have the same pair (`build` against
>   `from_events`).
> - **Measure before indexing.** A lanes rebuild was 25 ms in debug at a million calls, so
>   per-keypress zoom needed the state index; with it, 0.11 ms.
>
> The things worth carrying forward from slice 5a:
>
> - **Index once, query per frame.** Each event is matched once, as it is recorded (about
>   7 ns per event in release). On one thread at one depth calls never overlap, so a row
>   is sorted by start and by end, and a frame binary-searches it a few times per column:
>   0.6 ms at a million calls, where 4b's rebuild was 100 ms.
> - **Columns are summarised, not sampled.** A column's count of short calls is the
>   difference of two positions in a row: exact, and it can't flicker.
> - **The fast chart is tested against the slow one.** Over random scripts,
>   `FlameChart::build` must equal 4b's layout from every interval. This found a 4b bug,
>   where a return with no entry made later returns vanish.
>
> The things worth carrying forward from slice 4:
>
> - **A flame chart, not a flame graph**: one band per thread with calls, a row per
>   depth. Half-seen calls are drawn open at the cut end (`‹`, `›`), and calls shorter
>   than two columns are a dim `┇` rather than nothing.
> - **A column belongs to one call.** The first live run drew overlapping brackets until
>   a named call needed two columns and a later call gave up a shared column.
> - **Building the calls is not affordable at a million calls while recording**: 135 ms
>   in release, rebuilt on every poll. Up to about 100,000 it fits a frame. (Fixed in
>   5a by the call index.)
>
> The things worth carrying forward from slice 3:
>
> - **The thread-state poll costs the target about a quarter of what the sampler did**,
>   2.5% of a core against 9.6%, for the same thread states.
> - **Reading the symbols is an effect on a blocking thread.** It takes 123 ms for
>   115,000 functions in release and 1.2 s in debug, so it runs behind a spinner.
> - **Expensive props zoom in two stages.** The browser's rows rebuild when the filter,
>   the list or the instrumented set changes, never on a recording's 30 Hz polls.
>
> From slice 2:
>
> - **One `TimeScale` maps time to columns for both the picture and the cursor**, so a
>   column is the same nanoseconds in each. Two hand-rolled divisions disagree by one.
> - **The model stores the cursor and selection as times; `MoveCursor` carries the lane
>   width.** A resize moves nothing, and the reducer stays pure.
> - **Building the lanes per draw costs ~4.8 ms per million events in release, 85 ms in
>   debug.** Affordable at UI rate for a release build; see open question 10.
> - **The live run was done by an agent over MCP** (2026-11-13), with no one at the
>   terminal. Remote control sees glyphs, not colours, so it cannot tell waiting from
>   blocked; `tests/timeline.rs` covers the colours.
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

> **Status: done** (2026-11-11). `flambe-ipc`, `flambe serve`, `flambe mcp`, and E2E
> tests of the real binary on a live `demo-target`, over the socket and over MCP.
> Reference and reproduction: [docs/remote-control.md](docs/remote-control.md).
>
> How the sketch was settled:
>
> - **The wire format is derived, never written by hand.** There are three requests:
>   `intent`, `state` and `screen`. They speak `Intent`'s `Deserialize` and `Model`'s
>   `Serialize`, so a new key binding or a new model field reaches remote clients with no
>   change to `flambe-ipc`. The one written choice is `Capture`'s `Serialize`: a
>   summary, never the events. The price is that the format is not a stable API.
> - **`Intent` lives in `flambe-app`, and the TUI's key map returns it.** Before, "a new
>   binding is a new intent" was a convention. Now the types enforce it.
> - **No separate model view, no subscription, no handshake.** Clients poll `state`
>   against a deadline. That makes the open "version number" question moot.
> - **Headless is `flambe serve [--attach PID]`, not `attach --headless`.** An agent
>   starting Flambé does not know the pid yet.
> - **MCP is an adapter over the socket** (`flambe mcp`, on `rmcp`). An agent can drive
>   the user's TUI or a headless instance of its own.
>
> Still open: replaying intents from a file. The NDJSON intent lines are already a
> replay format; nothing reads them back.

### M4 — Close the loop

M3 lets you choose functions by name and see their calls. M4 adds the second way to
choose, from the picture itself: "this call is slow, how did we get here?"

- **Spike first: what does a stack at probe entry cost?** The call-stack tab needs the
  caller chain of an instrumented call, uninstrumented callers included. Only the probe
  can see it, at the moment it fires. The agent already walks frame-pointer chains for
  the sampler. Walking its _own_ thread inside a probe is simpler, because nothing has
  to be suspended. But M0's ~85 ns per boundary was measured with no walk, and a
  20-frame walk plus an interned stack per call could multiply it. Measure the cost per
  call against stack depth, and the drain bytes per call (open question 12). Then decide
  between a stack on every call, the first N calls per function, or a per-function
  switch. Record it in `docs/spike-call-stacks.md`.
- **Call-stack tab**, beside Symbols. For the call selected in the flame graph, it shows
  the distinct stacks that reached that function, each with how often it occurred. One
  flame-graph node can be reached several ways. Frames toggle "instrumented" with `i`,
  like rows in the browser. "Instrument this whole stack" is a batch toggle of its
  frames. The `<probe trampoline>` frame that M2 found replacing an instrumented
  function's own frame is resolved back to that function here, never shown raw.
- **Multi-select and batch toggle** in both tabs. The filter has no "select all
  matching", so a batch stays something you picked by hand. That keeps it on-thesis.
- Per-function statistics panel (calls, total, median).
- Instrumented-set management: what is currently instrumented, and its measured cost.
  Removing a function is as cheap as adding one. Both act on the live target and never
  detach, restart or relaunch it. The instrumented set is session state that changes
  as you work, not configuration fixed up front.
- The symbol browser grows to the target's dylibs and, from a live process, the
  shared-cache system libraries.

### Launch mode

Not a milestone of its own either. `flambe attach <pid>` suits a long-running process.
It does not suit a short example program or a benchmark binary that is gone before you
can type its pid. Launch mode lets Flambé start with no target and run the program
itself from a panel in the TUI. The capture then covers the program's whole lifetime.

**Why it is on-thesis.** For a short program, the loop is still the same loop. Only
"record again" changes: it becomes "run again". Before the first run you pick functions
in the symbol browser, which works with no process because it reads symbols from disk.
The run then traces them from the first instruction. After the run, the call-stack tab
suggests what to add for the next run. The browser has no "select all". If it ever
becomes a way to instrument a whole module, it is off-thesis.

**The shape of a run.**

1. `flambe` opens with no target, or `flambe launch ./bin -- args` opens with the launch
   panel already filled in. The panel holds a **launch config**: program, arguments,
   working directory and environment. It is a value in the model, as `Arc<str>` and
   `VectorSync`, and so it reaches `flambe-ipc` like any other model field.
2. A launch key starts the program **suspended**. Flambé attaches to it, installs the
   thread-state poll and the instrumented set, starts recording, and only then lets it run. Without
   the suspended start, a 50 ms program would finish before the first probe was in place.
3. The capture runs until the process exits, and it freezes on exit. `space` freezes it
   early, as it does for an attached process. Freezing early does not kill the process.
   A separate key kills it.
4. When the process has exited, the frozen capture stays up for inspection. The phase says
   the process exited, with its exit status, and that is not the same as being detached.
   Relaunch runs the same config with the same instrumented set.

**What has to be true underneath.**

- **Spawn suspended, then attach.** Frida has `spawn` / `attach` / `resume` for exactly
  this. It stops the process early enough that the agent can be injected before `main`.
  `FridaBackend::attach` documents "attach, never spawn". That rule stays true of
  attaching: launch mode is a separate constructor, and the attach path does not change.
  Spawning yourself with `POSIX_SPAWN_START_SUSPENDED` and then calling the existing
  attach is the fallback. It is likely to fail, because injecting into a process before
  dyld has initialised is the hard part that Frida's spawn path already solves.
- **The last events must not die with the process.** Events are _pulled_ over RPC from an
  agent that lives inside the target. When the target exits, whatever is still in the
  agent's ring is lost. A short program can be mostly tail. So the agent must intercept
  the exit path (`exit`, and the return from `main`), and block there until the host has
  done a final drain. A crash or `SIGKILL` cannot be intercepted that way. The capture
  must then say it is truncated, rather than look complete.
- **The instrumented set is stored by name or module + offset, never by address.** ASLR
  (address space layout randomisation) moves every module on every launch, so an address
  from the last run is wrong in the next. `FunctionSpec::Name` and
  `FunctionSpec::ModuleOffset` already exist for this. Relaunch re-resolves them against
  the new process.
- **Some functions are not loaded yet at spawn time.** Libraries the program `dlopen`s
  later are not mapped yet when it starts. A function in one of them must be held as
  _pending_ and instrumented when its module loads, not reported as a failure.
- **The target must not write to Flambé's terminal.** The TUI owns it. The child's stdin
  is `/dev/null`. Its stdout and stderr go to a pipe that Flambé captures, and the TUI
  can show it in an output pane. This is the same rule as "never write to stdout",
  applied to the target.
- **Symbols before launch come from disk.** `SymbolIndex` already reads the full Mach-O
  symbol table from files, local symbols included. So M3's symbol browser can list the
  executable's functions, and those of its on-disk dylibs, without a process. It cannot
  list system dylibs, because those live in the dyld shared cache with no file behind
  them. They become browsable once the program is running, or never, for a short program.
  That is acceptable: the functions a user is hunting are in their own binary.
- **`Phase` grows a target kind.** `Detached` already means "no target". Launching adds
  states such as `Launching`, running to exit, and `Exited { status }`. `Intent` grows
  `Launch`, `Relaunch`, `Kill` and the launch-config edits. Over remote control, a
  `Launch` intent runs an arbitrary program as the user. That is the same trust as
  `Attach`, and the socket is already `0600`.

**Slices.**

1. **Spike: spawn, run to exit, nothing lost.** Spawn `demo-target` suspended under
   Frida, instrument known functions before it runs, let it exit, and count calls
   against a known workload. This
   answers the two risks above, and it needs no UI. Write it up in
   `docs/launch-mode.md`. This can happen any time.
2. **Launch from the app.** Model, intents and effect, `flambe launch`, the launch panel,
   run-to-exit, early freeze, kill, relaunch, and the target's output captured. The
   symbol browser works before launch, from disk, and the instrumented set is installed
   before the program runs. This needs M3's browser and flame graph, so it comes after M3.
3. **Across relaunches.** The instrumented set carries over by name or module + offset,
   and functions in `dlopen`ed libraries are held as pending until their module loads.

Each slice is tested end to end over `flambe-ipc`, with a short-lived target whose
call counts are known in advance.

### M5 — Sharpening

- Save/load captures.
- **DWARF in the symbol browser**, from the `.dSYM` bundle or the object files the debug
  map points to. The symbol table is enough to list and instrument functions. DWARF adds
  grouping by source file, file and line for each row, and which functions were inlined,
  which can then be shown as visible but not instrumentable. With no DWARF, the browser
  stays a flat list of names.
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
   untested rather than solved. Sharper now that the symbol browser is the main way to
   choose. A fully inlined function is missing from the list, which is honest. A
   partly inlined one is listed, and its count is low with no warning, which is not.
   DWARF (M5) can tell the two apart.)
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
    million in a release build and 85 ms in a debug one, independent of width. The flame
    chart's calls are not (slice 4): building them sorts every instrumentation event, 23 ms
    for 100,000 calls and 135 ms for a million in release, and it reruns on every
    recording poll. Slice 5a fixed it: the recorder keeps a call index as events arrive
    (about 7 ns per event), and the chart is a query against it at the view's size,
    0.6 ms at a million calls in release. M1 made the `Arc<Capture>` half cheap: the event log is a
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
    is a shared-memory or binary drain; blocked on the crate. (**Answered 2026-11-13** by
    a shared-memory drain, which needs nothing from the crate: the host creates a POSIX
    shared-memory region, the agent writes its rings into it, and the host reads them
    where they lie. In release, 2.95M events/s with nothing dropped where the JSON drain
    carried 233k, and 14.1M kept of 15M at the test target's maximum. The limit is now
    ring size against the drain interval, i.e. memory in the target. See
    `docs/spike-shared-memory.md`.)

New questions raised by launch mode:

13. **Can Frida spawn a target unprivileged and keep M0's guarantees?** That means a
    probe in place before `main`, the thread-state poll working from the first instruction, and no
    entitlements beyond those an attach needs. (**open** — the launch-mode spike.)
14. **How long does a spawn take before the program's first instruction?** If injecting
    the agent costs hundreds of milliseconds, then for a short program it dwarfs the run.
    It is not part of the capture, but it is part of the loop's latency. (**open**.)
15. **Can the agent hold the process at exit until the host has drained it**, and does
    that hold up for a program that calls `_exit` directly or exits from another thread?
    (**open** — the launch-mode spike.)
16. ~~What does a capture of a 5 ms program look like?~~ **Answered by the 2026-11-13
    direction change.** The worry was that 1 kHz sampling gives about five samples per
    thread. No view draws samples now, and instrumented calls are exact however short
    the run. A 5 ms program's capture is its traced calls, complete. Merging runs may
    still be wanted for statistics, but it is no longer needed to see anything.

New questions raised by the instrumented-only views:

17. **What does a stack at probe entry cost, and how many can the drain carry?** The
    call-stack tab depends on it. (**open** — M4's first spike.)
18. **What does the flame graph show for a call that is still open when the window
    ends**, or that started before it? M2 carries these as half-seen intervals in
    Gecko. The flame graph needs a drawing for them that does not look like a complete
    call. (**Answered**, M3 slice 4: `intervals` keeps them at their true depth, and the
    chart draws them open at the cut end, `‹` for one that began before the capture and
    `›` for one that had not returned. A return with no entry no longer leaves that
    call's children a level too shallow.)
19. **How is the flame chart's thread chosen?** The lanes have a cursor in time but no
    thread selection yet. Up and down in the lanes could focus a thread, but the browser
    uses them too while it has focus. Alternatively the chart could stack a band per
    thread. (**Answered**, M3 slice 4: a band per thread that made calls, in the lanes'
    order, with no focus model. A focused thread can come with call selection in M4 if
    the bands run out of room.)
20. **How does the user keep their bearings when zoomed?** Settled (2026-11-13): the
    viewport (start, nanoseconds per column) lives in the model, which also settles the
    zoom half of question 10. Since 5b-1 (2026-11-14) a selection is one call, not a
    range of time, so "zoom to selection" is "fit the selected call" and keeps it, and
    the keys are vim-style (PLAN.md M3). (**Answered**, M3 5b-2: the bottom border is a
    scrollbar over the whole capture, and the lanes' title gives the range shown.)
21. **Where does Flambé's configuration live, and what goes in it first?** The default
    zoom, whether follow mode starts on, and the key bindings are the first settings.
    Candidates:
    `~/.config/flambe/` (what terminal tools usually use) or
    `~/Library/Application Support/flambe/` (the macOS convention). Until it exists,
    defaults are constants. (**open**.)

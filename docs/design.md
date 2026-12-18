# Flambé — Design

This is the design: what Flambé is, what it is not, how it is built and why. It says
what is true of the design now. It does not say what is done or what is next:

- **What is planned and open** is on GitHub: the
  [issues](https://github.com/BenLeadbetter/flambe/issues) and the
  [Flambé Roadmap](https://github.com/users/BenLeadbetter/projects/1) project. That is
  the source of truth for features, bugs and open design questions.
- **What each finished milestone built, measured and found** is in the other files in
  this folder, linked from [§6](#6-milestones).

When a design question is settled, the answer is recorded here and in the issue that
asked it.

**The views show instrumented calls only.** Sampled stacks feed no view (a direction
change made on 2026-11-13). Milestone write-ups from before that date still describe a
stack sampler, because they describe what was built.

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

## 3. The risk that decided the project

Everything interesting depends on one question:

> **Can we obtain exact function entry/exit events for a chosen subset of functions in
> an already-running Mach process, on current macOS, under normal developer
> permissions, without relaunching or recompiling the target?**

If yes, the rest is a (large but ordinary) UI and data-modelling project. If no, there is
no Flambé: every view is built from instrumented calls.

The viability spike (M0) answered **yes** before any TUI code was written: Frida does it
unprivileged, with SIP enabled, on Apple Silicon. Evidence and limits:
[spike-instrumentation.md](spike-instrumentation.md).

Launching a target under Flambé (launch mode, see [§6](#6-milestones)) does not change
this premise. It is a second way in, for programs that exit before you could attach to
them. Attaching is still the first-class case, and nothing in the loop may _require_ a
relaunch.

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

**Outcome.** Frida is the backend. DTrace fails without `sudo`, but under `sudo` it
reaches hardened-runtime targets Frida cannot, so it has a place as a privileged
secondary ([#27](https://github.com/BenLeadbetter/flambe/issues/27)). Both stay behind one trait.

### Constraints the backend imposes

Measured in the spike; see [spike-instrumentation.md](spike-instrumentation.md) for the
evidence.

- Probe bodies are **compiled C** (Frida `CModule`), never JavaScript callbacks: a JS
  probe costs ~20× more and puts the profile in reach of lying.
- Events are **pulled**, not pushed: the `frida` crate's streaming message path is
  unsound in 0.17.2 (it hands the callback a mistyped pointer). Do not shape the trait
  around pushed messages until that is fixed or bypassed. The host drains rings the
  agent writes in shared memory (Q12, [§9](#9-questions)).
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

## 4. Architecture

```
                            flambe                    the binary: composes the store, CLI, logging
                 ┌────────────┴────────────┐
             flambe-tui                flambe-app     ratatui + crossterm │ uniflow store · tokio
     its own model, wraps app's            │          acquisition driven as an Effect
     reducer; Reader<Props> down,  flambe-acquisition sessions · backends · symbols · formats
     Context<Request> up                   │          behind the Backend trait
                 └────────────┬────────────┘
                         flambe-core                  the values: capture model, model, intents
```

The **profile model** is the load-bearing abstraction, and the design rule is:

> Every event lands on one timeline, on one clock. The views draw only what the user
> chose to instrument.

(The event model below still carries `Sample`, for Gecko import and export. The live
backend does not produce it, and no view draws it.)

```rust
struct Event {
    timestamp: Nanos,
    thread: ThreadId,
    cpu: Option<CoreId>,
    kind: EventKind,
}

enum EventKind {
    Sample(StackId),          // statistical; imported, never drawn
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
flambe-core         The values every other crate speaks in: the capture and event
                    model (with the `Recorder` that writes it) and the pure
                    projections over it (window, call matching, lanes, flame chart,
                    call stacks), the application's model, and the intents that
                    change it. Plain old data, rpds and Arc; no behaviour that needs
                    a service.
flambe-acquisition   Backend trait + Frida / DTrace implementations. Sessions,
                    symbolication, the call tree, and the formats that carry a
                    capture (Gecko import/export, on-disk).
flambe-app          The application proper: tokio runtime, the reducer over
                    flambe-core's model, acquisition driven as a side effect.
flambe-tui          ratatui/crossterm frontend, including the zoomable flamegraph
                    widget. Knows only flambe-core: its own model (focus, the tab
                    shown, text being typed) and a reducer that wraps whatever
                    reducer it is given over flambe-core's model.
flambe-remote       Remote control of a running store: intents in, the model and
                    screen text out, over a Unix socket. See "Remote control"
                    under the milestones.
flambe              The binary: CLI parsing, logging setup, wiring; `serve`
                    (headless) and `mcp` (an MCP server over flambe-remote).
```

The split that _matters_ is `app` from `tui`. It is what lets the application model be
tested without a terminal, and what a future GUI would reuse. Neither depends on the
other: both depend on `flambe-core`, and the binary composes them into one store (§
[UI components](#ui-components)). State a UI alone cares about (which pane has the keys,
the tab shown, text half typed) is the TUI's, not the application's, so a GUI would not
inherit it.

Note the crate name is spelt `flambe-acquisition` on disk today, missing the second `c`
([#25](https://github.com/BenLeadbetter/flambe/issues/25)).

The capture model living in `flambe-core` does **not** relax the rule that nothing above
`flambe-acquisition` knows which backend produced an event. The backends stay private to
that crate; only the `Backend` trait is public, and a capture carries no backend type.

### Application model

`flambe-app` is a [uniflow](https://github.com/BenLeadbetter/uniflow) store — Redux/Elm
by way of lager — on a multi-threaded tokio runtime. Its model and intents are
`flambe-core`'s; its actions, reducer, effects and `Deps` are its own.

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
- **The TUI's contract is `Reader<T>` down and `Context<Request>` up**, nothing more. A
  widget takes readers and a context, so it can be driven from a plain `State` in tests.

### The reducer boundary

This is where the redux model and the hot path meet, and getting it wrong would be
expensive to undo.

> **The reducer runs at UI rate. It never runs at event rate.**

Thread states arrive at ~1 kHz per thread and instrumentation events far faster — M0 measured a
Frida probe at ~85 ns, so a busy function can produce millions of events per second. A
pure reducer over persistent structures cannot see those, and must not try.

- Events are accumulated **inside `flambe-acquisition`**, on its own threads, in interned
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

That applies to every crate, `flambe-acquisition` included. A lower crate that reaches for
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

**How it is enforced.** `flambe-core/tests/value_semantics.rs` counts real
allocations through a wrapping global allocator and asserts that cloning a `Capture`
performs **zero**. Adding a `String` or a `Vec` anywhere inside a capture fails it. The
same file asserts the trait bounds the store needs (`Clone + Send + Sync`), that the
event-path types are `Copy`, and — with a compile-time probe — that `EventLog` and
`Tables` still have _no_ `PartialEq`, so nobody can write the deep comparison by
accident. `flambe-acquisition/tests/value_semantics.rs` asserts the same bounds of the
acquisition types that can reach the store.

**What this bought in M1, concretely.** The interning tables were `HashMap`s. Because a
capture is published by sharing its tables behind an `Arc`, the first interning after
every snapshot hit `Arc::make_mut` and deep-cloned the entire table — a cost proportional
to the number of distinct functions and stacks, paid at UI rate, growing for the whole
life of a capture. With persistent tables that clone is seven reference counts, one per
structure in the table. The
convention was not a tax here; it removed a real leak.

### UI components

Every piece of the TUI is a **component** (`flambe_tui::Component`, policy in
[crates/flambe-tui/README.md](../crates/flambe-tui/README.md)). It meets the rest of the
program at two uniflow types only, and a component never sees the model or the store:

- **props going down**: the `Reader` of its props it is mounted on, holding stored
  values (`Arc`, `rpds`), the types in them `flambe-core`'s. The props form a tree:
  the binary selects the root's from the store's state
  (`crates/flambe/src/select.rs`, the one place that knows both the app and the UI;
  `flambe-app` knows no UI), and a composite (the shell, the tab area) mounts each
  child on a zoom of its own;
- **its own action enum going up**: mapped onto a `flambe_tui::Request` (an
  application `Intent`, or one of the TUI's own) with `Context::map`, so a component
  can ask for nothing a remote client cannot.

**The composed store.** The TUI keeps its own state (the pane with the keys, the tab
shown, whether the filter is being typed, the launch panel's draft) in its own model,
changed by its own intents. Its reducer (`flambe_tui::store::wrap`) wraps the
application's with `uniflow::StoreBuilder::wrap`: the store holds a `flambe_tui::State`
(the application's model and the TUI's, side by side), an application action passes
through to the application's reducer with its effects, and a TUI intent changes only
the TUI's model. The one crossing is finishing a launch-panel edit, which the TUI hands
to the application as the intent `SetLaunchField`, keeping the text if the application
refused it. The binary builds the store and maps a `Request` onto it.

Key handling and drawing are pure functions of the props. So every component is
tested exhaustively from a props value, mounted on a `uniflow::State` of props with its
intents recorded, with no store or backend, and benchmarked the same way
(`crates/flambe-tui/benches/components.rs`). E2E tests over the
socket then assert on the model, not the screen. Props are rebuilt only when a part of
the model they are built from changes, so a 30 Hz recording poll rebuilds only the
props that show the capture. The model is a shared value (`Model = Arc<ModelInner>`):
a copy is one reference count, and the reducer changes it by copy on write.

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

Flambé reads and writes Gecko profiles, the Firefox Profiler's processed format
([m2-profile-model.md](m2-profile-model.md)). That gives interoperability and an escape
hatch:

```
record → flambe model → TUI
                     └→ "Open in Firefox Profiler"
```

The TUI is optimised for the fast investigation loop; the Firefox Profiler stays
available for the big polished visualisation. Instrumented calls ride as interval
**markers**. They are faithful and expensive (98 bytes per call), so Gecko is the
interchange format, not the save format.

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
- **Text moves through the clipboard.** A paste goes into the launch field or the filter
  being typed into, whole and as one line (bracketed paste). `y` copies the selected
  launch field, or the selected function's name in the browser, with `pbcopy`.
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
flambe instrument  # add/remove a function in a running session's instrumented set (via flambe-remote)
flambe export      # emit a Gecko profile
```

This is the intended vocabulary, not a list of what exists: `flambe --help` says what
is built. A GUI is not ruled out later, but the TUI is the product.

### The timeline

The thread lanes and the flame chart are one component on one time axis. How each part
was built and measured is in [m3-app.md](m3-app.md); the rules are these.

**It is a time-ordered flame chart, aligned with the lanes.** The x axis is time, not
share of total, so the same function called twice is drawn twice where it ran, and
identical stacks are not merged. That is what lets it sit under the thread lanes on
the same scale. What keeps the two aligned:

- **Same clock.** Both come from one capture, on one canonical clock
  (`CLOCK_UPTIME_RAW`, `clock.rs`): the thread-state poll and the probes both run in
  the agent. Nothing needs converting.
- **One component.** The lanes, the flame chart and the time axis are frameless
  modules of one `Timeline` component. It works out the
  track once (a fixed-width label gutter, then the rest) and hands it to every module,
  then paints the selected call over all of them in one overlay pass: reversed in
  the chart, its span shaded through the lanes and marked on the axis. No module can
  disagree about which column an instant is in. A fixed gutter, not the longest
  label's width, so a thread appearing mid-recording cannot move the axis.
- **Same range, from the model.** The time range, zoom and scroll
  state are model state read through the component's `Reader`; the width is layout.
  No shared scale object: the zoom and scroll intents need the range in the
  reducer too.
- **Granular props.** The chart's projection is the expensive part. The component's
  props are zoomed from its inputs (the capture `Arc`, the viewport, the selection,
  the focus) and change only when one does, and the chart is cached on its key under
  the selection's overlay, so a browser keystroke costs no rebuild.
- **Sub-column calls.** At 100 columns over a 3 s capture a column is 30 ms, and most
  calls are narrower. A column that holds calls must still show something at that
  depth (a "several calls" glyph), or the chart claims nothing ran. Zoom is the way in.
- **Calls cut by the range** draw open-ended at the edge.
- **Which thread.** A flame chart is one thread's calls; the lanes show every thread.
  So the chart stacks a band per thread that made calls, in the lanes' order.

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

**Time zoom and scroll are shared by the lanes and the chart.** A column is a fixed span
of time, so a resize shows more or less time rather than stretching what is there.

- **A viewport in the model** (`flambe_core::viewport`): `Fit` (the whole capture),
  `Follow` (the newest time) or `At` a start, each with a zoom as a `Duration` per
  column. Modes that need the terminal's width are resolved when drawn, so the model
  never holds layout. A key works out the new place from the last draw and asks for it
  explicitly, so a remote client can ask for the same.
- **Columns on a fixed grid.** Column boundaries fall on whole multiples of the zoom
  from the capture's start, and scrolling moves by whole columns. Nothing is re-bucketed
  by scrolling or by the capture growing, so the lanes do not flicker.
- **Zoom in steps** (1, 2 or 5 of a power of ten), so "one column is 20 ms" stays a
  round number.
- **Follow mode.** A recording follows the newest time, like `tail -f`. Scrolling by
  hand leaves it. A freeze fits the whole capture.
- **A bearing.** The bottom border is a scrollbar over the whole capture, and the lanes'
  title gives the range shown.
- **Index once, query per frame.** The recorder keeps a call index and a state index as
  events arrive. A frame is a query against them at the view's size, so a zoom or a
  scroll costs the view's contents and not the capture's events.

**Key focus and one selected call.** A selection is one _call_, not a range of time: the
loop needs a call. The focused pane's frame is highlighted and the key bar lists its
keys. The selected call is what the call-stack tab shows the callers of, and what zoom is
anchored on.

## 6. Milestones

The order in which the design was, and is being, attacked. Status lives on GitHub, not
here: each unfinished milestone is a
[GitHub milestone](https://github.com/BenLeadbetter/flambe/milestones) holding its issues.

| Milestone                                  | What it is                                                                                                                                              | Where                                                                                                                                          |
| ------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------- |
| **M0 — Viability spike**                   | Can a backend give exact entry/exit events for chosen functions in a running process? Yes: Frida.                                                       | [spike-instrumentation.md](spike-instrumentation.md)                                                                                           |
| **M1 — Acquisition layer**                 | The `Backend` trait, the Frida backend, symbolication, the event path.                                                                                  | [m1-acquisition.md](m1-acquisition.md), [acquisition-threading.md](acquisition-threading.md), [spike-shared-memory.md](spike-shared-memory.md) |
| **M2 — Profile model and Gecko interop**   | The event stream, interning, projections over a `Window`, Gecko import and export.                                                                      | [m2-profile-model.md](m2-profile-model.md)                                                                                                     |
| **M3 — The application model and the TUI** | The store, thread lanes, the symbol browser, the flame chart, the viewport.                                                                             | [m3-app.md](m3-app.md), GitHub milestone "M3 — App and TUI"                                                                                    |
| **Remote control**                         | `flambe-remote`, `flambe serve`, `flambe mcp`: drive and observe Flambé with no terminal.                                                               | [remote-control.md](remote-control.md)                                                                                                         |
| **M4 — Close the loop**                    | The second way to choose: the call-stack tab, from stacks captured at probe entry. Batch toggles, statistics, managing the instrumented set.            | [m4-loop.md](m4-loop.md), [spike-call-stacks.md](spike-call-stacks.md), GitHub milestone "M4 — Close the loop"                                 |
| **Launch mode**                            | Run a short-lived program under Flambé so the capture covers its whole lifetime. Not a milestone in the sequence; it can be done at any point after M3. | [launch-mode.md](launch-mode.md), GitHub milestone "Launch mode"                                                                               |
| **M5 — Sharpening**                        | Save and load, DWARF in the symbol browser, "Open in Firefox Profiler", the cooperative path, configuration.                                            | GitHub milestone "M5 — Sharpening"                                                                                                             |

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

## 9. Questions

Design questions are numbered, and code and docs cite them as "Q12". The numbers are
kept. A question that is still open is a GitHub issue labelled `question` or `spike`,
and new questions are filed there, not added here. When one is settled, its answer is
recorded below.

### Settled

- **Q1.** **Is DTrace's `pid` provider enough under normal permissions, or is Frida
  mandatory?** Frida is mandatory: DTrace fails without `sudo`. Under `sudo` it reaches
  hardened-runtime targets carrying only `get-task-allow`, which Frida cannot, so the
  two are complementary. [spike-instrumentation.md](spike-instrumentation.md)
- **Q2.** **What does instrumentation cost per event?** Per boundary: ~85 ns with a compiled-C
  Frida probe, ~648 ns with DTrace, ~1.9 µs with a Frida JavaScript callback. The
  budget is a call _rate_ per function (about 59k calls/s for 1% overhead with the C
  probe), not a count of functions. [spike-instrumentation.md](spike-instrumentation.md)
- **Q3.** **Can Gecko carry instrumentation faithfully?** Yes, as interval markers, with a
  private `meta.flambe` key restoring most of what standard Gecko loses. Size is the
  problem: 98 bytes per call, 2.0× the in-memory cost. Gecko is the interchange format;
  save/load needs a native one. [m2-profile-model.md](m2-profile-model.md)
- **Q4.** **Hardened-runtime and notarised targets?** The user must be able to sign the target
  with `com.apple.security.get-task-allow` and
  `com.apple.security.cs.allow-unsigned-executable-memory`. Non-hardened targets need
  nothing. A notarised third-party app is out of reach without `sudo`.
  [spike-instrumentation.md](spike-instrumentation.md)
- **Q5.** **Consume `samply`, shell out to it, or reimplement the sampler?** None: the sampler
  rode in the Frida agent, so it shared the probes' clock and thread identity by
  construction. It has since been replaced by a thread-state poll in the same agent.
  [m1-acquisition.md](m1-acquisition.md), [m3-app.md](m3-app.md)
- **Q8.** **`uniflow`: path, git or published?** Published; the workspace depends on it
  from crates.io.
- **Q9.** **Which `tracing` → unified-log bridge?** `tracing-oslog`, and it behaves under
  a TUI that owns the terminal. [m3-app.md](m3-app.md)
- **Q10.** **Does a frozen capture stay one `Arc<Capture>`, or does the model hold a window into
  it?** Both: the capture is one value compared by identity, a `Window` and a
  viewport are values in the model, and projections compare by provenance
  `(capture, generation, window)`. Per-frame cost is met by indexes the recorder keeps
  as events arrive. [m2-profile-model.md](m2-profile-model.md), [m3-app.md](m3-app.md)
- **Q12.** **The drain crossed RPC as JSON, at ~230k events/s.** Replaced by a
  shared-memory drain: the agent writes its rings into memory the host reads where it
  lies. Several million events/s in release with nothing dropped; the limit is now ring
  size against the drain interval. [spike-shared-memory.md](spike-shared-memory.md)
- **Q13.** **Can Frida spawn a target unprivileged and keep the attach guarantees?** Yes.
  Spawned suspended, it is instrumented and polled before `main`, and its capture holds
  every call it made. No `sudo`, SIP enabled, and nothing beyond the attach's
  permissions. [launch-mode.md](launch-mode.md)
- **Q14.** **How long before a launched program's first instruction?** About 150 ms,
  almost all of it injecting the agent, the same cost as an attach. None of it is in the
  capture. [launch-mode.md](launch-mode.md)
- **Q15.** **Can the agent hold the process at exit until the host has drained it?** Not
  needed for the counts: the shared rings outlive the process, so `exit`, `_exit`,
  `abort` and `SIGKILL` all lose nothing. A hold was not built. It would still buy thread
  names, the RPC fallback, and the last calls of threads working through another
  thread's `exit` ([#16](https://github.com/BenLeadbetter/flambe/issues/16)).
  [launch-mode.md](launch-mode.md)
- **Q16.** **What does a capture of a 5 ms program look like?** Its traced calls,
  complete. The worry was too few samples; no view draws samples.
- **Q17.** **What does a stack at probe entry cost?** About 33 ns per call at depth 20
  with the probe compiled ahead of time (+25% on the probe), and no extra drain bytes
  once a stack has been seen: interned per thread, walked only up to the nearest
  instrumented caller. A stack on every call, not the first N or a per-function switch.
  Under tcc it costs +115%, and the switch would be the fallback. The probe that shipped
  stays under tcc but runs its walk as assembly the host copies in, at about 0.5 ns a
  frame, so no switch was needed.
  [spike-call-stacks.md](spike-call-stacks.md),
  [m1-acquisition.md](m1-acquisition.md#the-walk-in-assembly-issue-35)
- **Q18.** **What does the chart show for a call cut by the capture?** It is kept at its
  true depth and drawn open at the cut end: `‹` began before the capture, `›` had not
  returned. [m3-app.md](m3-app.md)
- **Q19.** **How is the flame chart's thread chosen?** It is not: the chart draws a band
  per thread that made calls, in the lanes' order. [m3-app.md](m3-app.md)
- **Q20.** **How does the user keep their bearings when zoomed?** The viewport lives in
  the model; the bottom border is a scrollbar over the whole capture and the lanes'
  title gives the range shown. [m3-app.md](m3-app.md)

### Open, on GitHub

| Question                                                       | Issue                                                    |
| -------------------------------------------------------------- | -------------------------------------------------------- |
| Q6. What is shown for an inlined or partly inlined function?   | [#11](https://github.com/BenLeadbetter/flambe/issues/11) |
| Q7. Does the picture hold at scale?                            | [#12](https://github.com/BenLeadbetter/flambe/issues/12) |
| Q11. Pointer authentication codes on arm64e                    | [#30](https://github.com/BenLeadbetter/flambe/issues/30) |
| Q21. Where does configuration live, and what goes in it first? | [#23](https://github.com/BenLeadbetter/flambe/issues/23) |

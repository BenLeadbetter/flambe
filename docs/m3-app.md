# M3 — the application model and the TUI

M3 is built in four slices, newest first below:

1. the store, the binary and a bare shell;
2. thread lanes with a time selection;
3. the thread-state poll, the UI component policy and the symbol browser;
4. the flame graph of instrumented calls.

# Slice 4 — the flame graph of instrumented calls

Status: **in progress**. The flame graph does not exist yet; this is the ground it
stands on.

## 4a: one timeline

The thread lanes and the flame graph share a horizontal time scale, so they are one
component, `flambe_tui::timeline::Timeline`, built from three frameless modules:

| Where                         | What                                                                                                                         | Tested by           |
| ----------------------------- | ---------------------------------------------------------------------------------------------------------------------------- | ------------------- |
| `flambe-tui::timeline`        | the geometry (a fixed 17-column gutter, then the track), the keys, and the overlay pass that paints the cursor and selection | `tests/timeline.rs` |
| `flambe-tui::timeline::lanes` | one row per thread, run state across the track                                                                               | `tests/timeline.rs` |
| `flambe-tui::timeline::flame` | the flame graph's slot: counts of the instrumented set and its calls                                                         | `tests/timeline.rs` |
| `flambe-tui::timeline::axis`  | the ruler (`^` or `<-->`), the info line, the border against the footer                                                      | `tests/timeline.rs` |

The symbol browser moved to a full-height column on the right, out of the way of the
time axis.

- **One geometry, one overlay.** The component works the track out once and hands it
  to every module, then paints the cursor (reversed) and the selection (shaded) over
  the lanes and the flame graph in one pass. Only the style changes, so what is under
  the cursor shows through. The cursor reads as one vertical line, pointed at by the
  axis's `^` below.
- **A fixed gutter.** Not the longest label's width: a thread with a long name
  appearing mid-recording would otherwise shift the time axis.
- **No shared scale object.** The range is model state; the width is layout the
  component derives. Zoom and scroll state will be model state too, read through the
  component's `Reader` (PLAN.md, M3, time zoom).

# Slice 3 — the thread-state poll, UI components and the symbol browser

Status: **done** (2026-11-13). Three commits: 3a the poll, 3b the component policy,
3c the browser.

Reproduce:

```sh
cargo test                                   # everything, including the live E2E below
just run-example --sleeper                   # prints pid=<N>
just run attach <N>                          # /, type a name, enter, i, space, wait, space
```

## 3a: the thread-state poll

The views draw instrumented calls only (PLAN.md, the 2026-11-13 direction change), so
nothing needs sampled stacks any more. The thread lanes only ever used the run state the
sampler read before suspending a thread. The agent's sampler is now a poll:
`task_threads`, then `thread_info` per thread, at 1 kHz. It writes a 16-byte
`{ts, thread, state}` record and never suspends a thread or walks a stack.

- The Frida backend emits `RawEvent::ThreadState`, which ingest already turned into a
  `ThreadSwitch`. It emits no `RawEvent::Sample`. `EventKind::Sample`, `CallTree` and
  Gecko import/export stay, for offline profiles.
- `set_sampling_enabled`/`set_sampling_interval` are now `set_polling_enabled`/
  `set_poll_interval`. `Capabilities::sampling` is `thread_states`, and
  `SchedulingFidelity::Sampled` is `Polled`.
- The header no longer shows a sample count. It would always read 0.
- The live tests that checked the unwinder were removed with it. The timeline test now
  checks thread states against instrumentation. A new test pins the run state the poll
  reads for a spinning thread, and another checks host-side symbol resolution, which
  the unwinder test used to cover.

**What the poll costs the target.** `demo-target --sleeper` (three user threads), debug
build, `flambe serve` attached. The per-thread CPU time of the target (`ps -M`) was
read over 5 s attached and idle, then 5 s recording. The difference is in the agent's
threads, which are the poller and Frida's drain. Three runs of each, alternated:

| Agent                         | Agent CPU while recording, per 5 s | Thread states recorded |
| ----------------------------- | ---------------------------------- | ---------------------- |
| M1 sampler (suspend and walk) | 0.47–0.49 s (≈ 9.6% of one core)   | 17,775–17,805          |
| thread-state poll             | 0.12–0.13 s (≈ 2.5% of one core)   | 17,979–18,036          |

Same rate, same lanes, a quarter of the cost. The sleeper-lane E2E test
(`the_lanes_show_a_sleeping_thread_and_select_whole_columns`) passed unchanged on the
poll. That is the evidence the poll reads run state as the sampler did.

## 3b: the UI component policy

Every piece of the TUI is now a `Component` (`crates/flambe-tui/src/component.rs`).
The policy and its testing rules are in
[crates/flambe-tui/README.md](../crates/flambe-tui/README.md) and the `ui-components`
skill.

- **What moved.** The header, the thread lanes (including the body text shown before
  there is a capture), the notice line and the key bar are components. `keys.rs` and
  its `action_for` are gone. Each component's `on_key` handles its own keys, and the
  `Shell` offers a key to the lanes, then the key bar. A key release never reaches a
  component.
- **One drawing path.** `shell::draw`, which remote control's `screen` uses, calls the
  same `props` and `render` functions as the mounted shell. A test checks that the two
  drawings are identical.
- **Layout state is a component's `View`.** The lanes' width, which `MoveCursor` needs,
  moved from a `Cell` on the shell into the lanes component's `View`.
- **Tests are per component** (`tests/header.rs`, `keybar.rs`, `lanes.rs`,
  `notice.rs`), each from props alone. The header later became the footer's status line
  (`status.rs`), one row above the key bar, with the dropped-events warning on the same
  row. `tests/shell.rs` keeps the layout, the key
  routing and the single uniflow glue test.

## 3c: the symbol browser

The first way to choose what to instrument (PLAN.md §5). A filterable list of every
function in the target's executable, with `X` beside the instrumented ones. `i` adds
or removes the selected function on the live target.

| Where                               | What                                                                                  | Tested by                                                          |
| ----------------------------------- | ------------------------------------------------------------------------------------- | ------------------------------------------------------------------ |
| `flambe_aquisition::read_functions` | a module's functions from its Mach-O on disk, demangled, deduplicated, sorted         | `FunctionList`'s doctest, `tests/acquisition.rs` (live)            |
| `Session::main_module`              | the executable, as the backend reports it                                             | `tests/acquisition.rs` (live)                                      |
| `flambe-app`                        | `Functions`, `Browser`, the instrumented set; their intents, reducer arms and effects | `tests/reducer.rs`, `tests/store.rs`, `browser::visible`'s doctest |
| `flambe-tui::browser`               | the browser component, with its two-stage zoom                                        | `tests/browser.rs`                                                 |
| `flambe-tui::timeline::flame`       | the flame graph's slot until slice 4: counts of the instrumented set and its calls    | `tests/timeline.rs`                                                |
| `remote.rs`                         | filter, instrument, record, uninstrument, record, against the demo target             | `a_function_chosen_in_the_browser_is_traced_until_it_is_taken_out` |

**Design decisions worth carrying forward:**

- **Reading the symbols is an effect on a blocking thread, not a session call.**
  `Acquisition::main_module` only names the executable. The read and demangle go
  through a `FunctionSource` service in `Deps`, on `spawn_blocking`, so they stall
  neither the acquisition thread's polls nor a tokio worker. Tests swap in a fixed list.
  Launch mode can use the same function to read symbols before a launch.
- **A `FunctionList` compares by identity.** Its `PartialEq` is `Arc::ptr_eq`, so the
  model's `==` never walks 100,000 names, and it serialises as `{module, count}`.
- **The selection is an address.** It survives the filter changing around it. When the
  filter hides it, the reducer moves it to the first function shown.
- **Browser actions name their function.** `on_key` resolves the selected row against
  the props, so `i` dispatches `Instrument { address }`. Remote control drives the same
  intents, and the E2E test does.
- **Probes are pending until the target answers.** The instrumented set maps an
  address to `Adding`, `On(probe)` or `Removing(probe)`. The browser shows `+` and `-`
  for the pending ones, and `i` does nothing to a function whose change is in flight.
  Losing the target forgets the functions and the probes, but keeps the filter.
- **While the filter is being edited, the browser gets every key first.** So `q`,
  `space` and `/` are text, while `ctrl-c` still quits.

**How big the list gets.** Measured on Flambé's own debug binary, 115,227 functions:

| Build   | read and demangle | build rows, no filter | build rows, filtered |
| ------- | ----------------- | --------------------- | -------------------- |
| release | 123 ms            | 5 ms                  | 8–10 ms              |
| debug   | 1.2 s             | 44 ms                 | 150–157 ms           |

The demo target has 838 functions, read in 9 ms in debug.

- **The spinner earns its place.** A second and more of reading in a debug build is
  long enough to need one.
- **Filtering is instant in release but laggy in debug,** at ~150 ms a keystroke on a
  binary this size. The rows rebuild only when the filter, the list or the
  instrumented set changes (the two-stage zoom), never on a recording's polls. If debug
  typing bites, the fix is to lower-case the names once at read time.
- Measured with a throwaway test, not kept, as for the lanes.

**Seen, not done:**

- The text `screen` cannot show the selected row or the filter's cursor. Both are a
  modifier (`REVERSED`), which `tests/browser.rs` checks.
- **Not checked live:** the spinner animating in a real terminal (`Shell::animating`
  adds a frame tick while symbols load), and key delivery while editing a filter.

# Slice 2 — thread lanes and the time selection

Status: **done** (2026-11-13). Tests passed on 2026-11-10; the live run was on 2026-11-13, over MCP.

Reproduce:

```sh
cargo test                                   # everything below except the live run
just run-example --sleeper                   # prints pid=<N>; a third thread blocks half the time
just run attach <N>                          # space, wait, space, then ← → and shift+← →
```

The live run below was driven through `flambe mcp` instead of a terminal; the same
intents work there (see [remote-control.md](remote-control.md)).

## What exists

| Where                      | What                                                                           | Tested by                                       |
| -------------------------- | ------------------------------------------------------------------------------ | ----------------------------------------------- |
| `flambe_aquisition::lanes` | `TimeScale` (time ↔ columns) and `Lanes::build`, the per-thread run-state grid | `tests/projections.rs`, the module's unit tests |
| `flambe-app`               | `Model::cursor`/`anchor`, `Action::MoveCursor`/`ClearSelection`                | `tests/reducer.rs`                              |
| `flambe-tui::timeline`     | the lanes, the ruler and the info line, now one `Timeline` component           | `tests/timeline.rs`                             |
| `flambe-tui::keys`         | `←`/`→` (or `h`/`l`) move, with shift (or `H`/`L`) select, `esc` clears        | `tests/shell.rs`                                |
| `demo-target --sleeper`    | a third thread, 200 ms working then 200 ms asleep                              | the live run                                    |

`testing::Scripted` gained `SampleIn`, a sample taken in a chosen `RunState`. `Sample`
is always `Running`, so nothing above the backend could be tested against waiting threads.

## What the lanes show

One row per thread of the user's program (agent threads are left out, as in
`Window::all()`), laid across the whole capture. Each column counts the `ThreadSwitch`
observations that fell in it:

- **Glyph** is how much of the column was on a core: `█` all of it, `▓` at least half,
  `▒` some, `░` none. **Blank** is no observations, which is not the same as waiting.
- **Colour** is the state seen most often: green running, blue waiting, red
  uninterruptible, magenta halted. A tie goes to running.

The lanes are always drawn over the whole capture, never zoomed into the selection: they
are the overview the selection is made in.

## Design decisions worth carrying forward

**One `TimeScale` for drawing and for the cursor.** The projection buckets events with
`TimeScale::column_of`, and the reducer moves the cursor with `TimeScale::start_of`.
`start_of` rounds up, so `column_of(start_of(c)) == c` for every column; with two
hand-rolled divisions a cursor would sometimes be drawn one column left of where it was
moved to. A unit test checks the round trip at awkward widths.

**The model stores times; the action carries the width.**

- `Model::cursor` and `Model::anchor` are nanoseconds on the capture clock, so a resize
  does not move what the user pointed at.
- `MoveCursor { by, columns, extend }` carries the lane width the key was pressed
  against. "One column" is a span of time only once the width is known, and the width is
  the terminal's business. The reducer stays pure and the action replays exactly.
- The `Shell` remembers the width from its last draw (a `Cell<u16>`, layout rather than
  model state) and passes it to `action_for`.

**A selection is whole columns.** Its window runs from the start of the anchor's column
to the _end_ of the cursor's column, so the column under the cursor is in it, and the
last column ends exactly at the capture's end.

**The cursor only moves over a frozen capture.** While recording, the span grows every
poll, so a column is a different time on every frame and the cursor would drift under
the user. A new recording forgets the cursor and the selection with the old window.

**Lanes are built at draw time, not stored.** `Lanes` is a small value (threads ×
columns) with `rpds` storage and a real `PartialEq`, so it _could_ live in the model, but
nothing needs it to yet.

## Open question 10: is a projection per frame affordable?

**For the lanes, yes, in a release build.** Building them from a 60 s capture of 8
threads at 1 kHz (960,000 events), over 20 runs:

| Build   | 80 columns p50 | 200 columns p50 |
| ------- | -------------- | --------------- |
| release | 4.7 ms         | 4.8 ms          |
| debug   | 85 ms          | 85 ms           |

- The cost is one pass over the events, linear in capture length and independent of
  width. Release stays inside the 33 ms frame up to roughly 6 M events.
- A redraw only happens when the model changes, so over a frozen capture this is paid
  once per keypress.
- **Debug builds are 18× slower**, and `just run` is a debug build. Moving the cursor
  over a long capture will feel laggy there. If that bites before the flame graph lands,
  the fix is a memo in the view keyed on `(capture id, generation, columns)`; it was not
  added because nothing has needed it yet.
- This answers the question for one cheap projection. The call tree walks every
  sample's stack, so it is the one to measure next.

Measured with a throwaway test over `FakeBackend` (not kept in the suite, since a timing
assertion would be flaky). `Lanes::build` was timed alone, not the terminal draw.

## The live run

On 2026-11-13, macOS, arm64, unprivileged, debug build. An agent drove the headless
Flambé that `flambe mcp` starts, attached to `demo-target --sleeper`, and read back
`state` and `screen`. Nobody was at a terminal.

**Recording.** Record, then freeze, gave 5.14 s, **3 threads, 15,222 samples, 0 dropped**.
That is about 2,960 a second, three threads at 1 kHz. The session's freeze log line agrees:
`samples=15222 threads=3 dropped=0`. The sleeper is sampled while it is asleep, so it
shows as waiting in its lane, not as a gap.

**The lanes**, at 120×30 (111 lane columns, 46.3 ms each):

```
tid 259  ███████████████████████████████████████████████████████████████████████████████████████████████████████████████
tid 7171 ░░░░▓███▓░░░░▓███▒░░░▒████▒░░░▒███▓░░░░▓███▓░░░▒████▒░░░▒████░░░░▓███▓░░░░▓███▒░░░▒████▒░░░▓███▓░░░░▓███▓░░░▒██
tid 7427 ███████████████████████████████████████████████████████████████████████████████████████████████████████████████
```

- The sleeper's period is about 8.7 columns, which is 400 ms: 200 ms working and 200 ms
  asleep, as written.
- The `▓`/`▒` columns at each edge are columns that straddle a transition.

**The cursor and the selection.**

| Intent                       | What the model and screen showed                                                     |
| ---------------------------- | ------------------------------------------------------------------------------------ |
| `MoveCursor` 10, first press | the cursor at column 0, as designed (a first press ignores `by`)                     |
| `MoveCursor` 10              | the cursor at column 10, 0.463 s                                                     |
| `MoveCursor` 20, `extend`    | `selected 0.463s – 1.435s (0.972s)`: 21 whole columns (10 to 30 inclusive) × 46.3 ms |
| redraw at 80×12              | the cursor still at 1.388 s, drawn in column 19 of 71: a resize moved nothing        |
| `ClearSelection`             | the anchor and the window range were cleared, and the cursor kept its place          |
| record again                 | the cursor was forgotten; a `MoveCursor` while recording was ignored                 |

The log had no warnings and recorded every intent. Detach let go of the target cleanly.

This run now runs in every `just test`, as
`the_lanes_show_a_sleeping_thread_and_select_whole_columns` in
`crates/flambe/tests/remote.rs`. It checks the sleeper's lane, and checks the selection
against the same `TimeScale` the reducer and the lanes use.

**What remote control cannot see.**

- **Colour.** The screen is text, so waiting and blocked (both `░`) look the same there.
  `tests/timeline.rs` checks the colours.
- **Real key delivery.** Whether the terminal delivers shift+arrows. `tests/shell.rs` covers
  the key map, but not the terminal itself.

**Seen, not fixed:**

- At 80 columns, the header's sample count and the legend are cut off at the right edge.
- Lanes are labelled `tid N`, although the threads are named `worker` and `sleeper`.
  That is B3 in `.ben/m2-bugs.md`.

## Not done, on purpose

- **No thread selection.** `Window` can select threads, but there is no key for it, and
  `MoveCursor` rebuilds the window from `Window::all()`.
- **No zoom of the lanes.** A selection on a long capture is as fine as one column. Zoom
  arrives with the flame graph, which needs it in both axes.
- **No mouse.**

# Slice 1 — the application model, the binary and a bare TUI

Status: **done** (2026-11-08). This is the first of M3's slices: the store, acquisition as an
effect, logging, and `space` record/freeze against a live process.

Reproduce:

```sh
cargo test                                   # everything below except the live run
cargo run --example demo-target             # prints pid=<N>; leave it running
cargo run -p flambe -- attach <N>            # in another terminal: space, wait, space, q
log stream --level debug --predicate 'subsystem == "dev.flambe"'   # in another terminal
```

## What exists (slice 1)

| Crate        | What                                                                | Tested by                                                                            |
| ------------ | ------------------------------------------------------------------- | ------------------------------------------------------------------------------------ |
| `flambe-app` | `Model`, `Action`, the pure `reduce`, and the `Acquisition` service | `tests/reducer.rs`, `tests/store.rs`, `tests/value.rs`: no terminal, no live process |
| `flambe-tui` | `Shell` (header, notice line, key bar) and `action_for`             | `tests/shell.rs`: drawn into `TestBackend` from a plain `uniflow::State`             |
| `flambe`     | `flambe attach <pid>`, logging to both sinks                        | the live run below                                                                   |

`flambe-aquisition` gained a `testing` feature, which exposes `testing::FakeBackend`.
It used to live in that crate's `tests/support/` and could not be reached from above. It
is test support, not a backend the application can choose, which is why it can be
public when the real backends are not.

## Design decisions worth carrying forward

**The reducer returns a command, not an effect.** `reduce(Model, Action) -> (Model,
Option<Command>)` is the pure function. `reducer` is the thin layer uniflow runs: it turns
the `Command` into an `Effect`. The reason is that uniflow's `Effect` is an opaque boxed
future with no `Debug` and no way to look inside, so a test could not tell "asked for a
freeze" from "asked for nothing". With the split, every transition is an exact assertion
on two values.

**Acquisition is one thread that owns the `Session`.**

- **Why not on the async runtime:**
  - `Session` is `Send` but not `Sync`, and uniflow's `Deps` must be both.
  - `Session::poll` blocks for the length of a drain.
  - So the `flambe-acquisition` thread owns the session outright.
- **How it's reached:**
  - `Acquisition` is a cloneable handle in `Deps`. Each call sends a request and `await`s a
    oneshot reply, so a waiting effect parks its task instead of blocking a tokio worker.
  - Requests are handled one at a time, in order, so a freeze cannot interleave with a poll.
- **How tests use it:** the thread is built with a `Connector`.
  - In the binary the connector is `Session::attach`.
  - In tests it is a session over `FakeBackend`, which is how `tests/store.rs` drives the
    real store and the real thread with no process.

**The poll loop is one effect.**

- `RecordingStarted` starts it. It polls, dispatches `CaptureAdvanced(Arc<Capture>)`, then
  sleeps out the rest of 33 ms.
- It stops when a poll answers "not recording".
- The drain cadence and the reducer cadence are the same loop. No action carries an event.

**Stale snapshots are refused by the reducer.**

- The poll effect and the freeze effect are separate tasks. So a snapshot taken just before
  the freeze can be dispatched just after `CaptureFrozen`.
- `CaptureAdvanced` is accepted only while `Recording` that capture, and only for a newer
  generation.
- Two reducer tests cover this. With the guard removed, both fail.

**In-between phases exist because every acquisition call is asynchronous.**

- The phases are `Attaching`, `Starting`, `Freezing` and `Detaching`.
- A second `space` while starting does nothing, rather than racing the first.
- `Quit` is an action too. The binary exits only once the model says `Detached`, so the
  target is let go of first.

**uniflow drops actions when its channel is full.**

- In release builds it drops them silently; in debug builds it fails a `debug_assert`.
- The store is built with room for 1024, not the default 128.
- Nothing measured comes close, but the failure mode is silent, so the margin is cheap
  insurance.

**`watch` callbacks run on the reducer's task.** The binary's callback only flags a redraw,
and drawing happens on the main task at most once a frame.

## The live run

On 2026-11-08, macOS 26.7.1, arm64, **SIP enabled, unprivileged (uid 501)**. The target was
`tests/support/target.c`, the same one the M1 integration tests use. Since then,
`crates/flambe/examples/demo-target.rs` is the same shape in Rust (two threads,
`flambe_probe_a -> b -> c`, unmangled names), so a manual run needs no C compiler.

I drove the TUI through a pseudo-terminal (110×30): `space`, 2 s, `space`, `q`. I
decoded the screen after each step.

```
after space:  Process: 17354 (frida)   Recording: ON   2.03s capture   2 threads   4050 samples   0 calls
after space:  Process: 17354 (frida)   Recording: OFF   2.03s capture   2 threads   4056 samples   0 calls
              Capture 2 is frozen. Press space to record another.
after q:      the process exited after detaching
```

- **Permissions:** none beyond M1's. The binary needed nothing M1 did not.
- **Sample count:** two threads at 1 kHz for 2.03 s predicts about 4,060 samples, and the
  frozen capture has 4,056. The session's own freeze log agrees, at
  `samples=4056 threads=2`.
- **Poll cadence** (logged by the acquisition thread at freeze): 57 polls at **28 Hz**,
  drain **p50 1.55 ms**, max 9.0 ms.
  - This is the _unloaded_ case: nothing was instrumented, because there is no way to ask
    for that from the TUI until M4.
  - The threading doc's 76–85 ms drain is the loaded case, and it is still unmeasured
    through the app.
- **`frida-helper`:** went from 12 to 13 over the run. That is the known M1 leak, one
  per session, and the app does not change it.

The header shows samples and instrumented calls, not `capture.len()`. Every sample also
records a `ThreadSwitch` carrying its run state, so the raw event count is about double
what a user would expect. The shell test caught this: it asserted "3 events" for three
samples and got 6.

## Open question 9: the unified-log bridge

**Answered: `tracing-oslog` 0.3 works under ratatui.**

- **Unified log:** every event of the live run appeared in `log stream`, under subsystem
  `dev.flambe` with category `default`, while the TUI held the terminal.
  - `tracing`'s `info!` shows up as type `Default`, and `debug!` as type `Info`.
  - So you need `--level debug` to see the `debug!` lines.
- **Log file:** the same events went to `~/Library/Logs/flambe/flambe.log.<date>`.
  - Each line carries the thread name and the `session{pid=…}` span.
  - The file is written by `tracing-appender`'s background thread.
- **Filter:** `FLAMBE_LOG`, which defaults to `info`.
- **Nothing reaches stdout or stderr after the TUI starts.** The exception is a panic, and
  only after ratatui's hook has restored the terminal.

## Not done, on purpose

- **CPU lanes are out of M3.** `Event::cpu` is always `None`, because nothing available
  without kernel scheduling data can say which core an event ran on
  (`docs/m1-acquisition.md`). Thread lanes will be coloured by the sampled `RunState`
  instead.
- **Other subcommands.** `record`, `inspect`, `export` and `instrument` come later.
- **Process and thread names** are still `pid`/`tid` numbers. Acquisition does not record
  them; see `.ben/m2-bugs.md`, B3.
- **Exit when the terminal is gone.** If stdin closes, the binary exits without detaching.
  The session is then torn down by process exit, not by `Detach`.
- **Exit when a detach hangs.** If the actor hangs in a detach, `q` cannot get out. One
  did (issue #1, a target exiting mid-capture). That was fixed at its source: no
  acquisition wait on the target is unbounded, and a target that goes away ends the
  session as `SessionEnded` (see `docs/m1-acquisition.md`). The app adds no timeout of
  its own.

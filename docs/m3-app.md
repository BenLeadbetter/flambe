# M3 — the application model and the TUI

> **Where the code is now.** Since this was written the values moved to `flambe-core`:
> the capture model and its projections (`navigate`, `flame`, `lanes`, `states`,
> `callindex`, `calls`), the application's model, `viewport`, `callstack` and the
> intents. Paths below are written as they are now. State only the TUI needs (focus, the
> tab shown, typing into the filter, the launch panel's draft) moved out of the model
> into `flambe-tui`'s own model and reducer (`crates/flambe-tui/src/store.rs`); see
> [design.md](design.md#ui-components).

M3 is built in slices, newest first below:

1. the store, the binary and a bare shell;
2. thread lanes with a time selection;
3. the thread-state poll, the UI component policy and the symbol browser;
4. the flame chart of instrumented calls;
5. time zoom and scroll: 5a a call index and a chart built at the view's size, 5b-1 key
   focus and one selected call, 5b-2 the viewport, zoom, scroll and follow mode, 5b-3
   getting to a call from the view;
6. thread names, a gutter that gives way, and the inspector.

# Slice 6 — thread names, a gutter that gives way, and the inspector

Status: **done** (2026-11-15).

## Why

Lanes and bands were labelled `tid 5379`, although most threads name themselves
(`pthread_setname_np`, Rust's `thread::Builder::name`). A name needs room, and room in
the gutter costs columns of time on every row. So the gutter is wide at the start of the
capture and gives way as the view scrolls along. The inspector, above the symbol
browser, has room for the whole of a name and says what the selected call is.

## What exists (6)

| Piece                                   | What it does                                                                                                       | Tested by                                                 |
| --------------------------------------- | ------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------- |
| agent `noteName`, `threadNames`         | reads each thread's name at the deny-list's refresh, about once a second, and reports new or changed ones          | `tests/acquisition.rs`, live, both transports             |
| `RawEvent::ThreadName`                  | a name, as a control event; the Frida backend hands them on at the next drain, and refreshes once more on `stop`   | `backends/frida` unit test, `tests/session_model.rs`      |
| `Recorder::name_thread`                 | names a thread seen or not yet seen, without stretching the capture                                                | `capture.rs` unit tests                                   |
| `Session`                               | keeps every name the session heard and gives them to each new capture                                              | `tests/session_model.rs`                                  |
| `Capture`'s summary                     | `thread_names` by id, for remote control                                                                           | `tests/session_model.rs`, `crates/flambe/tests/remote.rs` |
| `flambe_core::viewport::Resolved::lead` | the columns drawn before `start`, where the gutter gave way; `led`, `first`; `zoom` and `reveal` count the lead    | its unit tests                                            |
| `flambe-tui::timeline`                  | a gutter from `GUTTER_MAX` (29) to `GUTTER_MIN` (11) over `RAMP` (18) columns; labels `N name` or `tid N`, cut `…` | `tests/timeline.rs`, pure and mounted                     |
| `flambe-tui::inspector`                 | the selected call (function, start – end, length) and its thread (name, `tid N`)                                   | `tests/inspector.rs`, `tests/shell.rs`                    |
| `flambe-tui::timeline::axis`            | the info line is the column's length and the legend; the call moved to the inspector                               | `tests/timeline.rs`                                       |

- **The name is the kernel's.** `thread_info(THREAD_EXTENDED_INFO)` on the thread's
  Mach port gives `pth_name`, with no suspend and nothing run on the thread. No
  permission beyond the attach is needed: the agent already holds the ports from
  `task_threads`. It is read in JavaScript at the deny-list's rate, not in the C poller,
  so the 1 kHz poll does no more work.
- **Names are control, not events.** They travel in RPC replies (`refreshDeny`,
  `startPolling`, `drain`'s `threadNames`), never the rings. Each is sent once, so the
  session keeps them for later captures.
- **The gutter gives way by the scroll position alone.** `Viewport::At`'s `start` is
  placed on the track as it is with the gutter at its widest. Scrolled `p` columns along,
  the gutter gives up `min(p, RAMP)` columns, which show the time before `start` (the
  lead). So every scroll step moves everything one column, the track's right edge never
  moves, a column is as long at every gutter width, and `Fit`, `Follow`, `scroll` and
  their clamps are unchanged. While following, the gutter gives up a column for each
  column the capture grows past the widest view, and time scrolls only once it is at its
  narrowest. The model gained no field.
- **Zoom keeps its anchor's screen column**, in the lead too: `zoom` counts the column
  as negative there. `fit` and `reveal` place a call on the widest gutter's track, so the
  result does not depend on how far the gutter had given way.
- **The inspector takes the golden section** of the right-hand column, `INSPECTOR`
  (382/1000), on top. It takes no keys and is never focused.
- **A timeline no wider than `GUTTER_MAX`** draws no time, as one no wider than the old
  17-column gutter did.

## The live run (6)

On 2026-11-15, debug build. `crates/flambe/tests/remote.rs` against `demo-target
--sleeper`: the lanes read `259 main`, `2819 worker` and `7683 sleeper`, and the
model's `thread_names` held them. `tests/acquisition.rs` saw the C target's
`flambe-worker` by shared memory and by RPC.

## Not done, on purpose (6)

- Configurable gutter widths and inspector ratio (issue #23). They are named
  constants with a `TODO:`.
- A ramp shallower than a column a column. It would need state to say which steps
  narrow the gutter, for no clear gain.
- **Not checked live:** the gutter giving way in a real terminal. `tests/timeline.rs`
  checks it column by column.

# Slice 5b-3 — getting to a call from the view

Status: **done** (2026-11-15).

## Why

5b-1 made a selection one call, and `h`/`l` stepped one call along a row, starting
from the first call of the capture. A row of a few thousand calls took a few thousand
presses to cross, and zooming or scrolling the view left the selection behind. Now
the view and the selection work together: zoom and scroll get to a place in time, and
the keys pick a call there.

## What exists (5b-3)

| Piece                   | What it does                                                                                                    | Tested by                    |
| ----------------------- | --------------------------------------------------------------------------------------------------------------- | ---------------------------- |
| `flambe_core::navigate` | `Grid` (columns from an origin); `CallIndex::step` takes one; `CallIndex::near`                                 | its unit tests               |
| `flambe-tui::timeline`  | with no selection or one out of view, a key selects `near` the middle of the view; else steps on the drawn grid | `tests/timeline.rs`, mounted |

- **The first key selects in view.** With nothing selected, or the selected call out of
  view, any of `hjkl` selects the call nearest the middle of the view and does not
  step. It is on the selected call's row if that row has a call in view, or else the
  outermost call of the first band that has one.
- **`h`/`l` step a column.** `l` selects the first call that starts in a later
  column, and `h` the first call of the nearest earlier column that has a call starting
  in it. So crossing the view is at most a press a column. The grid is the view's
  (column `k` is `[k·w, (k+1)·w)` from the capture's start), and it runs on past the
  screen's edge, so a step off the edge still lands and `reveal` scrolls to it.
- **`reveal` shows the call**, scrolling no further than it must and never zooming. A
  call that fits is shown whole, with up to four columns of margin (issue #3). Of one
  wider than the track it shows the start: a start already in view does not scroll, and
  one off either edge scrolls in with the same margin from that edge (issue #41).
- **The trade-off.** The calls that start in the same column as another are passed over.
  You reach them by zooming in until each has a column of its own, and from then on a
  step is one call. Without a draw to step on, as for a component tested from props
  alone, a step is one call (`Grid::EXACT`).
- **Still exact.** The key is still resolved against the props and the last draw into
  a `SelectCall` naming one `CallRef`, so a remote client and a replay see the same
  thing.

# Slice 5b-2 — the viewport: zoom, scroll and follow mode

Status: **done** (2026-11-14). This finishes M3's time axis.

## What exists (5b-2)

| Piece                      | What it does                                                                                                                               | Tested by                             |
| -------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------- |
| `flambe_core::viewport`    | `Viewport` (`Fit`, `Follow`, `At`) in `Duration`s, the zoom `STEPS`, and `Resolved`: `resolve`, `zoom`, `fit`, `scroll`, `reveal`, `scale` | its unit tests                        |
| `flambe-app`               | `Model::viewport`; `SetViewport`, and `SelectCall`'s optional `viewport`; Follow on record, Fit on freeze                                  | `tests/reducer.rs`                    |
| `flambe-tui::timeline`     | resolves the viewport at draw time; `+`/`-`, `z`, `0`, `H`/`L`, `G`; the scrollbar and the title's range                                   | `tests/timeline.rs`, pure and mounted |
| `flambe_core::flame`       | `Span::Call::clipped`: an end the view cut, apart from one the capture cut                                                                 | `tests/projections.rs`                |
| `flambe_core::states`      | `StateIndex`: each thread's run states, filed as recorded; `Lanes::build` reads it                                                         | its doctest, `tests/projections.rs`   |
| `tests/support/harness.rs` | `Harness<C>`: a component mounted on a `State<Model>` and a recording context                                                              | used by `timeline`, `keybar`, `shell` |

- **The model never holds layout.** `Fit` and `Follow` need the terminal's width to be
  placed, so they stay modes and are resolved when drawn. A key turns the last draw's
  `Resolved` into an explicit `At`, which is what is dispatched, so a remote client can
  send the same thing.
- **Durations, not integers.** The viewport's start is measured from the capture's
  start, so it is a real `Duration`. On the wire it is serde's `{"secs", "nanos"}`. The
  acquisition side keeps `Nanos`: those are instants on the raw clock, on the hot path.
- **A grid and steps.** The reducer keeps a start on a column boundary and a zoom on one
  of `STEPS` (1, 2, 5 × 10ⁿ, 100 ns to 10 s). Every column of a resolved scale is
  exactly the zoom long.
- **Follow on record, Fit on freeze.** A recording shows its newest time at 10 ms a
  column. Scrolling by hand leaves follow mode and `G` returns to it. A freeze zooms out
  to the finest step that shows the whole capture, and `0` returns there.
- **Reveal.** Walking onto a call that is off-screen sends `SelectCall` with the
  smallest scroll that shows it, four columns from the edge, so one key is one intent.
- **A bearing.** The bottom border is a scrollbar: the whole capture across the track,
  with the part in view drawn `━`. The lanes' title gives the range, with as many
  decimals as tell one column from the next (`0.701300s–0.703800s` at 50 µs).
- **Edge cuts.** A call cut by the view's edge has no bracket on that side: its name
  runs to the edge. `‹`/`›` stay for calls the capture only half saw.
- **The component tests mount on uniflow.** `Harness` lifts the shell's old glue test
  into a helper every component file can use. Its view keeps the last draw for the next
  key, a test can change the model underneath it, and what it dispatches arrives as the
  store's `Action`s. `Action` now derives `PartialEq` for that; a capture in an action
  compares by identity, as in the model. uniflow's `Context` has no public constructor,
  so the recording context is a store that writes each action down. A test context in
  uniflow itself would replace it.

## Two bugs the plain definitions found

- **A running call was drawn past the capture's end.** In the index an open end is the
  clock's extreme, and `FlameChart::build` clamped it only to the scale. Over a view
  running past the capture's end it went on into time nothing was recorded. Comparing
  against `from_intervals` on narrower scales (now part of the random-script test)
  found it. `build` now stops an open end at the capture's edge.
- **`from_intervals` was only right over the whole capture.** It neither skipped calls
  outside the scale nor clamped them to it. It does both now, so it is the definition
  for any view.

## The lanes' cost, and the state index

Zoom and scroll change the cached layer's key, so the lanes are rebuilt on a keypress.
`Lanes::build` walked every event, calls included. Measured with a throwaway example
over a `Recorder` (not kept): two threads, nests of three calls, a state per thread
per millisecond over 3 s, 1 s of it in 100 columns, p50 of 10.

| 1M calls (2M events) | Lanes, by walking | Lanes, from the index | Chart   |
| -------------------- | ----------------- | --------------------- | ------- |
| debug                | 25.1 ms           | 0.11 ms               | 1.01 ms |
| release              | 2.38 ms           | 0.01 ms               | 0.17 ms |

25 ms is more than a frame, and `just run` is a debug build, so the recorder now files
each thread's states as they arrive (`StateIndex`), as it does calls. A view
binary-searches to its start and reads only the states it shows. The walk is kept as
`Lanes::from_events`, and the two are checked equal over random captures, windows and
widths. A state costs 16 bytes more.

## The live run (5b-2)

On 2026-11-14, debug build. `flambe serve` was driven over its socket against
`demo-target --sleeper`, with a, b and c instrumented:

- Recording: `viewport` was `Follow` at 10 ms; the info line said `one column is
10.0 ms  [follow]`, and the scrollbar covered what had been recorded.
- Frozen after 0.76 s (179,574 entries and as many returns): `viewport` was `Fit`.
- A `flambe_probe_b` call on the first band (22.6 µs) selected, then `SetViewport` at
  500 ns a column around it: the chart drew `[flambe_probe_a…]`, `[flambe_probe_b…]` and
  `[flambe_probe_c…]` by name on both busy threads, calls cut by the view ran to the
  edge with no bracket, the ruler marked the call, the scrollbar was one heavy cell,
  and the title read `0.000119500s–0.000156500s of 0.763517042s`.
- `SetViewport` `Fit` returned to the overview, with no notice.
- The log's freeze line matched the capture (179,574 entries and exits,
  `calls_out_of_order=0`), and the session logged no warning or error.

## Not done, on purpose (5b-2)

- **The lanes go blank when zoomed past the poll.** Run states are polled at 1 kHz, so
  a view of tens of microseconds holds none and its lanes are empty, though the threads
  were running. Carrying each state forward to the next poll would fill them, but it
  claims more than was observed. A decision for the user, not taken here.
- Zoom in the depth axis.
- Configurable keys and defaults (issue #23).

# Slice 5b-1 — key focus, and one selected call

Status: **done** (2026-11-14). Next is 5b-2: the viewport, zoom, scroll and follow mode,
anchored on the selected call (design.md).

## Why the cursor went

Slice 2 gave the lanes a time cursor and a marquee time selection, meant to scope
projections and statistics to a range (the M2 rule that every projection takes a
`Window`). In practice nothing read it: the lanes and the chart both built over
`Window::all()`. The loop needs something else, a **call**: "this call is slow, how
did we get here?" is the Call stack tab's question (M4), and a call is what zoom
should be anchored on. So a selection is now exactly one call, and there is no range.

## What exists (5b-1)

| Piece                           | What it does                                                                                   | Tested by                                         |
| ------------------------------- | ---------------------------------------------------------------------------------------------- | ------------------------------------------------- |
| `flambe_core::navigate`         | `CallRef` (thread, depth, index in the row) and `CallIndex::step`: along a row, caller, callee | its unit tests                                    |
| `flambe-app`, `flambe-tui`      | `Model::selected`, `SelectCall`, `ClearCall` (app); the TUI's `Model::focus` (`Pane`), `Focus` | `tests/reducer.rs`, `flambe-tui/tests/store.rs`   |
| `flambe-tui::timeline`          | `hjkl`/arrows resolved against the props into `Select(CallRef)`; the selected call's overlay   | `tests/timeline.rs`, `tests/component.rs`         |
| `flambe-tui::browser`, `keybar` | keys only with the focus; `T`/`B` move it; the bar lists the focused pane's keys               | `tests/browser.rs`, `tests/keybar.rs`, `shell.rs` |
| `flambe` E2E                    | a call selected over the socket in a live capture, a bad one refused, then cleared             | `tests/remote.rs`                                 |

- **The action names the call.** The timeline resolves a key against its props (the
  capture is in them) and dispatches `SelectCall { thread, depth, index }`, as the
  browser dispatches `Instrument { address }`. The reducer takes it only if the frozen
  capture holds that call. A remote client can select any call it can name.
- **Up and down are spatial.** `k` from a band's outermost row goes to the band above,
  to the deepest call running at that instant; `j` from a call with no callee goes to
  the band below, to the outermost call nearest in time. `h`/`l` step one call at a
  time, even through a dense `┇` run, so the selection is always exact. (5b-3 made
  them step a column of the view.)
- **A position, not a time.** `CallRef` holds the call's index in its row. A frozen
  capture never changes, and a new recording clears the selection, so the index is
  stable. A time would be ambiguous where two calls on a row share an instant.
- **Focus is model state, and each pane checks it.** The shell still offers every key
  to each component in turn; a pane without the focus takes none. So the shell stays
  composition only. Typing a filter takes the focus, and losing it stops the typing.
- **Drawing.** The call is reversed on its row of the chart (one column if it is in a
  dense run), its span shaded through the lanes, `<--->` under it on the axis, and the
  info line says `name on thread: start – end (length)`, times to the microsecond. The
  focused pane's frame is cyan. All of it is overlay: the cached chart is not redrawn.
- **The lanes always draw their top border**, so the focus has a frame to show on
  before anything is recorded.
- **`lane_columns` is gone** from remote control's `screen`: nothing needs a width now.

## The live run (5b-1)

On 2026-11-14, debug build. `flambe serve` was driven over its socket against
`demo-target --sleeper`, with a, b and c instrumented, recording 0.63 s:

- 153,720 entries and 153,723 returns; 1,878 thread states.
- `Focus` `"Timeline"`: the key bar became `[hl] along  [k] caller  [j] callee  [esc]
none  [B] symbols`.
- `SelectCall` at depths 0, 1 and 2 on the first band each landed on `selected`, and
  the info line named `flambe_probe_a`, `_b` and `_c` in turn. A dense call drew `|`
  on the axis. An index past the row's end was refused, with no notice.
- The run found two display faults, both fixed: lengths read `0.000s` (they are
  microseconds, so they are now in a fitting unit), and a long description ran into
  the legend.

## Not done, on purpose (5b-1)

- Zoom, scroll and follow mode: 5b-2. Until then a call is selected over the whole
  capture, and a short one is a single reversed column.
- Configurable key bindings (issue #23).
- Statistics over a range of time. If they come back, they come back scoped to the
  selected call, or as their own mode.

# Slice 5a — a call index, and a flame chart built at the view's size

Status: **done** (2026-11-14). Next is 5b: zoom, scroll and follow mode (design.md).

4b rebuilt every call on every recording poll, which did not fit a frame at a million
calls (Q10, below). Building the chart only at the resolution the view can show is not
enough on its own: what is at a column and depth depends on the call stack at that
moment, and only matching every earlier entry and return says what that is. So the work
is split in two. An **index** is kept as events arrive, each event matched once. A
**query** per frame reads only what the view can show.

| Where                        | What                                                                       | Tested by                                                       |
| ---------------------------- | -------------------------------------------------------------------------- | --------------------------------------------------------------- |
| `flambe_core::callindex`     | `CallIndex`: per thread, per depth, the calls in order, kept by `Recorder` | its doctest, `tests/projections.rs`, `tests/value_semantics.rs` |
| `Capture::calls`             | the index as of the snapshot, open calls included                          | `CallIndex`'s doctest                                           |
| `FlameChart::build`          | the chart from the index, a few binary searches per column                 | its doctest; against `from_intervals` in `tests/projections.rs` |
| `FlameChart::from_intervals` | 4b's layout from every interval, kept as the definition                    | `tests/projections.rs`                                          |
| `flambe-tui::timeline`       | props are a plain select again; the chart is built at draw time            | `tests/timeline.rs`, unchanged                                  |

**Design decisions worth carrying forward:**

- **A row of calls is sorted twice over.** On one thread at one depth, calls never
  overlap and close in time order, so a row appended as calls close is ordered by start
  and by end at once. Any slice of time is two binary searches away.
- **Summarise columns; never sample them.** After a short call ends in column `c`,
  every later call that starts in `c`, except the last one, also ends in `c`. So a
  column's count of short calls is the difference between two positions in the row.
  It is exact, and it can't flicker as the view moves. A call with an open end is
  never counted in bulk, since it is drawn by name however short.
- **Levels, so rows never move.** A return with no entry is a call that began before
  recording did, so it belongs below everything seen so far. It takes a signed level
  below the thread's lowest, and depth is counted from the lowest level. 4b's two
  passes needed the whole capture up front.
- **Rows are sealed blocks**, 1024 calls each behind an `Arc`, the way the event log is
  chunked. Filing a call is a `Vec::push`, a snapshot shares every sealed block, and a
  search runs over contiguous memory. The first version pushed onto an `rpds` vector
  per call. That added 35 ns per event and made each query cost 2.3 ms; with blocks
  the figures are 7 ns and 0.6 ms.
- **The matcher needs one thread's events in time order**, and gets them. The agent
  reserves a ring slot before it reads the clock (`probe.c`, `push_event`), and the
  host reads slots in order. An event that breaks this is counted
  (`calls_out_of_order` on the freeze line, with a `warn!`) and matched at the time of
  the event before it.
- **`FlameChart::build` equals `from_intervals`, checked over random scripts.** These
  include nesting, recursion, returns with no entry, abandoned calls, open calls and
  several threads, at widths from 1 to 30,000 columns, frozen and live, and with rows
  long enough to cross blocks. A small LCG in the test file keeps the scripts the same
  on every run.
- **It found a bug in 4b's `intervals`.** A return with no entry left the frames open
  above it on the first pass's stack, while the second pass abandoned them. Their
  later returns then matched nothing and were silently dropped. The first pass now
  clears the stack there too (the `calls.rs` unit test
  `a_return_with_no_entry_abandons_what_is_open_and_later_returns_still_count`).
- **The two-stage zoom is gone.** Nothing in the timeline's props is expensive any more,
  so `props` is a select, and the chart is built at draw time because the width is
  layout.
- **The query takes a range already**: the scale's. Calls outside it are skipped with a
  binary search, so 5b's zoom only has to pass a narrower scale. One question is open
  for 5b: a call cut by the edge of the view is not the same as one the capture never
  saw, and it should not be drawn `‹` or `›` as if it were.

## Open question 10, with the index

Times are p50 of 10 runs, for two threads, nests of three and a 3 s capture. 1M calls
is 2M events. "4b's rebuild" is `intervals` plus `from_intervals` on the same capture.
Measured with a throwaway example over a `Recorder` (not kept).

| Calls     | Push per event | Snapshot | Query, 100 cols | Query, 300 cols | 4b's rebuild |
| --------- | -------------- | -------- | --------------- | --------------- | ------------ |
| 100,000   | 15.7 ns        | 0.06 ms  | 0.17 ms         | 0.37 ms         | 9.9 ms       |
| 1,000,000 | 15.0 ns        | 0.78 ms  | 0.62 ms         | 1.29 ms         | 100 ms       |

- **Release.** Without the index, a push is 8.2 ns and a snapshot at 1M calls is
  0.77 ms. So the index costs about 7 ns per event, and nothing measurable at a
  snapshot. A poll's chart is now under 1 ms where it was 100 ms.
- **Debug.** A push is 176 ns (91 ns without the index). A query at 1M calls is 1.4 ms.
  A snapshot is 12.9 ms, which is the same as without the index: it was there before
  the index and is not this slice's.
- **The query still grows a little with the capture** (0.17 to 0.62 ms for ten times the
  calls). That is cache misses on a larger index, not more steps per column.
- **Memory**: 24 bytes per call for the index, on top of the 48 bytes per call that the
  call's two events already take in the event log.

## The live run (5a)

On 2026-11-14, debug build. A fresh `flambe serve` was driven over its socket, against
`demo-target --sleeper`, with a, b and c instrumented:

- `--work 200000000`: 51 entries and 50 returns, as on the freeze line. Named calls on
  three bands, the sleeper's blank where its lane waits, and `‹`/`›` at the cuts. It
  looked the same as 4b's run.
- `--work 20000000`: 540 entries and 537 returns, as on the freeze line. Rows of `┇`
  with `‹` and `›` at the edges.
- `calls_out_of_order=0` both times, and no warnings in the log.

## Not done, on purpose (5a)

- Zoom, scroll, follow mode and a viewport in the model: that is 5b. So is snapping
  the view to whole columns while scrolling, so that dense columns don't shimmer.
- Bounding a capture's memory. The index grows with the calls, like the event log.

## The timeline draws in two layers (after 5a)

At 4M calls the whole UI lagged with the capture frozen: any model change, such as
moving the browser's selection, redrew the shell, and the timeline rebuilt its lanes
from every event. A component's draw now has two layers (`flambe-tui::component`):
`render` draws a base, and `overlay` draws over it every time. A component that sets
`CACHED` has its base kept by `Mounted` and replayed while its `key` and area are
unchanged. The timeline's key is its props less the cursor and the selection; the paint
and the axis are its overlay. Tested in `crates/flambe-tui/tests/component.rs`,
including that a cursor moved over the kept base draws what a fresh draw does.

One shell redraw at 4M calls (8M events, 2 threads, 200×50, p50 of 10):

| Build   | Browser-only change | Cursor move | Uncached | `Lanes::build` alone | `FlameChart::build` alone |
| ------- | ------------------- | ----------- | -------- | -------------------- | ------------------------- |
| release | 0.16 ms             | 0.15 ms     | 9.9 ms   | 9.5 ms               | 0.23 ms                   |
| debug   | 1.5 ms              | 1.5 ms      | 105 ms   | 102 ms               | 0.9 ms                    |

So the cost was the lanes, which scan every event for thread states. A new capture,
each poll while recording, still pays it: the lanes want an index kept as events
arrive, as the calls got in 5a.

# Slice 4 — the flame chart of instrumented calls

Status: **done** (2026-11-13). Two parts: 4a one timeline, 4b the flame chart. Next in
M3 is time zoom and scroll (design.md).

Reproduce:

```sh
cargo test                                          # everything below except the live run
just run-example --sleeper --work 200000000         # calls of ~200 ms; prints pid=<N>
just run attach <N>     # / flambe_probe_a, enter, i; same for _b and _c; space, wait, space
```

## 4b: the flame chart

The calls of the instrumented set, where they ran, under the lanes and on their scale.
It is a flame **chart**: x is time, so a function called twice is drawn twice. A flame
**graph** merges identical stacks and sizes them by share of the total, and could not
share the lanes' axis.

| Where                         | What                                                                    | Tested by                                                      |
| ----------------------------- | ----------------------------------------------------------------------- | -------------------------------------------------------------- |
| `flambe_core::intervals`      | calls as spans of time, half-seen ones included, at their true depth    | its doctest, `calls.rs` unit tests, `tests/value_semantics.rs` |
| `flambe_core::FlameChart`     | intervals laid across a `TimeScale`: a band per thread, a row per depth | `FlameChart::build`'s doctest, `tests/projections.rs`          |
| `flambe-tui::timeline`        | the calls as props, zoomed in two stages (until 5a); `label` shared     | `tests/timeline.rs`                                            |
| `flambe-tui::timeline::flame` | the bands, calls, dense runs, open ends and the overflow lines          | `tests/timeline.rs`                                            |

**What the chart shows.**

- **One band per thread that made calls** (design.md Q19), labelled in the gutter as its
  lane is, in the lanes' order. No focus model and no new keys: the instrumented set is
  small by design. A band does not exist for a thread with no calls.
- **A call** drawn across two columns or more is `[name]` on a colour hashed from its
  `FuncId`, the same everywhere: `[]` at two columns, however brief the call.
- **Calls inside one column** are `┇`, dim (`Span::Dense`). Drawing nothing there would
  claim nothing ran.
- **Cut calls** (design.md Q18) are open at the cut end: `‹` began before the capture,
  `›` had not returned when it froze, or was abandoned by a return below it.
- **Blank under a call** is time in code nobody instrumented, and the title says so.
- **Too little room**: `+N more threads` on the last row, `+k deeper` on a band's last
  row (or `+k` after its label when it has one row).

**Design decisions worth carrying forward:**

- **`calls` stays; `intervals` is new beside it.** Stats and the Gecko export rely on
  `calls`, which reports half-seen calls as `Unclosed` with no depth and no end. A
  return whose entry came before the capture also left that call's children one level
  too shallow. `intervals` matches each thread twice: the first pass finds the returns
  with no entry, which seed the stack the second pass starts from.
- **`Intervals` compares by provenance**, `(capture, generation, window)`, like
  `CallTree`, and cloning it allocates nothing (asserted).
- **The layout is a separate, small value.** `FlameChart` is threads × depth × columns
  whatever the call count, with a real `PartialEq`, like `Lanes`. It is built at draw
  time, because the width is layout.
- **The zoom has two stages:** the capture alone, then `intervals` from it. Joined with
  `uniflow::with` to the cheap fields, so a cursor move or a browser keystroke rebuilds
  nothing.
- **A column belongs to one call.** A named call crosses from one column into another,
  so it has room for its brackets. Where one call returns and the next is entered in
  the same column, the later one starts a column on. The first live run, which had
  neither rule, drew `[[[[f[[` rows: every call crossing a column boundary was a
  two-column `[]`, and neighbours overwrote each other's brackets. Both rules are now
  in `tests/projections.rs`.
- **No new E2E test.** The chart is not in the model, and E2E tests do not assert on
  the screen (the `flambe-ui-components` skill). The existing
  `a_function_chosen_in_the_browser_is_traced_until_it_is_taken_out` covers the loop
  on the model. The chart was checked live instead (below).

## Open question 10, for the flame chart: not affordable at a million calls

`intervals` sorts every instrumentation event in the capture. While recording, each
poll is a new capture generation, so it reruns about 30 times a second. Times are p50
of 10 runs, for two threads, nests of three, a 3 s capture, and 100 columns for the
chart:

| Calls     | Events    | Build calls (release) | Lay out (release) | Build calls (debug) | Lay out (debug) |
| --------- | --------- | --------------------- | ----------------- | ------------------- | --------------- |
| 100,000   | 233,324   | 23 ms                 | 4.2 ms            | 176 ms              | 32 ms           |
| 1,000,000 | 2,333,324 | 135 ms                | 20 ms             | 1.9 s               | 322 ms          |

- **Up to about 100,000 calls it fits a 33 ms frame in release.** A million does not,
  and a hot function reaches that in a few seconds.
- **The fix is incremental matching**, done in 5a: the call index, above.
- Measured with a throwaway example over a `Recorder` (not kept, as for the lanes).

## The live run (4b)

On 2026-11-13, debug build. A fresh `flambe serve` was driven over its socket, because
the registered MCP server predated the build. The target was `demo-target --sleeper`.
The run filtered and instrumented `flambe_probe_a`, `_b` and `_c`, recorded for 2.5 s,
then froze.

With `--work 20000000`, calls last about 19 ms, against 45 ms columns at 120×30.
Freezing gave **453 calls, 453 enters and 453 exits, 0 dropped**, matching the freeze
log line. Each band is three rows of `┇`. The sleeper's band is blank in exactly the
columns its lane shows waiting, and the calls cut by the capture's edges show `‹` and
`›`:

```
tid 2563         ‹┇┇┇    ┇┇┇┇┇┇    ┇┇┇┇┇    ┇┇┇┇┇┇    ┇┇┇┇┇┇┇   ┇┇┇┇┇┇    ┇┇›
```

With `--work 200000000`, calls last about 200 ms and are named in place. That capture
had 42 enters and 38 exits; the four still running at the freeze were drawn with `›`:

```
tid 259          ‹][flambe_prob][flambe_pro][flambe_pro][flambe_p][flambe_pro›
                 ‹][flambe_prob][flambe_pro][flambe_pro][flambe_p][flambe_pro›
                  [flambe_probe][flambe_pro][flambe_pro][flambe_p][flambe_pro›
tid 7427            [flambe_prob]    [flambe_pro]    [flambe_prob]    [flambe›
```

The log had no warnings for either session.

**Seen, not done:**

- **Names cut from the right hide what differs.** `flambe_probe_a`, `_b` and `_c` all read
  `flambe_prob`. They differ by colour, which the text screen cannot show. Cutting a
  common prefix, or naming the call under the cursor on the info line, would fix it.
- **A call with neither end in the window is not drawn** by `intervals`. With the
  chart over `Window::all()` this cannot happen. It will matter if the chart is ever
  built over a narrower window.
- **Not checked live:** colours in a real terminal. `tests/timeline.rs` checks them.

## 4a: one timeline

The thread lanes and the flame graph share a horizontal time scale, so they are one
component, `flambe_tui::timeline::Timeline`, built from three frameless modules:

| Where                         | What                                                                                                                         | Tested by           |
| ----------------------------- | ---------------------------------------------------------------------------------------------------------------------------- | ------------------- |
| `flambe-tui::timeline`        | the geometry (a fixed 17-column gutter, then the track), the keys, and the overlay pass that paints the cursor and selection | `tests/timeline.rs` |
| `flambe-tui::timeline::lanes` | one row per thread, run state across the track                                                                               | `tests/timeline.rs` |
| `flambe-tui::timeline::flame` | the flame graph's slot: counts of the instrumented set and its calls (the chart since 4b)                                    | `tests/timeline.rs` |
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
  component's `Reader` (design.md, the timeline).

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

The views draw instrumented calls only (design.md, the 2026-11-13 direction change), so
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

Every piece of the TUI is now a `Component` (`crates/flambe-tui/src/component.rs`). The
policy and its testing rules are in
[crates/flambe-tui/README.md](../crates/flambe-tui/README.md) and the
`flambe-ui-components` skill.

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

The first way to choose what to instrument (design.md §5). A filterable list of every
function in the target's executable, with `X` beside the instrumented ones. `i` adds
or removes the selected function on the live target.

| Where                                | What                                                                                  | Tested by                                                          |
| ------------------------------------ | ------------------------------------------------------------------------------------- | ------------------------------------------------------------------ |
| `flambe_acquisition::read_functions` | a module's functions from its Mach-O on disk, demangled, deduplicated, sorted         | `FunctionList::new`'s doctest, `tests/acquisition.rs` (live)       |
| `Session::main_module`               | the executable, as the backend reports it                                             | `tests/acquisition.rs` (live)                                      |
| `flambe-app`                         | `Functions`, `Browser`, the instrumented set; their intents, reducer arms and effects | `tests/reducer.rs`, `tests/store.rs`, `browser::visible`'s doctest |
| `flambe-tui::browser`                | the browser component; its rows are an index, built only for the screen               | `tests/browser.rs`                                                 |
| `flambe-tui::timeline::flame`        | the flame graph's slot until slice 4: counts of the instrumented set and its calls    | `tests/timeline.rs`                                                |
| `remote.rs`                          | filter, instrument, record, uninstrument, record, against the demo target             | `a_function_chosen_in_the_browser_is_traced_until_it_is_taken_out` |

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
- **What a filter shows is a stored value, found by an effect.** `Browser::shown` is
  `Shown`: everything, or the matching entries' indices. `SetFilter` puts the text in
  the model at once and asks for a scan (`Command::Filter`). The scan runs on a blocking
  thread across every core and answers with `Action::Filtered`: the first 256 matches as
  soon as it has them, then all of them. Until then the browser lists what the last
  filter showed, with `…` after the count. A filter that extends the last one searches
  only the last answer. Each scan carries a ticket the reducer counts
  (`Browser::scan`), so an answer to an overtaken filter is dropped, and an overtaken
  scan stops early.
- **The props never hold a row per function.** They hold `Rows`, an index over the
  function list, `Shown` and the instrumented set. A draw builds the rows that fit, and
  the selected row is found by binary search (`FunctionList::position`). So moving the
  selection or instrumenting a function costs the same on any size of target.
- **Browser actions name their function.** `on_key` resolves the selected row against
  the props, so `i` dispatches `Instrument { address }`. Remote control drives the same
  intents, and the E2E test does.
- **Probes are pending until the target answers.** The instrumented set maps an
  address to `Adding`, `On(probe)` or `Removing(probe)`. The browser shows `+` and `-`
  for the pending ones, and `i` does nothing to a function whose change is in flight.
  Losing the target forgets the functions and the probes, but keeps the filter.
- **While the filter is being edited, the browser gets every key first.** So `q`,
  `space` and `/` are text, while `ctrl-c` still quits.

**Later, a range (issue #7, M4).** Shift+↑/↓, or `J`/`K`, extends the selection to a
range of rows, and `i` toggles the whole range as one batch.

- **The range is two addresses in the model.** `Browser::anchor` is where it began, and
  `selected` is its other end. `SelectFunction { extend: true }` keeps the anchor (or
  sets it to the selection), and any other move drops it. So does a new filter, since
  the range is taken from the rows listed. Both ends are found by binary search, so a
  range costs the same on any size of target.
- **Only a one-row move extends.** Shift with PageDown, Home or End moves without
  extending, so a batch is always picked a row at a time. There is no "select all
  matching": instrumenting a whole module is off-thesis.
- **`i` instruments what is off, or if nothing is, removes it all.** So a second `i`
  undoes the first. A function on its way in counts as on, and while one is still on
  its way in the range is left alone, so a mixed range never comes out half removed.
  One on its way out is skipped.

**Later, the instrumented filter (issue #31, M4).** `I` lists only the functions in the
instrumented set, combined with the text filter. It is `FilterInstrumented { on }`, and
the filter line says `instrumented` while it is on.

- **No scan.** The set is a handful of functions, so the reducer finds them by binary
  search and lists them at once (`browser::instrumented`). `Browser::shown_only_instrumented`
  records which mode `shown` answers, as `shown_for` records which text it answers.
  Turning the mode off with text set therefore scans the whole list: the instrumented
  rows are not a superset of anything.
- **The list follows the set.** A function stays listed, marked `-`, while it is on its
  way out, and leaves once it is out. If the selected function leaves, the selection
  goes to the row that takes its place, not to the top as it does for a new filter.
  So pressing `i` again and again takes the functions out one at a time, from the
  cursor down. A range whose anchor leaves is dropped.
- **The mode is the user's.** Like the text, it is kept across a detach, so the next
  target lists its own instrumented set, which starts empty.
- **A batch is one intent and one command, and each function is answered on its own.**
  `InstrumentAll { addresses }` and `UninstrumentAll { addresses }` become one
  `Command::Instrument` or `Command::Uninstrument`. Its effect asks the target one
  function at a time and dispatches the existing per-function `Instrumented` or
  `InstrumentFailed`. So the rows turn on one by one, and a function that fails is
  rolled back on its own.

**How big the list gets.** Measured on 2026-11-15 on a build of Mixxx, a C++ and Qt
application: 741,381 functions, whose demangled names come to 130 MB.

| Build   | read and demangle, before | after  |
| ------- | ------------------------- | ------ |
| release | 3.2 s                     | 0.58 s |
| debug   | 46.7 s                    | 1.9 s  |

- **Demangling was the cost, and it now runs on every core.** `nm` is quick on the same
  binary because it does not demangle. `read_functions` also picks one name per address
  before demangling, and no longer builds the name map only `SymbolIndex` needs.
  `cargo run -p flambe-acquisition --example read-functions -- <binary>` times it.
- **A debug build optimises its dependencies and the acquisition crate** (the
  workspace `Cargo.toml`'s `profile.dev.package`). Unoptimised `cpp_demangle` was most
  of the 46.7 s.
- **A keypress used to build a row per function:** 741,381 rows into an `rpds` vector
  on every move of the selection, which took seconds. The decisions above replace that.
- **One scan of every name** takes 20–160 ms on one thread in release, depending on how
  common the filter's first letter is, so it is shared across the cores. Live against
  Mixxx in a debug build, a filter settled 25–260 ms after it was sent over the socket,
  and narrowing `engi` to `engine` took 25 ms.
- The demo target has 874 functions, read in about 10 ms in debug.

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

| Where                   | What                                                                           | Tested by                                       |
| ----------------------- | ------------------------------------------------------------------------------ | ----------------------------------------------- |
| `flambe_core::lanes`    | `TimeScale` (time ↔ columns) and `Lanes::build`, the per-thread run-state grid | `tests/projections.rs`, the module's unit tests |
| `flambe-app`            | `Model::cursor`/`anchor`, `Action::MoveCursor`/`ClearSelection`                | `tests/reducer.rs`                              |
| `flambe-tui::timeline`  | the lanes, the ruler and the info line, now one `Timeline` component           | `tests/timeline.rs`                             |
| `flambe-tui::keys`      | `←`/`→` (or `h`/`l`) move, with shift (or `H`/`L`) select, `esc` clears        | `tests/shell.rs`                                |
| `demo-target --sleeper` | a third thread, 200 ms working then 200 ms asleep                              | the live run                                    |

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

`flambe-acquisition` gained a `testing` feature, which exposes `testing::FakeBackend`.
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
- **Process names** are still `pid` numbers. Thread names arrived in slice 6.
- **Exit when the terminal is gone.** If stdin closes, the binary exits without detaching.
  The session is then torn down by process exit, not by `Detach`.
- **Exit when a detach hangs.** If the actor hangs in a detach, `q` cannot get out. One
  did (issue #1, a target exiting mid-capture). That was fixed at its source: no
  acquisition wait on the target is unbounded, and a target that goes away ends the
  session as `SessionEnded` (see `docs/m1-acquisition.md`). The app adds no timeout of
  its own.

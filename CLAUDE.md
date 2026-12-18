# CLAUDE.md

Guidance for Claude Code working in this repository. Detailed rules live in project
skills under `.claude/skills/` and load when the work needs them: `flambe-architecture`
(flambe-app, the store, stored types), `flambe-ui-components` (flambe-tui: the component
policy and how UI is tested), `flambe-acquisition` (backends, the event path, macOS
permissions), `flambe-verification` (testing and proving work done), `flambe-logging`
(tracing conventions), `flambe-coding-guidelines` (the Rust coding guidelines in
CONTRIBUTING.md) and `flambe-issues` (bugs, features, open questions and the roadmap,
all on GitHub).

## What this project is

Flambé is an interactive profiling workbench for macOS: a ratatui TUI that drives the
loop **choose functions → instrument them → record → inspect → follow the call stack →
instrument more → record again**. Views show only instrumented calls: exact, on-demand
instrumentation of a _small chosen subset_ of functions in an already-running process.
Functions are chosen from a symbol browser or from the call stack of a selected call.
Thread lanes show run state only, and no view draws sampled stacks.

Read [docs/design.md](docs/design.md) before doing design work — it holds the thesis,
the architecture and the settled design questions. What is planned and what is open
(features, bugs, open questions, the milestones) lives on GitHub, not in the repo: see
the `flambe-issues` skill. [README.md](README.md) is the user-facing pitch.

**Where the code is.** `spikes/m0/` holds the (finished) viability spike. The repo root
is the cargo workspace, with crates under `crates/`. `flambe-core` holds the values every
other crate speaks in: the capture model (and the `Recorder` that writes it), the pure
projections over it, the application's model and the intents that change it.
`flambe-acquisition` (sessions, backends, symbols, formats) is implemented (M0–M2 — see
[docs/m1-acquisition.md](docs/m1-acquisition.md)). `flambe-app`, `flambe-tui` and the
`flambe` binary exist as M3: the store, logging, a shell that records and freezes, the
thread lanes, the symbol browser, and a flame chart of instrumented calls with zoom,
scroll and one selected call (see [docs/m3-app.md](docs/m3-app.md)). `flambe-app`,
`flambe-acquisition` and `flambe-tui` each depend on `flambe-core`, and `flambe-tui`
depends on nothing else of ours, tests included: it keeps its own model (focus, the tab
shown, text being typed) and a reducer that wraps the application's, and the binary
composes the two into one store. M4 is
under way: the probes take the stack of every instrumented call (`Capture::callers`),
and the call-stack tab shows the selected call's and instruments its callers (see
[docs/m4-loop.md](docs/m4-loop.md)). The probe's stack walk lives in `flambe-walk`, in
C and in assembly, which the host copies into the target.
`flambe-remote` drives a running Flambé over a socket, and `flambe serve` / `flambe mcp`
run it headless or as an MCP server (see [docs/remote-control.md](docs/remote-control.md)).
`flambe-flat` holds `FlatMap` and `FlatSet`, sorted contiguous storage built on litemap:
prefer them to `std`'s hash and B-tree maps (its crate docs say when a hash map has
earned its place), and keep `rpds` where a value must clone cheaply. `just bench` runs
the host-side benchmarks in `crates/flambe-acquisition/benches/`.

## The one thing to keep straight

Flambé is _not_ a flamegraph renderer with a nicer frontend. Its thesis is progressive
disclosure:

> collect just enough information to decide what information to collect next.

Any suggestion that amounts to "instrument everything and aggregate" or "just make the
flamegraph prettier" is off-thesis. Say so rather than implementing it. Bringing sampled stacks back into a
view is a design change for the user to make, not an improvement to slip in.

## Vocabulary (matters in code, docs and UI)

- Say **instrument**, **trace**, **probe**, **follow**, **watch**. Never **hook** in any
  user-facing string, public API name, or doc — "hook" implies we modify the target's
  behaviour. Internal implementation details may use it where it is literally accurate.
- A **capture** is a frozen recorded window. A **session** is an attachment to a process,
  which may produce many captures.
- The **instrumented set** is the functions currently being traced on the live target.
- **flamegraph** = the visualisation; **Flambé** = the tool. Keep the distinction.
- `flambe` (no accent) everywhere in code, paths, crate names and the CLI. `Flambé` in
  prose.

## Always

- **Never write to stdout or stderr.** The TUI owns the terminal and a stray `println!`
  corrupts the display. Logs go through `tracing` (see the `flambe-logging` skill).
- **Before reporting work complete,** run `just test` and `cargo clippy` (warnings are
  failures) and say plainly if something fails. The `flambe-verification` skill says how
  to prove a change beyond that.
- **macOS on Apple Silicon is the only supported target.** Do not silently widen the
  supported-platform claims in README.md.

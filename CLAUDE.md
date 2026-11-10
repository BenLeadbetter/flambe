# CLAUDE.md

Guidance for Claude Code working in this repository.

## What this project is

Flambé is an interactive profiling workbench for macOS: a ratatui TUI that drives the
loop **record → inspect → select a function → instrument it → record again**. It layers
cheap statistical sampling with exact, on-demand instrumentation of a *small chosen
subset* of functions in an already-running process.

Read [PLAN.md](PLAN.md) before doing design work — it holds the architecture, the
milestones, and the open questions. [README.md](README.md) is the user-facing pitch.

**Where the code is.** `spikes/m0/` holds the (finished) viability spike. The repo root
is the cargo workspace, with crates under `crates/`. `flambe-aquisition` is implemented
(M0–M2 — see [docs/m1-acquisition.md](docs/m1-acquisition.md)). `flambe-app`, `flambe-tui`
and the `flambe` binary exist as M3's first slice: the store, logging and a bare shell
that records and freezes (see [docs/m3-app.md](docs/m3-app.md)); the views do not exist
yet. If you are asked to implement something, check PLAN.md for which
milestone it belongs to; work out of order only when asked.

## The one thing to keep straight

Flambé is *not* a flamegraph renderer with a nicer frontend. Its thesis is progressive
disclosure:

> collect just enough information to decide what information to collect next.

Any suggestion that amounts to "instrument everything and aggregate" or "just make the
flamegraph prettier" is off-thesis. Say so rather than implementing it.

## Working rules

**Prove the acquisition layer before building UI.** Milestone 0 — can we get selective
function entry/exit events out of a live process on this macOS version and machine? —
gates everything. Do not build TUI features against imagined data if M0 has not been
answered. If asked to, flag it once and then do as asked.

**Samples and instrumentation are one timeline.** They are two `EventKind`s in one event
stream, correlated by timestamp/thread/cpu — never two parallel subsystems with two data
models. This is the load-bearing decision in the codebase.

**Acquisition goes behind the `Backend` trait.** Nothing above `flambe-aquisition` may know
whether events came from Frida, DTrace or the sampler. This is what keeps a future Linux
or Windows backend possible; it is not speculative generality, it is the design.

**All user interaction is an action.** `flambe-app` is a uniflow store: keypress →
`Action` → pure reducer → new model. There is no second path from input to model, and
nothing outside the reducer mutates it. Anything asynchronous or impure — the live
session, the `Backend`, symbol lookup, file IO — is reached through an `Effect` and
uniflow's `Deps`, never from the reducer.

**State is values; behaviour is services.** Anything Flambé *stores* is plain old data,
`rpds` persistent structures, or `Arc`-wrapped shared data — cheap to clone, cheap to
compare, `Send + Sync`. This is not only the app model: it applies to every type any
crate defines that could end up in the store, `flambe-aquisition`'s included, so that
integrating a crate into uniflow is a re-export and not a rewrite. `String` becomes
`Arc<str>`, `Vec<T>` becomes `rpds::VectorSync<T>`, `HashMap`/`BTreeMap` become
`HashTrieMapSync`/`RedBlackTreeMapSync`. Anything genuinely stateful or impure — a
`Session`, a `Backend`, a symbol index, a file handle — is a *service*, lives in
uniflow's `Deps`, and is never stored in the model. Locals inside a function, transient
errors and command payloads are exempt; `std` collections are the right choice there.
The named exception is the per-event row array in `EventLog`, which is a flat `Vec` of
POD rows sealed behind an `Arc` — see the module docs for why, and do not widen it.
`flambe-aquisition/tests/value_semantics.rs` asserts cloning a `Capture` allocates
nothing at all; if you add a field that breaks that, fix the field, not the test.

**The reducer runs at UI rate, never at event rate.** Instrumentation events arrive
millions per second; a pure reducer over persistent structures cannot see them. Events
accumulate inside `flambe-aquisition`; a capture enters the model as one `Arc<Capture>`
value at UI rate. If you find yourself writing an action that carries a single event, the
design has gone wrong — say so rather than implementing it. Anything a `Reader` watches
must be cheap to compare: uniflow dedupes with `PartialEq`, so never derive it on a type
holding event arrays.

**Prefer standing on existing engines.** samply / the Gecko profile format for sampling,
Frida or DTrace for instrumentation. Writing a sampler or a profile format from scratch
needs a justification in PLAN.md, not just a preference.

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

## Platform reality

macOS on Apple Silicon is the only supported target for now. Assume every
instrumentation approach runs into SIP, code signing, hardened runtime, `task_for_pid` or
`sudo` somewhere — when you write or change acquisition code, record what permissions it
actually needed in `docs/`, not just that it worked. "It worked on my machine with SIP
disabled" is a finding, not a success.

Do not silently widen the supported-platform claims in README.md.

## Rust conventions

Stable toolchain. Standard `cargo fmt` / `cargo clippy` cleanliness; treat clippy
warnings as failures. Workspace layout per PLAN.md §4: `flambe-aquisition` (backends,
capture model, formats), `flambe-app` (tokio + uniflow store + app model),
`flambe-tui` (ratatui/crossterm), `flambe` (the binary). The crate on disk is spelt
`flambe-aquisition`; match what is there rather than silently correcting it.

Value semantics for all stored state — see the working rule above. `rpds` persistent
structures, always the `Sync` variants, since the model crosses tokio worker threads;
`Arc<str>` rather than `String`; `Copy` plain old data on the event path. `Rc` is never
right here for the same reason.

The profile model is hot-path code — samples arrive at ~1 kHz per thread and
instrumentation events far faster. Intern strings and stacks; do not allocate per event.
Correctness first, but do not design something that obviously cannot take the volume.

## Logging

`tracing` in every crate, one convention. This is for debugging Flambé itself and never
mixes with profile data.

**Never write to stdout or stderr.** The TUI owns the terminal and a stray `println!`
corrupts the display. Logs go to the macOS unified log and a rotating file, both set up
by the `flambe` binary. This also means `eprintln!` debugging is not available to you
here — reach for `log stream` or the log file instead.

- `error!` with `critical = true` — unrecoverable; we are aborting or the session is lost.
  (`tracing` has no CRITICAL level; do not invent one.)
- `error!` — a recoverable failure we carried on from.
- `warn!` — anything unexpected that did not fail.
- `info!` — significant events: attach, detach, capture start/freeze, instrument/uninstrument.
- `debug!` — at least one on most meaningful execution paths.

**Do not log in per-event or per-sample paths.** A `debug!` in the drain loop is an
allocation and a lock in the hottest code in the project. Count instead, and report the
counters at `info!` on capture freeze. Use spans for sessions and captures so events carry
pid and capture id without threading them by hand.

## Verification

Run `cargo test` and `cargo clippy` from the repo root before reporting work complete, and
say plainly if something fails. The integration tests in `flambe-aquisition` build a
small C target and attach to it, so they need `cc` and take a few seconds; they are the
ones that would actually catch an acquisition regression. Profiling work is easy to
get subtly wrong and hard to check by eye — when you claim a measurement is right, say
how you confirmed it. Do not report a milestone as done on the strength of code that
compiles.

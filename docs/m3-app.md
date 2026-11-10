# M3, slice 1 — the application model, the binary and a bare TUI

Status: **done** (2026-11-08). This is the first of M3's slices: the store, acquisition as an
effect, logging, and `space` record/freeze against a live process. The views (thread
lanes, the flame graph, the call tree) are later slices.

Reproduce:

```sh
cargo test                                   # everything below except the live run
cargo run --example demo-target             # prints pid=<N>; leave it running
cargo run -p flambe -- attach <N>            # in another terminal: space, wait, space, q
log stream --level debug --predicate 'subsystem == "dev.flambe"'   # in another terminal
```

## What exists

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
- **Exit when a detach hangs.** If the actor hangs in a detach, `q` cannot get out. Nothing
  has hung yet, so there is no timeout.

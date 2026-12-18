---
name: flambe-verification
description: How to prove a change to Flambé works. Use this before you report any Flambé work as done, fixed or complete, and whenever you decide how to test something. That includes writing or choosing tests, checking a bug fix, running the flambe binary against the demo target, driving Flambé through its MCP server or IPC socket, writing E2E tests that run it headless, reading Flambé's logs to confirm behaviour, and checking that a measurement is right. Use it even when the user only asks "does it work?" or "is this done?".
---

# Verifying Flambé changes

## Pick the cheapest test that covers the change

The order of preference is **unit > integration > E2E > manual**. Use the
first one that covers the behaviour, and stop there. A lower rung is faster, more deterministic and
stays in the suite, so it guards against regressions. A manual check proves something
once.

**Unit tests** are the default. They cover:

- reducer behaviour (`crates/flambe-app/tests/reducer.rs`; the TUI's own reducer in
  `crates/flambe-tui/tests/store.rs`)
- projections and the profile model
- UI components, each from its props alone, as the `flambe-ui-components` skill
  describes. `crates/flambe-tui/tests/timeline.rs` shows the pattern.

`flambe_acquisition::testing` has `Scripted` backends and `session_with` for building sessions without a process. Crates that may not depend on acquisition (`flambe-tui`) build captures with `flambe_core::testing` instead.

**Doctests are not tests.** A doctest is a live code example: it shows how to use an
item, and `cargo test` keeps it compiling. Write one only where an example explains the
item better than prose does, and use them sparingly, as they are slow to build and run
and slow `just test` down. Keep an example short and typical, with an assert or two
that show what the call returns. Edge cases, error cases, regression tests and tests of
a bug fix go in unit tests, never in an example. When an item needs both, show the
common case in the docs and test the rest in its module's `#[cfg(test)] mod tests`.
Hide setup lines with `# `, and give each doctest that binds a socket its own name:
edition 2024 runs a crate's doctests in one process.

**Integration tests** are for behaviour that needs a real process. The tests in
`crates/flambe-acquisition/tests/` build a small C target and attach to it. They need `cc`
and take a few seconds, and they are the ones that would catch an acquisition
regression. `crates/flambe-app/tests/store.rs` sits in between: it runs the real store,
tokio and the acquisition thread against a scripted backend, with no terminal and no
process. Reach for it when the behaviour depends on effects or threading rather than
on the reducer alone.

**E2E tests** run the real `flambe` binary headless and drive it over its socket. Use
them for what the lower rungs can't reach:

- a live attach through the binary: CLI, logging, the acquisition thread, a real target
- the whole loop a user runs (attach, record, freeze, select), checked on the model.
  New E2E tests do not assert on the screen: the UI is covered at the component
  boundary (see the `flambe-ui-components` skill).
- process lifecycle, such as the target exiting mid-capture (issue #1), or Flambé
  detaching cleanly on quit

`crates/flambe/tests/remote.rs` is the pattern to copy. It starts the `demo-target`
example (cargo builds it beside the binary, under `examples/`), runs
`flambe serve --attach <pid> --socket <tmp>`, and drives it with `flambe_remote::Client`:

- `client.intent(Intent::…)` sends what a keypress would: an application
  `flambe_core::Intent`, or a TUI one (`flambe_tui::Intent::Focus`). It returns at once.
- `client.wait_until(timeout, |model| …)` polls the state (the application's model and
  the TUI's, flattened into one JSON object), until a
  condition holds. **Never `sleep` and then assert.** Wait for a condition with a
  deadline, and wait for an error `notice` too, so a failed attach fails fast with the
  model in the message.
- `client.screen(w, h)` returns the TUI drawn at that size.
- End by sending `Intent::Quit` and asserting that the process exits 0. Wrap each child
  in a guard that kills it on drop, so a failed assert leaves nothing running.

`crates/flambe/tests/mcp.rs` does the same through `flambe mcp`. Only extend it for
changes to the MCP adapter itself. For anything else, `remote.rs` is cheaper and gives
better messages. Both are live tests and run in `just test`, as the acquisition crate's
do. The wire format is in [docs/remote-control.md](../../../docs/remote-control.md).

**Manual** is only for what no test reaches: real terminal handling (key events,
resizing, colours), and a one-off look at something before deciding what to test.

If a manual check finds a bug, try to pin the bug down with a test on a lower rung
before you fix it. An E2E test over the socket counts.

## Always, before reporting done

Run both of these from the repo root:

```sh
just test              # cargo test --workspace --all-features; `--lib` while iterating
cargo clippy --workspace --all-targets --all-features -- -D warnings
```

Treat clippy warnings as failures. If anything fails, say so plainly and show the
output. Never report a milestone as done because the code compiles.

## The manual recipe

Use this only when the rungs above don't cover the change. **Drive Flambé yourself
through MCP.** Don't hand the user steps to follow.

1. Start the target in the background with `just run-example`. It prints `pid=<N>` and
   runs until it is killed. Two threads call
   `flambe_probe_a -> flambe_probe_b -> flambe_probe_c` in a loop, and `--sleeper` adds a
   third thread that blocks half the time.
2. Drive Flambé with the `flambe` MCP server's tools:
   - `intent` with `{"Attach":{"pid":N}}`, then `wait_for` phase `Idle`.
   - `intent` `ToggleRecording`, then `wait_for` `Recording`. Let it run, send
     `ToggleRecording` again, then `wait_for` `Idle`. A unit variant is the bare
     string. Passing it with its JSON quotes (`"\"ToggleRecording\""`) fails with
     "unknown variant".
   - `state` gives the numbers. `screen` gives what a user would see, at any size.
   - `SelectCall` names a call by `thread`, `depth` and `index` in its row, and only
     in a frozen capture; the model's `selected` shows what took. `Focus` with
     `"Timeline"` or `"Browser"` moves the keys, as `T` and `B` do.
   - `SetViewport` zooms and scrolls: `"Fit"`, `{"Follow":{"per_column":d}}` or
     `{"At":{"start":s,"per_column":d}}`, where a duration is
     `{"secs":…,"nanos":…}`. The model's `viewport` is what took, snapped to a column
     and a zoom step. A recording follows at 10 ms; a freeze fits.
   - A socket path must fit in 104 bytes, so put `--socket` under `/tmp`, not the
     scratchpad.
   - Finish with `Detach`, not `Quit`. `Quit` ends the headless Flambé the MCP server
     owns, and the tools then fail until the server reconnects.

   With no `--socket`, `flambe mcp` starts and stops a headless Flambé of its own. To
   drive a TUI the user has open, they start it with
   `FLAMBE_REMOTE=/tmp/f.sock just run attach <N>`, and you use an MCP server registered
   with `--socket /tmp/f.sock`.

   **The server runs the binary it was started with.** `flambe mcp` starts its
   `flambe serve` once, at startup, so a rebuild reaches the tools only after the
   server reconnects (`/mcp`, or a Claude Code restart). Before a check, compare the
   start time of the running `flambe mcp` (`ps -o lstart= -p <pid>`) with the mtime of
   `target/debug/flambe`.

   **If the `flambe` tools are not available**, ask the user to register the server and
   restart Claude Code:
   `cargo build -p flambe && claude mcp add flambe -- "$PWD/target/debug/flambe" mcp`.
   If it is registered but "failed to connect" (`CONNECTION_CLOSED`), run
   `claude mcp get flambe`. The usual causes are a missing `mcp` argument, which runs
   the TUI instead, and a relative path. Until it is registered, get the same results
   with `just serve --attach <N> --socket /tmp/f.sock` in the background, sending
   request lines with `socat` or `nc -U` (see docs/remote-control.md).

3. Read Flambé's own logs. It never prints to the terminal.
   - `just log` streams the unified log (subsystem `dev.flambe`).
   - The file sink is `~/Library/Logs/flambe/flambe.log.<date>`. Every intent sent over
     MCP is logged at `info`.
   - `FLAMBE_LOG=debug` raises the level. The default is `info`.
4. Clean up. Kill `demo-target` and any `flambe serve` you started, and check with
   `pgrep -fl flambe`. The MCP server's own `flambe mcp` and `flambe serve` pair is
   expected to stay.

Expected values you can check against:

- About 2,000 thread states (`counts.thread_switches`) a second, from two busy
  threads polled at 1 kHz. With `--sleeper`, about 3,000: the sleeper is polled
  while it sleeps too, as waiting.
- `counts.samples` is always 0. The agent polls thread states and never samples
  stacks (docs/design.md, 2026-11-13).
- With `--sleeper`, its lane alternates `█` and `░` with a 400 ms period.
- The freeze log line reports the same counts as the frozen capture in `state`.

**Only hand steps to the user for real terminal behaviour**, such as key handling,
resizing or colours, which remote control does not exercise. Then give the exact
steps: which terminal, which keys, in what order, and what they should see. Either
way, read the log yourself and report what it shows. Don't claim a check passed until
you have seen evidence of it.

If a check was worth doing once by hand, consider making it an E2E test so it is
checked every time.

## Measurements

Profiling work is easy to get subtly wrong and hard to check by eye. When you claim a
measurement is right, say how you confirmed it, for example: "the header count matched
the freeze log", "about 2,000/s with two threads at 1 kHz", or "the integration test
asserts it".

---
name: verification
description: How to prove a change to Flambé works. Use this before you report any Flambé work as done, fixed or complete, and whenever you decide how to test something. That includes writing or choosing tests, checking a bug fix, running the flambe binary against the demo target, reading Flambé's logs to confirm behaviour, and checking that a measurement is right. Use it even when the user only asks "does it work?" or "is this done?".
---

# Verifying Flambé changes

## Pick the cheapest test that covers the change

The order of preference is **unit > integration > E2E > manual**. Use the first one that
covers the behaviour, and stop there. A lower rung is faster, more deterministic and
stays in the suite, so it guards against regressions. A manual check proves something
once.

**Unit tests** are the default. They cover:

- reducer behaviour (`crates/flambe-app/tests/reducer.rs`)
- projections and the profile model
- views

Draw a view into ratatui's `TestBackend` from a plain model and assert on the screen
text. `crates/flambe-tui/tests/shell.rs` shows the pattern. `flambe_aquisition::testing`
has `Scripted` backends and `session_with` for building sessions without a process.

**Integration tests** are for behaviour that needs a real process. The tests in
`crates/flambe-aquisition/tests/` build a small C target and attach to it. They need `cc`
and take a few seconds, and they are the ones that would catch an acquisition
regression. `crates/flambe-app/tests/store.rs` sits in between: it runs the real store,
tokio and the acquisition thread against a scripted backend, with no terminal and no
process. Reach for it when the behaviour depends on effects or threading rather than
on the reducer alone.

**E2E or manual** is only for what the lower rungs can't reach:

- real terminal handling
- a live attach through the `flambe` binary
- process lifecycle, such as the target exiting mid-capture (issue #1)

If a manual check finds a bug, try to pin the bug down with a test on a lower rung
before you fix it.

## Always, before reporting done

Run both of these from the repo root:

```sh
just test              # cargo test --workspace --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
```

Treat clippy warnings as failures. If anything fails, say so plainly and show the
output. Never report a milestone as done because the code compiles.

## The manual recipe

Use this only when the rungs above don't cover the change.

1. In one terminal, run `just run-example`. This starts `demo-target`, which prints
   `pid=<N>` and runs until Ctrl-C. Two threads call
   `flambe_probe_a -> flambe_probe_b -> flambe_probe_c` in a loop.
2. In another terminal, run `just run attach <N>`. The TUI owns that terminal.
3. Read Flambé's own logs. It never prints to the terminal.
   - `just log` streams the unified log (subsystem `dev.flambe`).
   - The file sink is `~/Library/Logs/flambe/flambe.log.<date>`.
   - `FLAMBE_LOG=debug just run attach <N>` raises the level. The default is `info`.

Expected values you can check against:

- About 2,000 samples a second in the header, from two busy threads sampled at 1 kHz.
- The freeze log line reports the same sample count as the frozen capture.

**Who presses the keys.** You can't drive the interactive TUI from here. Give the user
the exact steps (which terminal, which keys, in what order, and what they should see).
Then read the log file yourself and report what it shows. Don't claim a manual check
passed until you have seen evidence of it.

## Measurements

Profiling work is easy to get subtly wrong and hard to check by eye. When you claim a
measurement is right, say how you confirmed it, for example: "the header count matched
the freeze log", "about 2,000/s with two threads at 1 kHz", or "the integration test
asserts it".

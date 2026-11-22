---
name: flambe-logging
description: Flambé's tracing and logging conventions. Use this whenever you add, change or remove a tracing call (error!, warn!, info!, debug!, spans), add a meaningful new code path that should log, set up or touch log sinks, or debug Flambé through its own logs. Use it in any crate, and even if the user only says "add some logging" or "why isn't this showing up in the log".
---

# Flambé logging

Every crate uses `tracing`, with one convention. These logs are for debugging Flambé
itself and never mix with profile data.

## Never stdout or stderr

The TUI owns the terminal, and a stray `println!` corrupts the display. Logs go to two
sinks, both set up by the `flambe` binary:

- the macOS unified log (subsystem `dev.flambe`; stream it with `just log`)
- a rotating file at `~/Library/Logs/flambe/flambe.log.<date>`

The filter is `FLAMBE_LOG`, which defaults to `info`. `eprintln!` debugging is not
available. Use `log stream` or the log file instead. Examples are the exception: they
may print, because they are not the TUI.

## Levels

| Level                           | Use for                                                                                                    |
| ------------------------------- | ---------------------------------------------------------------------------------------------------------- |
| `error!` with `critical = true` | Unrecoverable. We are aborting, or the session is lost. `tracing` has no CRITICAL level; don't invent one. |
| `error!`                        | A recoverable failure we carried on from.                                                                  |
| `warn!`                         | Anything unexpected that did not fail.                                                                     |
| `info!`                         | Significant events: attach, detach, capture start and freeze, instrument and uninstrument.                 |
| `debug!`                        | Put at least one on most meaningful execution paths.                                                       |

## Not in per-event or per-sample paths

A `debug!` in the drain loop is an allocation and a lock in the hottest code in the
project. Count instead, and report the counters at `info!` when the capture freezes.

## Spans

Use spans for sessions and captures, so that events carry the pid and capture id
without you passing them through by hand.

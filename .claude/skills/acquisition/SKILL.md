---
name: acquisition
description: Rules for Flambé's acquisition layer, which is how events get out of a live process. Use this whenever you touch flambe-aquisition or anything that produces or consumes events, such as the sampler, a backend (Frida, DTrace, samply), the Backend trait, EventKind, EventLog, the profile model, Gecko import, interning, or the drain loop. Also use it when attach, task_for_pid, SIP, code signing or entitlements come up, or when performance on the event path is the question, even if the user doesn't name the crate.
---

# Flambé acquisition

`flambe-aquisition` gets samples and instrumentation events out of a running process.
Its structure is the part of Flambé that is hardest to change later, so these rules are
load-bearing. The crate is spelt `flambe-aquisition` on disk; match that rather than
correcting it.

## Samples and instrumentation are one timeline

They are two `EventKind`s in one event stream, correlated by timestamp, thread and cpu.
They are never two parallel subsystems with two data models. This is the load-bearing
decision in the codebase, because every view Flambé will have depends on being able to
line an exact instrumented call up against the samples around it.

## Everything goes behind the `Backend` trait

Nothing above `flambe-aquisition` may know whether events came from Frida, DTrace or the
sampler. This is not speculative generality. It is the design, and it is what keeps a
future Linux or Windows backend possible.

## The hot path

Samples arrive at about 1 kHz per thread, and instrumentation events arrive far faster.

- Intern strings and stacks.
- Don't allocate per event.
- Use `Copy` plain old data on the event path.
- Don't log per event. A `debug!` in the drain loop is an allocation and a lock in the
  hottest code in the project. Count instead, and report the counters at `info!` when
  the capture freezes (see the `logging` skill).

Correctness comes first, but don't design something that obviously can't handle the
volume.

Types here that could end up in the store also follow the value rules in the
`architecture` skill. `EventLog`'s flat row `Vec` is the one named exception.

## Build on existing engines

Use samply and the Gecko profile format for sampling, and Frida or DTrace for
instrumentation. Writing a sampler or a profile format from scratch needs a
justification in PLAN.md, not just a preference.

## Platform reality

macOS on Apple Silicon is the only supported target. Every instrumentation approach
runs into SIP, code signing, hardened runtime, `task_for_pid` or `sudo` somewhere.

- When you write or change acquisition code, record in `docs/` which permissions it
  actually needed, not only that it worked. `docs/m1-acquisition.md` and
  `docs/spike-instrumentation.md` show the form.
- "It worked on my machine with SIP disabled" is a finding, not a success.
- Do not quietly widen the platform claims in README.md.

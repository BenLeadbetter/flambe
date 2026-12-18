---
name: flambe-acquisition
description: Rules for Flambé's acquisition layer, which is how events get out of a live process. Use this whenever you touch flambe-acquisition or anything that produces or consumes events, such as the sampler, a backend (Frida, DTrace, samply), the Backend trait, EventKind, EventLog, the profile model, Gecko import, interning, or the drain loop. Also use it when attach, task_for_pid, SIP, code signing or entitlements come up, or when performance on the event path is the question, even if the user doesn't name the crate.
---

# Flambé acquisition

`flambe-acquisition` gets instrumentation events and thread states out of a running
process.
Its structure is the part of Flambé that is hardest to change later, so these rules are
load-bearing. The crate is spelt `flambe-acquisition` on disk; match that rather than
correcting it.

The values it produces are `flambe-core`'s, not its own: the event and capture model
(`Event`, `EventLog`, `Capture`, the `Recorder` that writes one, interning, the call and
state indexes) and the projections over a capture live in `flambe-core`, so a crate can
read a capture without depending on acquisition. Acquisition keeps the services: the
`Backend` trait and backends, `Session` and its ingest, symbols, the call tree and the
formats. `flambe_core::testing` writes fixture captures for crates that cannot run a
session; `tests/fixtures.rs` here holds them to what a session makes of the same script,
so a change to how a session records a capture must be mirrored there.

## Every event is on one timeline

Instrumentation events and polled thread states are `EventKind`s in one event stream,
correlated by timestamp, thread and cpu. They are never parallel subsystems with
separate data models. This is the load-bearing decision in the codebase, because the
views line an exact instrumented call up against what its thread was doing.

**The live backend does not sample stacks.** Since 2026-11-13 the views draw
instrumented calls only, so the Frida agent polls run states (`thread_info`, no
suspend, no stack walk). `EventKind::Sample`, `CallTree` and Gecko import/export remain
for offline profiles. Bringing a stack sampler back is a design change for the user to
make, not an optimisation.

## Everything goes behind the `Backend` trait

Nothing above `flambe-acquisition` may know whether events came from Frida, DTrace or the
sampler. This is not speculative generality. It is the design, and it is what keeps a
future Linux or Windows backend possible.

## The hot path

Thread states arrive at about 1 kHz per thread, and instrumentation events arrive far
faster.

- Intern strings and stacks.
- Don't allocate per event.
- Use `Copy` plain old data on the event path.
- Don't log per event. A `debug!` in the drain loop is an allocation and a lock in the
  hottest code in the project. Count instead, and report the counters at `info!` when
  the capture freezes (see the `flambe-logging` skill).

Correctness comes first, but don't design something that obviously can't handle the
volume.

Types here that could end up in the store also follow the value rules in the
`flambe-architecture` skill. `EventLog`'s flat row `Vec` is the one named exception.

## Build on existing engines

Use the Gecko profile format for interchange, and Frida or DTrace for
instrumentation. Writing a sampler or a profile format from scratch needs a
justification in docs/design.md, not just a preference.

## Events travel by shared memory; RPC is for control

The agent's rings live in a region the host creates and maps (`src/shared/`), and the
host reads them where they lie. Never send event data back over Frida RPC: as JSON it
capped Flambé at ~230k events/s (`docs/spike-shared-memory.md`). The `drain` RPC is
only the fallback for when the agent cannot map the region.

The record layout and commit protocol are defined once, in `src/shared/ring.rs`, and the
C writer in `backends/frida/probe.c` must match it. Change both together and bump
`ring::VERSION`. The per-platform part is only creating and mapping a named region
(`shared/posix.rs`; Windows would be a named file mapping), so keep everything else
platform-neutral.

The probe's stack walk is written twice too, both in the `flambe-walk` crate: in C
(`walk.c`, which the host puts ahead of `probe.c`) and in assembly (`arm64.s`, which the
host copies into the target). Change both together; `flambe-walk`'s tests compile
`walk.c` natively and hold the assembly to it bit for bit.

## Platform reality

macOS on Apple Silicon is the only supported target. Every instrumentation approach
runs into SIP, code signing, hardened runtime, `task_for_pid` or `sudo` somewhere.

- When you write or change acquisition code, record in `docs/` which permissions it
  actually needed, not only that it worked. `docs/m1-acquisition.md` and
  `docs/spike-instrumentation.md` show the form.
- "It worked on my machine with SIP disabled" is a finding, not a success.
- Do not quietly widen the platform claims in README.md.

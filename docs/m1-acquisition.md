# M1 — the acquisition layer

**Status: done.** `flambe-acquisition` implements the `Backend` trait, a Frida
instrumentation backend, a sampling backend that rides in the same agent, the
capture model, and symbolication. Everything below was measured on this machine,
unprivileged, with SIP enabled.

> **2026-11-13: the stack sampler described here has been removed.** The views now
> draw instrumented calls only, so the agent polls thread run states instead
> (`thread_info`, no suspend, no stack walk). The sampler sections below are a
> record of what was built and measured; `m1-measure` no longer reproduces their
> numbers. The poll is measured in [m3-app.md](m3-app.md), slice 3.

> M0 asked _can we get selective entry/exit events out of a live process?_ and
> answered yes. M1 asks the follow-up design.md never let it dodge: **can samples
> and instrumentation actually be put on one timeline, and what does it cost?**

Reproduce the numbers with `cargo run --release --example m1-measure`; the claims
are asserted in `crates/flambe-acquisition/tests/acquisition.rs`. Which code runs
on which thread, and what that permits, is in
[acquisition-threading.md](acquisition-threading.md).

## Permissions: nothing beyond M0

| Requirement                           | M0                                                       | M1               |
| ------------------------------------- | -------------------------------------------------------- | ---------------- |
| `sudo`                                | no                                                       | no               |
| SIP                                   | may stay enabled                                         | may stay enabled |
| Entitlements on a non-hardened target | none                                                     | none             |
| Entitlements on a hardened target     | `get-task-allow` + `cs.allow-unsigned-executable-memory` | unchanged        |

The sampler adds no permission requirement, and that is a consequence of where it
runs rather than luck. It executes **inside the target**, so `task_threads`,
`thread_suspend` and `thread_get_state` are calls the process makes against its
own task — no `task_for_pid`, no additional entitlement. The one new thing the
_host_ does is read Mach-O files from disk to symbolicate, which needs nothing at
all.

## What the sampler is, and why

design.md §9 Q5 asked whether to consume `samply` as a library, shell out to it, or
reimplement. **None of the three.** The reasoning, in the order it actually
mattered:

1. **One timeline is the requirement, and it is the hard part.** M0 measured that
   two backends disagree on both the clock and the thread identity, and that
   reconciling them needs an explicit conversion. A sampler that shares the
   instrumentation agent needs _no_ conversion: the same `CLOCK_UPTIME_RAW` read
   in the same process, and Mach thread ports on both sides. Every other option
   reintroduces the conversion this milestone exists to avoid.
2. **`samply` is not consumable as a library.** Its macOS sampling machinery is
   in the binary crate, not in `framehop`/`wholesym`. Shelling out to it means a
   second `task_for_pid` attachment to a process Frida is already inside, a
   profile that only lands when recording stops, and a Gecko import — which is
   M2's work, not M1's.
3. So the sampler is **a thread inside the target**, created by the agent's
   `CModule`. It walks each thread in turn: suspend, read `ARM_THREAD_STATE64`,
   unwind, resume.

### The unwinder

Gum's own backtracer was tried first and rejected on evidence, not taste: given a
foreign thread's `cpu_context` it returns **one frame**. It cannot establish that
thread's stack bounds, so it stops after the link register. `Backtracer.FUZZY`
returns 6–11 frames by scanning the stack for plausible code addresses, which is
a guess dressed as data.

So the agent walks the frame-pointer chain itself. This is not "writing an
unwinder": Apple's arm64 ABI _requires_ x29 to hold a valid frame pointer at every
call boundary, so each frame the walk produces is one the ABI says is there. The
walk is bounded by the thread's real stack, obtained from
`pthread_get_stackaddr_np`/`pthread_get_stacksize_np` via
`pthread_from_mach_thread_np`, so a corrupt chain terminates the walk instead of
faulting the target.

What it costs us: a frame built by hand-written assembly or by a JIT that does not
honour the ABI ends the walk early. That is the known limit, and stacks cut short
are counted (`IngestStats::truncated_stacks`) rather than presented as complete.

## Sampling and instrumentation interact — once, visibly

This is the finding M1 would not have made without running both at the same time.

**Instrumenting a function removes one frame from stacks sampled through it.**
Gum replaces the return address in an instrumented function's frame with a
pointer into its own return trampoline, and hides that memory from range
enumeration. So a stack sampled through instrumented `B` reads:

```
flambe_probe_c          <- leaf
flambe_probe_b
<probe trampoline>      <- where flambe_probe_a should be
run_loop
main
```

`flambe_probe_a` is not recoverable from that stack while the probe is attached;
gum holds the real return address in its own per-thread invocation stack, which
the sampler — running on a different thread — cannot read.

Flambé names it rather than hiding it. Dropping the frame would silently join
`flambe_probe_b` to `run_loop` and produce a call tree that is wrong without
looking wrong. The frame is identified by position — an address in no module,
directly outside a frame inside an instrumented function — and interned as
`<probe trampoline>`; addresses in no module with no such neighbour become
`<unmapped>`. Both are counted per capture.

The consolation is real rather than rhetorical: the frame is only lost where
instrumentation is giving exact entry/exit events for that same function, so the
information is not gone from the capture, only from one projection of it. That is
what "two kinds of evidence about one timeline" buys.

## Symbolication

Resolution runs **host-side first**, reading the Mach-O from disk with the full
symbol table — M0's constraint, since an ordinary Rust function is a local symbol
that no export walk will find. What the host cannot read, the agent names in a
**batched** round trip after the drain, never per frame.

Both halves are needed, and which one covers a module is not guessable: on macOS
15.7.7, `/usr/lib/system/libsystem_kernel.dylib` exists on disk while
`/usr/lib/libc++.1.dylib` does not — it lives only in the dyld shared cache. The
agent reaches the second; only the host reaches local symbols in the target.

`DebugSymbol.fromAddress` is deliberately unused. Measured against a shared-cache
address it returned a null name _and_ a null module, so it reports "no symbol" for
code that is perfectly symbolicable. The agent walks `Module.enumerateSymbols()`
instead, cached and binary-searched per module.

### A trap worth writing down

`object`'s `Object::relative_address_base()` **returns a hard-coded 0 for
Mach-O**. Taking it at face value put every host-resolved address 4 GiB out for a
position-independent executable, because a Mach-O's preferred base is `__TEXT`'s
vmaddr (`0x1_0000_0000`), not zero.

The interesting part is how it surfaced. The integration test that unwinds and
symbolicates sampled stacks **passed** with the bug present, because the agent's
own symbol lookup quietly corrected every name the host got wrong. It only became
visible when `Interceptor.attach` was handed the bad address and refused with
`access violation accessing 0x204267d54`. The test now asserts that host-side
resolution lands inside the right module, and `symbols.rs` has a unit test pinning
the preferred base against a real binary — because a fallback that hides a broken
primary is worse than no fallback.

## Three defects in the `frida` crate (0.17.2), beyond M0's

M0 recorded that the streaming `send()` path is unsound. Two more surfaced here,
both of which make the crate work exactly once and then stop:

**`DeviceManager::drop` closes the process-wide manager.** It calls
`frida_device_manager_close_sync`. Obtain one per session and the _second_
`attach` in the same process fails with a bare `Failed to attach`. Flambé keeps
one leaked, process-wide manager behind a mutex.

**`Exports::call` blocks forever without a registered message handler.** RPC
replies are routed only from the callback that `handle_message` installs, so
without one even `setup` never returns. A handler must be registered even though
the streaming path it exists for is the unsound one. Flambé registers a
zero-sized handler with an empty body: the agent never calls `send()`, and a
handler that reads neither `self` nor the message cannot act on the mistyped
pointer if a message does arrive. The cost is that agent-side exceptions are
invisible; they surface as the failed RPC that caused them.

**The RPC path discards binary payloads.** This is the one that matters for
design.md §9 Q12: Frida itself has no problem carrying binary — an
`ArrayBuffer` returned from an `rpc.exports` function travels as the message's
`GBytes` blob, alongside the JSON — but the crate drops it. Its internal
`on_message` forwards `(message, None)`, and `Exports::call` then ignores the
data slot of the channel tuple it receives. So the blocker on a binary drain is
the _Rust binding_, not Frida and not the agent.

The same function pins M0's unsoundness to a line, and it is worse than
"streaming is unreliable". `handle_message` always registers `user_data` as a
`*mut CallbackHandler`; `call_on_message` casts it back to that for a
`frida:rpc` message and to `*mut I` — the caller's handler type — for every
other message. Any `send()` from the agent is therefore type confusion, not a
missing feature. Using `send()` to get binary out is not an option while that
stands.

### `frida-helper` lifetime

M0 found helpers leaking one per session, 55 accumulated over the spike. Obtaining
the `Frida` runtime and the `DeviceManager` **once per process** rather than once
per session largely fixes it — the leak stops being proportional to the number of
sessions. See [the measurements](#frida-helper-processes) for what is actually
left over, which is not zero.

## Measurements

`cargo run --release --example m1-measure`, unprivileged, SIP enabled, on the
same machine M0 used (macOS 15.7.7, Apple Silicon — see
[docs/spike-instrumentation.md](spike-instrumentation.md) for the full table),
with nothing else running. Every throughput figure is the **median of three runs, with
the configurations interleaved** rather than run in blocks — doing it the naive
way produced a table in which attaching a profiler made the target 6% faster,
which is an artefact of a cold page cache and a CPU still ramping on whichever
configuration went first.

### Sampling cadence

Two threads, 1 kHz requested:

|                       |                       |
| --------------------- | --------------------- |
| achieved              | **998 Hz per thread** |
| inter-sample gap, p50 | 999 µs                |
| p95                   | 1046 µs               |
| worst                 | 5784 µs               |
| samples dropped       | 0                     |

The pacing is against an absolute deadline rather than "sleep N after each
pass", which is why the median lands on the nominal interval instead of drifting
by however long a pass took. The tail is the sampler being descheduled; it is
recorded in the timestamps rather than assumed away, so a projection can see the
gap.

For contrast, the same loop driven from JavaScript with `setTimeout` — the
obvious first implementation — measured p50 1330 µs for a 1 ms request and a
worst case of 55 ms. A 55 ms hole in a sampling profile is a lie about
occupancy, and it is the reason the sampler is compiled C.

### What it costs the target

The target runs an `A → B → C` chain on two threads; the figure is calls per
second of that chain, measured over a window bracketed by the target's own
counter readings.

| configuration                | calls/s | vs unattached |
| ---------------------------- | ------: | ------------: |
| unattached                   |  37 998 |             — |
| attached, not recording      |  38 042 |         +0.1% |
| sampling at 200 Hz           |  37 614 |         −1.0% |
| sampling at 1 kHz            |  39 624 |         +4.3% |
| sampling at 4 kHz            |  38 744 |         +2.0% |
| sampling at 1 kHz + 2 probes |  39 083 |         +2.9% |

**The sampler's cost is below this measurement's noise floor, which is about
±4%.** That is a claim about the measurement as much as about the sampler, so it
is worth saying how it was checked rather than asserting it: the cost was
computed at three sampling rates spanning 20×, and if suspending threads were
the expensive thing, 4 kHz would cost twenty times what 200 Hz costs. The
implied per-sample costs came out at +25.2 µs, −21.4 µs and −2.6 µs — a spread
of 46.6 µs around zero, i.e. noise with no rate dependence. A single run on a
loaded machine had reported "sampling costs 16%"; the rate sweep is what
identified that as contention rather than a finding.

So: **up to 4 kHz per thread, sampling costs this target nothing measurable.**
That is not the same as "sampling is free" — it is "the cost is smaller than
4% of a two-thread CPU-bound program, and this experiment cannot see below
that."

### Signal responsiveness

Suspending threads to read their registers is the one thing the sampler does
that a target could notice, so it was checked directly: 20 round trips of
SIGUSR1 → the target's main loop acknowledging it.

|                   | answered | p50     | worst   |
| ----------------- | -------- | ------- | ------- |
| not attached      | 20/20    | 1282 µs | 1340 µs |
| sampling at 1 kHz | 20/20    | 1300 µs | 1318 µs |

No penalty. (The ~1.3 ms floor is the harness polling for the acknowledgement,
not the target.)

### Per-boundary probe cost

The table above cannot give a per-boundary figure: four boundaries at tens of
nanoseconds are a rounding error next to a ~50 µs call. So this is measured the
way M0 measured it — with the leaf doing nothing, so the call is almost pure
call-and-return and the probes dominate — three runs, median, no sampling and no
draining.

|                                  |     calls/s |
| -------------------------------- | ----------: |
| unprobed                         | 180 860 121 |
| 2 probes (4 boundaries per call) |  10 071 336 |

**23 ns per instrumented boundary**, and the probes account for ~94% of the
probed call time, so the measurement is not fighting for signal. Across three
sessions the figure ranged 23–43 ns.

> **Correction (issue #33): these figures are wrong.** The harness took its first
> counter reading straight after attaching, and the target publishes one only
> every 100 ms, so the probed window included up to 100 ms of unprobed calls.
> With the harness fixed, the probe costs **~62 ns a boundary**, in line with
> M0's 84 ns. The 2–4× gap discussed below was this bug, not the probe.

That is _cheaper_ than M0's published 84 ns, by roughly 2–4×, and the difference
is not explained. Candidates: M0's target incremented contended `std::atomic`
counters in every function where this one uses plain volatile writes, and M0's
agent used a 24 MiB event ring against this one's 6 MiB, which is the difference
between thrashing L2 and not. Both are guesses; neither has been tested.

What matters for the code is which figure to ship, and Flambé ships M0's:
`ProbeCost::FRIDA_CMODULE` is 84 ns, tagged `CostSource::EstimatedFromProfilingData`. A
too-high figure makes the UI warn too early, which is the safe direction, and
`CostSource::Measured` exists so a session can replace it with a number from the
machine it is actually on.

### Draining

Two instrumented functions on a two-thread target, drained at UI rate:

|                                   |                                                        |
| --------------------------------- | ------------------------------------------------------ |
| events in the capture             | 320 604 (158 220 enters, 158 216 exits, 2 084 samples) |
| drains                            | 18, mean 76.3 ms each                                  |
| throughput                        | **233 472 events/s**                                   |
| share of wall time spent draining | 68%                                                    |
| dropped                           | 0                                                      |

**This is the acquisition layer's real ceiling, and it is not the probe.** At
~233k events/s the drain sustains roughly two instrumented functions running at
M0's 1%-overhead budget of 59k calls/s each. Past that the host falls behind,
the agent's ring wraps, and the capture reports `dropped` — honestly, but the
events are gone.

The cost is not in the Rust host: it is JSON. Events cross the RPC boundary as
flat arrays of numbers, encoded by the agent inside the target and parsed by
`serde_json` here, because the `frida` crate's binary message path is the one
M0 found unsound. The fix is a shared-memory or binary drain, which is why
design.md §9 Q12 exists.

> **2026-11-13:** fixed by a shared-memory drain. On the same measurement a drain now
> takes 0.3 ms rather than 152 ms; see `docs/spike-shared-memory.md`. The JSON drain
> remains as the fallback when the agent cannot map the shared region.

### Symbolication

From the same capture:

|                                  | frames |
| -------------------------------- | -----: |
| ingested                         | 11 483 |
| named from the Mach-O on disk    |  7 270 |
| named by asking the target       |      1 |
| in no loaded module              |  4 212 |
| …of which probe trampolines      |  4 126 |
| stacks cut at the 64-frame limit |      0 |

Every mapped frame got a name. One address needed the target's help — a
shared-cache dylib with no file to read — which is a small number that would be
zero if the fallback did not exist, and that is the point of having it.

The 4 212 unmapped frames are almost entirely the probe-trampoline artefact
described above: two instrumented functions on the stack means two of them per
sample. The 86 that are not are unattributed, and counted rather than hidden.

### `frida-helper` processes

Counted before and after, starting from zero: **one** left after the measurement
harness (~20 attach/detach cycles), **two** after a full `cargo test` (6
sessions). M0 saw one leak _per session_, 55 accumulated over the spike.

So the leak is no longer proportional to sessions — obtaining the runtime and the
device manager once per process rather than once per session is the whole fix —
but it was not zero either. The rest of it (issue #2) was that the leaked device
manager is never closed, and closing it is what tells this process's helper to exit.
It is now closed from `atexit`, which takes about 3 ms, including with a session
still attached. With that, a full `cargo test` leaves **no** orphans. A Flambé killed
with `SIGKILL` still orphans its helper, and Flambé does not reap other processes'
orphans. `flambe_acquisition::frida::helper_process_count()` exists so a session can
look and say so. No permissions beyond the attach itself are involved.

The close is skipped once any call into a target has timed out (next section),
because it would never return. A helper can then outlive Flambé.

#### The helper's directory (issue #40)

The helper is not all that leaks. frida-core writes `frida-helper` (9 MB) and
`frida-agent.dylib` (38 MB) into a directory of their own, under
`~/.cache/frida` (`g_get_user_cache_dir()`, so `$XDG_CACHE_HOME` moves it; root
uses `/private/var/root`), and removes the directory only when the device
manager is closed. Every skipped close used to leave one behind for good: 287 of
them, 13 GB, had built up on one development machine in two weeks.

Flambé now names the directory `flambe-<pid>` itself, through frida-core's
`frida_temporary_directory_always_use`. That symbol is exported but not in
`frida-core.h`; frida-server's `--directory` uses it. A fixed name is still
frida-core's to remove on close (17.9.5, `src/system.vala`). With the pid in the
name:

- **at attach**, Flambé removes every `flambe-<pid>` whose process is gone, on a
  thread of its own. That covers `SIGKILL`, crashes and aborts. Other Frida
  tools' `frida-<hex>` directories are never touched;
- **at exit, with the close skipped**, Flambé removes its own directory itself.
  An orphaned helper still running from it is unaffected;
- **SIGINT, SIGTERM and SIGHUP** make the TUI and `flambe serve` quit cleanly. Left
  to their default, they ended the process without the close, and SIGHUP is what
  closing the terminal window sends.

`frida-<hex>` directories left by Flambé before this change are not removed.
Remove the ones whose `frida-helper` is not running by hand.

### A target that goes away (issue #1)

frida-rust 0.17.2's `Exports::call` posts the RPC and then blocks on a channel with
no timeout. A target that exits or is stopped mid-call never replies, so the agent
thread blocked forever. The acquisition thread was blocked behind it, the detach
queued behind that, and `q` never got out. The stack sample showed exactly that,
and the log of the user's report ends with `capture started` and nothing after it.

Three changes fix it:

- **The agent thread checks `Session::is_detached` around every call.** A target
  that has already exited is reported at once as `AcquisitionError::TargetExited`.
- **No host wait on the agent thread is unbounded.** `FridaBackend::send` gives
  up after `CALL_TIMEOUT` (2 s, over 20× the slowest measured drain). It then
  reports `TargetExited` if the pid is gone, or `Unresponsive` if not, and the
  backend never sends to that thread again. `Drop` leaves a parked agent thread
  where it is, without joining it.
- **The device manager's close at exit is skipped after a timeout.** Closing it
  detaches every session, and detaching from a stopped target waits on that
  target forever. Measured: a `SIGSTOP`ped target hung exit in
  `frida_device_manager_close_sync`.

Either error ends the session (`AcquisitionError::ends_session`). The app freezes
the capture from what was already drained (`Session::freeze_drained`), drops the
session, and the model goes to `Detached` with the error as its notice. Events
from after the last poll are lost: at most one poll interval, 33 ms. A target
that dies while a call is in flight can take the timeout path, so ending the
session can take up to 2 s. Otherwise it happens at the next poll. Both cases are E2E tests in
`crates/flambe/tests/remote.rs`, using `SIGKILL` and `SIGSTOP`.

### Changing a probe on a busy target (issue #32)

Taking a probe off a function two threads were calling ~16M times a second
crashed the target in 12 of 20 runs of 40 cycles. Dropping a session mid-recording
crashed it every time. Gum's source (17.9.5, the version frida 0.17.2 pins) says
why. On macOS it patches code by remapping the page writable, with every thread
running on, and it frees a detached probe's trampoline as soon as the
trampoline's usage counter reads zero. A thread increments that counter only once
it is inside `_gum_function_context_begin_invocation`, and decrements it before it
has run the trampoline's last instructions. So a thread at either end of a
trampoline, or halfway through a prologue being rewritten, ran on into freed or
changed code. The crash reports agree: a worker thread called from
`flambe_probe_b` into a trampoline address that was no longer mapped. Frida
17.27.0 crashes less, but its Interceptor still frees on the same counter check.

Two hazards, two fixes, both in the agent:

- **Probes change with the target's threads held still.** `whileQuiesced`
  suspends every thread but Frida's and the poller's. A thread whose pc is outside
  every module (in a trampoline, Gum or the CModule), or within the prologue
  being patched, is let run on for 20 µs and held again, until none is. Only then
  does the agent attach or detach and flush, and then it resumes them all. A
  thread still inside the probed function keeps Gum's counter up, so Gum frees
  that trampoline at a later flush. The race is narrowed to the last few
  instructions of a trampoline only those threads can still be in, not closed.
- **Unloading the agent stops the poller and takes the probes off first.**
  Unloading frees the CModule. The poller thread, which sleeps inside it, woke in
  freed code. Frida calls `rpc.exports.dispose` on unload, and that now stops the
  poller and detaches every probe the same held-still way.

Measured over 100 cycles on the `--fast` target: a change now takes 0.6–0.8 ms
(median), up from 0.2–0.4 ms, and 2.4 ms at worst. The probe itself costs nothing
more: nothing is held while the probes stay as they are. Before the fix, both
100-cycle runs lost the target. After it, 25 runs of 150 cycles and every
session drop passed. `churning_probes_on_a_hot_target_does_not_crash_it` and
`dropping_a_recording_session_leaves_the_target_running` in
`tests/acquisition.rs` assert both.

No new permission: `thread_suspend`, `thread_get_state` and `thread_resume` are
calls the target makes against its own task, as the M1 sampler's were.

### Stacks at probe entry (issue #6)

The call-stack tab shows how an instrumented call was reached, callers nobody
instrumented included. So at each entry the probe takes the stack the call was
made from. This is the design [spike-call-stacks.md](spike-call-stacks.md)
settled on, built on the tcc CModule, with the walk itself in assembly the host
copies in (below).

**What the probe does.** At entry it walks the frame-pointer chain from the
caller outwards, at most 64 frames, and stops at the nearest instrumented caller.
Frida swapped that caller's return address for its trampoline, so the walk never
reads a trampoline. Each thread keeps:

- a table of the stacks it has sent (1,024 entries, keyed by a hash of the frames
  and the parent);
- the instrumented calls it is inside.

A stack is sent the first time a thread reaches it. After that the entry record
carries only the stack's id, in the upper 31 bits of `kind`.

**Ids are unique for the session, not per thread.** They come from one atomic add.
A CModule has no compare-and-swap, but it does have an add. So a call in one
capture can refer to a stack sent during an earlier one, and the reuse of a Mach
thread port cannot mix two threads' stacks up. Id 0 means "no stack". The probe
gives it when ids run out, or when the call is 64 instrumented calls deep.

**The stacks ring is a third ring of the same 24-byte records** (`ring::VERSION`
2). A stack of n frames takes n + 1 records in consecutive slots:

- a head record, which holds the frame count and the parent's id;
- one record per frame, which names the stack and its index in it.

So the ring's reader, lap handling and drop accounting apply unchanged. The host
(`backends/frida/stacks.rs`) throws away any stack with a record missing or out of
place. It never delivers a short stack as a whole one.

**A lost stack is sent again.** The probe's table believes every stack it sent
arrived. So when the host throws a stack away, or is lapped on that ring, it bumps
an `epoch` word in the ring's header. A table entry from an older epoch counts as
a miss, and the stack is sent again. Over RPC the agent bumps the epoch itself.

**Stacks are interned when the capture freezes.** A call's stack may arrive in an
earlier drain than the call, or a later one. The reader stops at the first
uncommitted slot, and that slot may be another thread's half-written stack. So the
session keeps every stack sent, and each call (`Slot::stack`) holds the probe's
id. At freeze, the session interns each stack's chain of parents, outermost first,
into the capture's `StackTable`. It names each frame a byte before its return
address, inside the call. It also counts how each function was reached
(`Capture::callers`). A stack whose frames, or whose parent's, never arrived is
"not captured" (`IngestStats::calls_without_stack`). It is never cut short.

**Measured.** Integration target, release build, Apple M3 Pro. `m1-measure` gives
the per-boundary probe cost with b and c instrumented:

| run | `main` | with stacks |
| --- | -----: | ----------: |
| 1   |  61 ns |       66 ns |
| 2   |  68 ns |       62 ns |

In this shape the walks are short. c's walk stops at b after one frame, and b's
reaches `main` in about three. So the stack costs less than the run-to-run noise,
about ±4 ns.

`shared_rings_carry_a_busy_target_without_dropping_anything` still carries every
event with stacks on. Deep walks are where the cost is, and the next section is
what keeps it down.

### The walk in assembly (issue #35)

tcc does not optimise: it keeps every local in memory. That is cheap everywhere in
the probe except the walk, the one loop that runs once per frame. The spike
measured it at ~5.5 ns a frame under tcc and ~1 ns under `cc -O2`.

**So the walk is also written in assembly, and the host copies it in.** The
`flambe-walk` crate holds both walks: the C one, `flambe_walk_c()` (`walk.c`),
which the host puts ahead of `probe.c` for tcc to compile with the rest of the
probe, and the same loop as arm64 assembly (`arm64.s`), which rustc assembles
into the host's own code with `global_asm!`. The host reads those bytes back and
appends them to the agent script, as it does the probe's C. The agent copies them into a page of its own (`loadWalk()`). The probe
calls them through a symbol linked into the CModule, as libSystem's functions
are, once a flag in agent memory says it may.

- **No compiler at run time, nothing shipped.** rustc's own assembler builds it,
  so the bytes are inside the `flambe` binary. A compiled
  probe would have been a Mach-O to build and ship per platform, with Gum's
  structs declared by hand.
- **Position-independent.** The walk branches only to its own labels, and has no
  data, no calls and no literal pool. So its bytes run wherever they are copied
  to. A test copies them into a fresh page in the test process and runs them
  there.
- **No Gum types.** It takes registers (lr, fp, sp, the stack's top, the stop
  fp, where to put the frames, the hash, the frame limit), not a
  `GumCpuContext`. So a Frida upgrade cannot change what it reads.
- **Tested in the host, against the C itself.** The walk is linked into the
  host, and `flambe-walk`'s build script compiles `walk.c` with the system clang,
  so the tests call both. They must agree bit for bit: the same frame count, the
  same hash, the same frames buffer, and nothing written past what each
  reports. The tests cover a case for each way a walk ends and each bound's
  edge, and 100,000 random chains with random seeds, return addresses from all
  64 bits, random frame limits and stop fps, and saved fps broken in every way
  the bounds must catch. A one-word mistake in either walk fails them in
  milliseconds: each of 15 deliberate ones did, and the tests caught a real one
  while the assembly was written, a mis-split hash constant. The C is compiled
  by clang there and by tcc in the target; it is plain unsigned C, which means
  the same to both, and the check below covers tcc's build.
- **Checked again in the target.** `checkWalk()` runs it and the C walk on
  synthetic frame chains, the same cases, and they must give the same frames and
  the same hash. On any difference the probe keeps the C walk.
- **The C walk is the fallback.** It is used if the host has no walk for the
  target's architecture, the copy fails, the check fails, or the host asks for
  it (`AttachOptions::stack_walk`). The backend reports which walk is in use
  (`FridaBackend::stack_walk`) and logs a warning, with the reason, when it falls
  back. Another architecture needs only its own assembly file in `flambe-walk`.
- **Permissions.** None new on this machine: the page is made executable with
  `Memory.patchCode`, as Frida does for the code it writes into a target. A
  hardened target should need what the tcc probe needs (`get-task-allow`,
  `allow-unsigned-executable-memory`), since both are code Frida writes, but that
  is untested, as is an arm64e target (issue #30). Where it fails, the probe
  falls back to the C walk and says why.

**The bounds check cannot wrap.** The walk tests `f <= top - 16`, not
`f + 16 <= top`: with the latter a corrupt saved fp just below 2^64 wrapped round,
passed, and was read, which would fault the target. Both walks, and both sets of
tests, include that case.

Frida's external toolchain, `CModule`'s `toolchain: 'external'` (system clang,
`-O2`), was tried first. From a host built on frida-core-devkit it never runs
clang, and every compile fails
([frida/frida#3820](https://github.com/frida/frida/issues/3820)). That is fixed
in Frida 17.27.4; see "The external toolchain, revisited" below.

**Measured.** Integration target `--fast --depth N`, release build, Apple M3 Pro,
c instrumented alone so the walk goes to the thread's entry. Added ns per call of
c, median of three interleaved runs (`m1-measure`):

| frames above `flambe_probe_a` | assembled | C (tcc) |
| ----------------------------: | --------: | ------: |
|                             0 |    135 ns |  140 ns |
|                            20 |    141 ns |  193 ns |
|                            50 |    159 ns |  256 ns |
|                     per frame |    0.5 ns |  2.3 ns |

The assembled walk is at the spike's `cc -O2` figure. At 50 frames the stack adds
~25 ns to a call, where tcc's added ~115. tcc's 2.3 ns a frame is below the
spike's 5.5 ns. The shipped C walk is tuned for tcc (`MIX` is a macro), and the
shape differs, which likely accounts for it.
`the_assembled_walk_finds_what_the_c_walk_finds` asserts that both walks find the
same stacks of a 20-deep target in a live process.

### The external toolchain, revisited (spike, 2026-11-24)

frida/frida#3820 is fixed in Frida 17.27.4, so the spike tried the external
toolchain again. **Decision: keep the assembled walk.** clang's walk is as fast,
but it costs every attach a compile and needs a compiler the target can run
(below). The spike's code was not kept.

How it was tried: frida-sys 0.17.2, the latest on crates.io, still pins the
17.9.5 devkit (frida-rust's main is at 17.16.4), so the spike vendored it with
only `FRIDA_VERSION` changed and patched it in with `[patch.crates-io]`. An
attach option had the agent build the whole probe with
`new CModule(source, symbols, { toolchain: 'external' })`, and fall back to tcc,
with Frida's reason, if that threw.

**It works, and clang's walk is as fast as the assembly.** This is the same setup
as the table above, with a column added to `m1-measure`'s depth table. The table
gives the range over three runs, in added ns per call of c:

| frames above `flambe_probe_a` |  assembled |    C (tcc) |  C (clang) |
| ----------------------------: | ---------: | ---------: | ---------: |
|                             0 |    123–141 |    125–140 |    132–142 |
|                            20 |    144–168 |    175–191 |    103–120 |
|                            50 |    151–173 |    236–258 |    145–170 |
|                     per frame | 0.3–0.9 ns | 2.1–2.5 ns | 0.5–0.6 ns |

At depth 0 the three are the same, so the rest of the probe gains nothing
measurable from clang: Frida's interceptor dominates there. clang's figure at
20 frames is below its figure at 0 in every run, which is unexplained.

A live test, like `the_assembled_walk_finds_what_the_c_walk_finds`, found the
same stacks of a 20-deep target with clang's walk as with the assembled one. The
agent's `checkWalk()` also passed the assembled walk against clang's build of
`walk.c`.

**What it costs and needs.** These were found by attaching with the external
toolchain to the integration target, signed each way with
`codesign -s - -o runtime`:

- **Attach time.** Building the probe took 150–800 ms in the target, against
  1–2 ms for tcc. Launch mode pays this again on every relaunch.
- **Permissions: as tcc's.** With hardened runtime, `get-task-allow` +
  `allow-unsigned-executable-memory` is enough. `disable-library-validation` is
  not needed, so Frida maps the built dylib itself rather than `dlopen`ing it.
  With `get-task-allow` alone, the attach fails either way (as M0 found).
- **A compiler, run from the target.** Frida runs `clang` through the
  target's own `PATH`, in a temp dir of the target's. Each of these fell back to
  tcc with Frida's reason: a sandbox denying fork ("Failed to fork"), one denying
  the exec of clang ("Failed to execute child process “clang”") and one denying
  writes to the temp dir. A Mac without the Xcode command-line tools was not
  tried. There, `/usr/bin/clang` is a shim that offers to install them.
- **A process and files in the target.** The compile forks a child of the
  target and writes into its temp dir, which a user can see.

**What it would have bought:** no `arm64.s`, no copy into the target, no
`checkWalk()`, and Linux x86_64 without a second assembly file. If another
architecture becomes real, the order to consider is clang, then the assembled
walk, then tcc.

**Correct on the integration target.** With only c instrumented and `--detour` on
(c reached through b and through `flambe_detour`), a 600 ms capture shows four
distinct stacks: two paths on each of two threads. Every call of c has its stack.
The two paths' counts match b's own count per thread exactly, and no frame is
unmapped. `tests/acquisition.rs` asserts this, and that a stack stopped at an
instrumented b reads as b joined to one of b's own stacks.

**Known gaps:**

- **Shared-cache frames are named approximately.** A frame in a library that lives
  only in the dyld shared cache is named by the agent's fallback. That fallback
  takes the nearest symbol it can enumerate, and the cache's local symbols are
  stripped. So the worker thread's outermost frames read `_pthread_cond_wait`,
  `pthread_cond_broadcast` instead of `_pthread_start`, `thread_start`. This is an
  existing limit of remote symbolication, not of the walk.
- **A thread's state is freed when the thread exits.** When the agent unloads, the
  thread key is deleted first, because its destructor is in the CModule. The state
  of threads still running is then left behind.
- **Untested:** real programs' numbers of distinct stacks, so whether 1,024 entries
  per thread is enough; code without frame pointers, where the walk ends early,
  safely; and arm64e (issue #30).

No new permission. The walk reads only the thread's own stack, and the new calls
(`pthread_key_create`, `pthread_getspecific`, `pthread_get_stackaddr_np`) are calls
the target makes on itself.

## Design decisions this milestone fixed

**Normalisation happens at the backend boundary.** `ClockOffset` and
`ThreadNormaliser` exist so DTrace can be added without moving the conversion
upward. Frida needs neither (`ClockOffset::NONE`, `ThreadNormaliser::identity`),
which is the point: the canonical clock and identity were chosen to be the ones
the cheap path already produces.

**Events are pulled, and captures are published at UI rate.** `Backend::events`
drains into an `EventSink`; `Session::poll` is what the application's effect calls
and it returns one `Arc<Capture>`. No action ever carries a single event. Samples
borrow their frame slice, so draining a million samples allocates nothing per
sample.

**A capture compares by identity.** `PartialEq` on `Capture` is hand-written as
`(id, generation)`. A derived one would deep-compare the event arrays on every
uniflow `Reader` tick.

**Snapshots are cheap by construction.** The event log is a chain of sealed 64 Ki
chunks behind `Arc`s in a persistent vector, so a snapshot copies a root pointer
plus one partial chunk regardless of capture length; the interning tables are
copy-on-write, so an idle frame copies nothing.

**Everything a capture holds is a value.** Not just cheap to clone — free.
Publishing a capture is reference-count bumps and nothing else, which
`flambe-core/tests/value_semantics.rs` asserts by counting allocations through a wrapping
global allocator. That is why the collections inside a capture are `rpds`
persistent structures and its strings are `Arc<str>`; see
[design.md](design.md#value-semantics-everywhere-state-is-stored) for the
convention and its one exception. It also fixed a real cost rather than paying
one: the interning tables were `HashMap`s, and because a capture is published by
sharing them behind an `Arc`, the first interning after every snapshot deep-cloned
the whole table — proportional to the number of distinct functions and stacks,
paid at UI rate, growing for the life of the capture.

**Probe cost travels with the backend and with the capture.** M0's finding was
that instrumentation is budgeted by call _rate_ per function and that the rate is
a property of the backend. `ProbeCost` carries it, says where the figure came from
(`Measured` / `EstimatedFromProfilingData` / `Unknown`), and returns `None` rather than a
plausible number when it does not know.

## What M1 does not establish

- **Behaviour when the chosen function was inlined away.** Still open (design.md
  §9 Q6). The integration target marks its functions `noinline`, exactly as M0's
  did, so this remains untested rather than solved.
- **Scale.** The largest thing exercised is a two-thread C program with 45
  modules and three instrumented functions. design.md §9 Q7 stands.
- **Anything below a ~4% perturbation of a real workload.** That is this
  harness's noise floor, and it is why the sampler's cost is reported as
  "unresolvable" rather than as a number. A quieter method — pinned cores, or
  reading the target's own cycle counters — would be needed to do better, and
  nothing in M1 depends on the answer.
- **arm64e targets.** The unwinder does not strip pointer authentication codes
  from return addresses. Every target tested was arm64, where return addresses
  are unsigned; an arm64e target will unwind badly.
- **CPU attribution.** `Event::cpu` is always `None`. Nothing available without
  kernel scheduling data can say which core an event ran on, so nothing claims to.
  `RunState` comes from sampled `thread_info`, and `BackendInfo` reports
  `SchedulingFidelity::Sampled` so the UI cannot mistake it for kernel trace.
- **DTrace.** Not implemented. The trait is shaped for it — `ClockOffset` and
  `ThreadNormaliser` exist precisely for its two disagreements — but shaping a
  trait for a backend is not the same as having one.
- **The JSON drain ceiling.** Events cross the RPC boundary as JSON numbers,
  because `frida`'s binary path is the unsound one. See the drain figures above
  for where that starts to bind. (**2026-11-13:** replaced by a shared-memory
  drain; see `docs/spike-shared-memory.md`.)

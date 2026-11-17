# M0 — instrumentation viability spike

**Verdict: GO.** Frida clears the M0 exit criterion on this machine with SIP enabled
and without `sudo`. DTrace also works, but only under `sudo`, which disqualifies it as
the primary backend while making it a genuinely useful _secondary_ one — it reaches a
class of target Frida cannot. `xctrace` is ruled out for instrumentation.

> **The question** (design.md §3): can we obtain exact function entry/exit events for a
> chosen subset of functions in an already-running Mach process, on current macOS, under
> normal developer permissions, without relaunching or recompiling the target?

Yes — for targets that are either not hardened-runtime, or hardened with two specific
entitlements. Events carry nanosecond timestamps and Mach thread ports, the instrumented
set can be changed while the target runs, and the cheap probe path costs **~85 ns per
instrumented boundary**.

Everything below is reproducible with `spikes/m0/run-all.sh`; raw output is in
`spikes/m0/results/`.

## Machine under test

|                |                                                                                     |
| -------------- | ----------------------------------------------------------------------------------- |
| OS             | macOS 15.7.7 (24G720)                                                               |
| CPU            | Apple Silicon (arm64)                                                               |
| SIP            | **enabled** — `csrutil status: enabled`                                             |
| Developer mode | enabled                                                                             |
| Frida          | frida-tools 14.10.4 / frida 17.17.0 (Python), frida-core 17.9.5 (Rust crate 0.17.2) |
| Toolchain      | clang 16.0.0, rustc 1.98.1, xctrace 16.0                                            |

Frida is **not** in Homebrew; it was installed with `pip install frida-tools` into
`spikes/m0/.venv`.

## The exit criterion, met

Attached to an already-running, unmodified process (`frida.attach(pid)` — never spawn),
with only `B` and `C` instrumented:

```
B entry
  C entry
  C return
B return
```

`A` never appears. The spike's brief showed `A` in its illustrative output while also asking for
"only `B` and `C`"; this spike took the strict reading — **an event for an
un-instrumented function is a failure**, because over-instrumentation is the easy way to
fake a pass. The brief's literal output is reproducible by instrumenting all three, which
the live-reinstrumentation run does.

Verification is asserted, not eyeballed (`spikes/m0/frida/driver.py`):

- events for any un-instrumented function → fail;
- per-thread stack discipline: every return must match the entry on top of _that
  thread's_ stack → fail otherwise;
- traced entry counts must not exceed the call counts the target itself reports.

## Backend verdicts

| Backend   | Selective entry/exit | Attach to running | sudo         | Verdict                                        |
| --------- | -------------------- | ----------------- | ------------ | ---------------------------------------------- |
| **Frida** | yes                  | yes               | **no**       | **Primary backend.**                           |
| DTrace    | yes                  | yes               | **required** | Secondary — reaches targets Frida cannot       |
| xctrace   | **no**               | yes (sampling)    | no           | Sampling only — not an instrumentation backend |

### DTrace

Unprivileged, it fails before reaching the `pid` provider at all:

```
dtrace: system integrity protection is on, some features will not be available
dtrace: failed to initialize dtrace: DTrace requires additional privileges
```

That alone disqualifies it as _the_ backend. Under `sudo`, with SIP still enabled, it
works well — probes resolve, tracing is selective, and nesting is correct:

```
   ID   PROVIDER            MODULE                    FUNCTION NAME
 3178   pid47357 target-c-O0-adhoc-gta                       B entry
 3179   pid47357 target-c-O0-adhoc-gta                       C entry
...
3337787876375 1788785081940953216 14329074 entry B
3337787877416 1788785081940954133 14329074 entry C
3337842921458 1788785081995999467 14329074 return C
3337842924791 1788785081996001759 14329074 return B
```

74–75 matched entry/return pairs for `B` and `C` in a 4-second window, and nothing else.

A caution about how that was established. An earlier version of the D script declared
`pid$target::A:entry` as a "canary" for over-instrumentation and duly reported DTrace as
non-selective when it fired. That was a bug in the spike, not in DTrace: with DTrace you
get exactly the probes you name, so a probe you asked for firing proves nothing. The
clause was removed; selectivity is now shown by naming only `B` and `C`.

### xctrace

Attaches to a running pid and samples fine, unprivileged, with SIP on. But no instrument
takes an arbitrary function and reports its entry/exit: `System Call Trace` and
`Thread State Trace` are kernel-event instruments, and `os_signpost` requires the target
to have been instrumented at build time — which is the recompilation M0 forbids. Closed
as a sampling option only.

### Where DTrace beats Frida

Under `sudo`, against the same signing matrix:

| Target signing                                                   | Frida (no sudo)                       | DTrace (sudo)                          |
| ---------------------------------------------------------------- | ------------------------------------- | -------------------------------------- |
| ad-hoc                                                           | works                                 | works                                  |
| ad-hoc + `get-task-allow`                                        | works                                 | works                                  |
| hardened runtime                                                 | blocked (`task_for_pid` denied)       | blocked — `failed to grab pid: (null)` |
| hardened + `get-task-allow`                                      | **blocked** (agent injection refused) | **works**                              |
| hardened + `get-task-allow` + `allow-unsigned-executable-memory` | works                                 | works                                  |

The two backends are complementary rather than redundant. **DTrace instruments a
hardened-runtime target that only carries `get-task-allow`** — the Xcode Debug default —
which Frida cannot touch, because it needs to inject an agent and write executable
memory whereas DTrace does not. `get-task-allow` is the common floor: without it both are
blocked.

That is a real argument for keeping DTrace behind the `Backend` trait rather than
treating it as a curiosity: it is the fallback for "I can rebuild the target but I would
rather not add an unsigned-executable-memory exception to it".

## Signing and entitlements — what Frida actually needs

Unprivileged, SIP enabled, `-O0` C++ target:

| Target signing                                                   | Result                            |
| ---------------------------------------------------------------- | --------------------------------- |
| ad-hoc (clang default)                                           | **works**                         |
| ad-hoc + `get-task-allow`                                        | **works**                         |
| hardened runtime                                                 | blocked — `task_for_pid` denied   |
| hardened + `get-task-allow`                                      | blocked — agent injection refused |
| hardened + `get-task-allow` + `disable-library-validation`       | blocked — agent injection refused |
| hardened + `get-task-allow` + `allow-unsigned-executable-memory` | **works**                         |

The two failures are distinct and worth keeping apart: without `get-task-allow` the
attach never starts (`task_for_pid` denied); with it, the attach succeeds and the
_agent injection_ is then refused.

Bisecting the entitlement set (`spikes/m0/entitlement-bisect.sh`), the minimum for a
hardened-runtime target is exactly two:

```
com.apple.security.get-task-allow
com.apple.security.cs.allow-unsigned-executable-memory
```

Notably `com.apple.security.cs.allow-jit` does **not** substitute for
`allow-unsigned-executable-memory` (Frida's trampolines are not `MAP_JIT`), and
`disable-library-validation` is not needed at all. Both are standard Xcode
hardened-runtime exceptions, so **design.md §9 Q4's "you must be able to build the target"
is an acceptable v1 constraint** — but it is sharper than that: the user must be able to
_sign_ it with these two entitlements. A notarised third-party app is out of reach
without `sudo`.

## Per-event cost

`A → B → C` in a tight loop, no sleeping, `B` and `C` instrumented (4 boundaries per
`A` call), 3 runs, median. Cost per boundary is `(median − baseline) / 4`.

| Probe body                                         | ns per boundary (-O0) | ns per boundary (-O2) |
| -------------------------------------------------- | --------------------- | --------------------- |
| Frida JS callback, counting only                   | 397                   | 391                   |
| Frida JS callback, timestamp + record              | 1926                  | 1904                  |
| **Frida CModule (compiled C), timestamp + record** | **92**                | **84**                |
| DTrace `pid` provider (under `sudo`)               | 648                   | —                     |

Merely being attached with zero probes costs nothing measurable above noise.

DTrace's ~648 ns is stable to within 13 ns across three runs. It sits between Frida's two
paths: **7.6× the cost of a compiled Frida probe, and 2.9× cheaper than a Frida JS
callback.** So the complementarity has a price attached — DTrace reaches targets Frida
cannot, but costs about eight times as much per event.

Two things follow, and they matter more than the numbers:

**1. The probe body must be compiled C, not JavaScript.** A JS callback costs ~20× more
than the C one while doing strictly less work. `spikes/m0/frida/agent-cmodule.js`
compiles a probe into the target with Frida's `CModule` that writes
`{kind, function, thread, timestamp}` into a ring buffer; the host drains it out of band.

**2. Instrumentation is budgeted by call _rate_, not by function count.** At ~85 ns per
boundary (~170 ns per instrumented call), holding added overhead under 1%:

| Probe body        | Sustainable calls/sec per instrumented function (≈1% overhead) |
| ----------------- | -------------------------------------------------------------- |
| Frida CModule     | ~59,000                                                        |
| DTrace (`sudo`)   | ~7,700                                                         |
| Frida JS callback | ~2,600                                                         |

So "how many functions before the target lies to us" (design.md §9 Q2) is the wrong
question. Ten cold functions are free; one function called at 1 MHz is ruinous whatever
else is instrumented. **Flambé must measure and display the cost of each instrumented
function and warn before the profile starts lying** — this is a UI requirement falling
out of M0, not an M4 nicety.

## One timeline: clocks and threads

Both are prerequisites for design.md's load-bearing rule that samples and instrumentation
are two `EventKind`s on one timeline.

**Clock.** Probes call `clock_gettime_nsec_np(CLOCK_UPTIME_RAW)` (clock id `8`, confirmed
against the SDK headers) inside the probe body, and record deltas from an epoch captured
at agent load. `CLOCK_UPTIME_RAW` is monotonic, nanosecond, and the same clock a sampler
can read — no conversion needed. Absolute values are ~3.9 × 10¹⁴ ns on a 4.5-day uptime,
which fits a double, but deltas are recorded anyway so precision does not depend on
uptime.

**Thread.** Frida's `this.threadId` / `gum_invocation_context_get_thread_id()` returns the
**Mach thread port name**. Verified by having the target print its own
`mach_thread_self()` and `pthread_threadid_np()` for every thread and asserting the
observed event thread ids are exactly the set of Mach ports, across a 3-thread run. The
driver fails if they match neither identity space, so this cannot silently rot.

Note the two identities differ (`mach_port=259` vs `pthread_threadid=14159440`); whatever
sampling backend M1 chooses must be pinned to the Mach port, or converted explicitly.

**DTrace does not agree.** Its `timestamp` runs on a different origin from
`CLOCK_UPTIME_RAW` — but, importantly, at the same rate. Measured across four
independent captures spanning 22 seconds of wall time, the offset was constant to
1045 ns, a rate difference of **0.047 ppm**:

| capture | offset (uptime − dtrace) |
| ------- | ------------------------ |
| 1       | 397924193306758 ns       |
| 2       | 397924193306546 ns       |
| 3       | 397924193305713 ns       |
| 4       | 397924193306366 ns       |

So DTrace events _can_ be placed on the same timeline as Frida and sampler events, but
only after a one-time offset calibration — computed by having the target publish its
`CLOCK_UPTIME_RAW` and `CLOCK_REALTIME` origins and pairing them with DTrace's
`walltimestamp`. A `Backend` that reports raw DTrace timestamps would silently place
every instrumentation event ~4.6 days away from the samples it belongs with.

**DTrace also reports a different thread identity.** Measured directly, not inferred: for
the same two threads, DTrace's `tid` values were `14346879` and `14346881`, matching the
target's `pthread_threadid_np` exactly, while `mach_thread_self()` for those threads was
`259` and `7171` — which is what Frida reports.

|           | Frida                    | DTrace                             |
| --------- | ------------------------ | ---------------------------------- |
| thread id | Mach thread port (`259`) | `pthread_threadid_np` (`14346879`) |
| clock     | `CLOCK_UPTIME_RAW`       | own origin, +constant offset       |

The two backends therefore agree on neither axis of the event model. Both are
convertible — the offset is constant, and a thread has both identities simultaneously —
but the conversion has to happen somewhere, and that somewhere is the `Backend`
boundary.

## Changing the instrumented set on a live target

The M4 loop, on a running process (`--scenario live`):

| Phase           | Functions reporting |
| --------------- | ------------------- |
| instrument B, C | `B`, `C`            |
| add A           | `A`, `B`, `C`       |
| remove B        | `A`, `C`            |
| re-add B        | `A`, `B`, `C`       |

The target survived all four transitions and reported consistent call counts on exit.
Each change costs **0.4–7 ms** of wall time. That is fast enough to feel immediate in a
TUI, and cheap enough that it need not be batched.

## Symbol resolution

Resolution is a real problem, not a detail. The agent tries, in order: global export →
main-module export → **main-module symbol table** → `DebugSymbol`. What each target needs:

| Target                                          | Resolved via                 |
| ----------------------------------------------- | ---------------------------- |
| C++ `extern "C"`, `-O0` and `-O2`               | global export                |
| C++ mangled (`_Z1Bv`), `-O0` and `-O2`          | global export                |
| Rust `#[no_mangle] extern "C"`                  | global export                |
| **Ordinary Rust fn (v0-mangled, local symbol)** | **main-module symbol table** |

An ordinary Rust function is a _local_ (`t`) symbol, not an export, so the symbol-table
walk is load-bearing rather than a fallback — and M1's symbolication cannot assume
exports. The v0 name embeds a crate-disambiguator hash
(`_RNvCsb5UiREUAzmN_11rust_target9mangled_b`), so it must be discovered, never
hard-coded.

`-O2` did not inline `B` or `C` (they keep distinct addresses), but only because the
spike marks them `noinline`. **A real optimised target will inline exactly the small hot
functions a user most wants to instrument.** M0 does not answer what Flambé shows when
the chosen function no longer exists; M1 or M2 must.

## The Rust binding (`frida` crate 0.17.2)

The CLI working would have been a poor foundation for M1, so this was checked directly
(`spikes/m0/rust-confirm`). It loads the _same_ `agent-cmodule.js` the Python driver uses.

**Works:** `Frida::obtain` → `DeviceManager` → `get_local_device` → `device.attach(pid)`
→ `create_script` → `script.exports.call(...)`. RPC drives instrument, uninstrument and
event drain. The agent is reusable across both hosts unchanged.

**Broken — plan around it:** the streaming `send()` path is **unsound**.
`Script::handle_message` registers `user_data` as a `*mut CallbackHandler`, but for every
non-RPC message the callback reinterprets that same pointer as `*mut I`, the caller's
handler type. Demonstrated in `spikes/m0/rust-confirm/src/bin/msgtest.rs`: a handler with
a `tag: u64 = 0xabcd1234` first field reads its own `self.tag` back as `0x1` — the first
bytes of `CallbackHandler`'s channel. Zero of five messages arrive intact, and mixing
`send()` with an RPC call deadlocks.

Consequences for M1: **pull events with an RPC `drain` call, not a message handler**, or
fix the crate upstream / bind `frida-core` directly. Do not design the `Backend` trait
around pushed messages until one of those is done.

Two smaller notes: `Session`/`Script` lifetimes are strict enough that `device.attach(pid)`
must be bound to a variable rather than used in a `match` scrutinee; and
`std::process::exit()` hangs in frida-core teardown — return an `ExitCode` instead.

**Frida leaks a `frida-helper` process per session** — 55 accumulated over this spike, and
they are not reaped when the host exits. M1 must handle helper lifetime explicitly or
Flambé will litter the user's machine.

## Answers to design.md §9

**Q1 — does DTrace's `pid` provider still work under normal developer permissions?**
No — it fails at initialisation without `sudo`, so Frida is mandatory as the primary
backend. But the provider is not dead: under `sudo`, with SIP enabled, it traces
selectively and correctly, and it reaches hardened-runtime targets carrying only
`get-task-allow` that Frida cannot. Keep it as a privileged secondary.

**Q2 — real per-event cost, and how much instrumentation before the target lies?**
~85 ns per boundary with a compiled Frida probe, ~648 ns with DTrace, ~1.9 µs with a
Frida JS callback. The budget is a call _rate_ per function — roughly 59k, 7.7k and
2.6k calls/s respectively for ~1% overhead — not a function count. See
[Per-event cost](#per-event-cost).

**Q4 — how do we handle hardened-runtime targets; is "you must be able to build the
target" acceptable for v1?** Acceptable, and sharpened: the user must be able to _sign_
it with `get-task-allow` and `allow-unsigned-executable-memory`. Non-hardened targets
need nothing at all.

## Outstanding

1. **SIP-disabled characterisation of DTrace.** Requires two reboots, and was
   deliberately deferred. Per CLAUDE.md it can only ever characterise DTrace's ceiling —
   a SIP-off success is a finding, not a success — and DTrace already works with SIP on,
   so this would only tell us whether it works _better_ without it.

Nothing else in M0 is outstanding.

## What this spike does _not_ establish

- Behaviour on a target where the chosen function was inlined away.
- Behaviour at realistic scale: dozens of instrumented functions in a large binary with
  many dylibs, rather than three functions in a toy.
- Sampling. No sampler was run, so "samples and instrumentation on one timeline" is
  proven only in the sense that the instrumentation side carries the identifiers a
  sampler would need.
- Symbolication of stripped or dylib-resident code.
- Anything about a hardened target the user cannot re-sign.

## Recommendation for M1

Build the `Backend` trait against **Frida with a CModule probe body**, driven from Rust
via `rpc.exports` polling. Keep DTrace behind the same trait as a possible privileged
extra, not a dependency. Carry these constraints forward:

- probe bodies are compiled C; a JS probe is 20× too expensive;
- events are _pulled_, not pushed, until frida-rust's message path is fixed;
- thread identity is the Mach thread port; timestamps are `CLOCK_UPTIME_RAW` ns;
- per-function cost is measured and surfaced in the UI;
- `frida-helper` processes need explicit lifetime management.

The trait must **normalise time and thread identity at the backend boundary**, not above
it. This is not speculative generality: the two backends we actually have already
disagree on both. DTrace needs a constant offset applied to every timestamp and reports
a different thread id than Frida for the same thread. If `Backend` hands raw values
upward, the "one timeline" rule breaks the first time both backends are used together.

DTrace is worth implementing second, not never: it is the only way to instrument a
hardened-runtime target that carries just `get-task-allow`.

## Reproducing

```sh
cd spikes/m0
python3 -m venv .venv && .venv/bin/pip install frida-tools   # one-off
./run-all.sh                                                 # everything unprivileged
sudo dtrace/run-dtrace-matrix.sh                             # DTrace signing matrix
sudo dtrace/run-dtrace-matrix.sh --overhead-only             # DTrace cost + thread id
```

Raw output lands in `spikes/m0/results/`.

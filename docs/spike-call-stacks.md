# Spike: what does a stack at probe entry cost? (design.md §9 Q17)

**Verdict: a stack on every call, if the probe is compiled ahead of time.** The call-stack
tab can have the caller chain of every instrumented call, uninstrumented callers
included, for about a quarter more than the probe costs today. It costs no more drain
bytes once the stacks are warm. Under tcc, the compiler Frida runs inside the target,
the same stack costs more than the probe itself, and then a per-function switch would
be the right answer.

> **The question** ([#5](https://github.com/BenLeadbetter/flambe/issues/5)): the call-stack
> tab needs the caller chain of an instrumented call, and only the probe can see it, at
> the moment it fires. What does capturing it cost, and how many can the drain carry?
> Decide between a stack on every call, the first N calls per function, and a
> per-function switch.

The spike's code (a Rust harness, a Frida agent and a C target) was not kept. The
stack at probe entry has shipped since, and the shipped probe is where to look and what
to measure. The tables below are copied from the spike's own run.

> **What shipped** ([m1-acquisition.md](m1-acquisition.md#stacks-at-probe-entry-issue-6),
> issues #6 and #35): a stack on every call, interned in a table per thread and walked
> only up to the nearest instrumented caller, as decided below. It differs from the
> spike's plan in these ways:
>
> - **The probe is not compiled ahead of time.** It is still built by tcc, but the walk,
>   the one loop that runs once per frame, is arm64 assembly that the host copies into the
>   target ([the walk in assembly](m1-acquisition.md#the-walk-in-assembly-issue-35)). That
>   walk costs about 0.5 ns a frame, which is the spike's `cc -O2` figure. Frida's external
>   toolchain was later tried as well, and was not adopted
>   ([the external toolchain, revisited](m1-acquisition.md#the-external-toolchain-revisited-spike-2026-11-24)).
> - **Stack ids are unique for the session, not per thread.** They come from an atomic
>   add, which a CModule does have, so the host does not key stacks by `(thread, id)`.
> - **The stacks ring holds the same 24-byte records as the other rings.** It does not
>   hold variable-length records. A stack of n frames takes n + 1 consecutive slots.
> - **A lost stack is sent again.** When the host throws a stack away, it bumps an epoch,
>   which makes the probe's table miss.
> - **The walk stops at 64 frames,** and at 64 nested instrumented calls.

## How a stack is read at probe entry

On arm64, every function that makes a call saves a two-word **frame record** on its
stack: the caller's frame pointer and its own return address. `fp` points at the
current record, so the records form a linked list from the innermost frame out to the
thread's entry point. Apple's arm64 ABI requires this list to be valid, so following
it is not a guess.

When a Frida probe fires at a function's entry, the function has not run its prologue
yet. The saved registers therefore describe the caller: `lr` is the return address
into the caller, and `fp` is the caller's frame record. The walk takes `lr`, then
follows records outwards. Each frame costs two loads. A record is read only if it lies
on this thread's stack (`pthread_get_stackaddr_np`), above the one before it, so a broken
chain ends the walk instead of faulting. Nothing is suspended: the probe runs on the
thread it walks.

## What was built

A throwaway agent with the same 24-byte event record and
reserve/commit writer as the shipped one, and four probe bodies:

| variant                 | what the entry probe does                                                                                                                               |
| ----------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| no stack                | the shipped probe: one event record                                                                                                                     |
| walk + hash             | walk the frame records and hash the addresses; store nothing. The floor for any design that reads the stack                                             |
| every frame, every call | walk, and write every frame of every call to a second ring                                                                                              |
| interned                | walk, hash, and look the hash up in a table of stacks this thread has already sent. The event carries a stack id, and frames are written only on a miss |

A C target chooses the stack depth, the number of distinct call paths to
the probed leaf, and how many leaf calls each instrumented caller makes. The leaf does
nothing, so the probe dominates the measurement. Every cost is against the same target
with nothing attached. Each configuration is run three times, interleaved, and the
median is kept.

## Measurements

Apple M3 Pro, macOS 26.7.1, SIP enabled, no `sudo`, an ad-hoc signed `-O2` C target,
Frida 17. "Added ns" is per instrumented call, enter and exit together. "Over none" is
what the stack adds on top of the probe without one. "Bytes/call" is what the drain
would carry: 24-byte event records plus stack records.

### The shipped probe costs ~65 ns a boundary, not 12

The bare probe adds 125–145 ns per call, about 65 ns per boundary. That agrees with M0's
84 ns. It does not agree with the 12 ns that `docs/spike-shared-memory.md` quoted, and
the difference was a measurement bug in `m1-measure` (issue #33, since fixed), not a
faster probe. Its per-boundary run read the target's first counter line as soon as the
probes were attached. The
target publishes that line every 100 ms, so the line could come from before the probes
were attached, and the window then included unprobed time. With a 300 ms wait before
the first reading, the same example measured **64 ns**; fixed, it measures 62 ns. This also explains that write-up's
"the probe got cheaper — not explained".

So the budget below is relative to ~130 ns per call, not ~25 ns.

### Cost against depth (one call path)

| depth (frames walked) | probe                   | tcc: over none | cc -O2: over none | bytes/call |
| --------------------- | ----------------------- | -------------: | ----------------: | ---------: |
| 1 (7)                 | walk + hash             |         +39 ns |             +6 ns |         48 |
|                       | every frame, every call |         +50 ns |            +11 ns |        121 |
|                       | interned                |         +58 ns |             +9 ns |         48 |
| 5 (11)                | walk + hash             |         +58 ns |             +8 ns |         48 |
|                       | every frame, every call |         +74 ns |            +13 ns |        154 |
|                       | interned                |         +78 ns |            +11 ns |         48 |
| 20 (26)               | walk + hash             |        +144 ns |            +27 ns |         48 |
|                       | every frame, every call |        +187 ns |            +31 ns |        275 |
|                       | interned                |        +165 ns |            +33 ns |         48 |
| 50 (56)               | walk + hash             |        +295 ns |            +40 ns |         48 |
|                       | every frame, every call |        +368 ns |            +30 ns |        516 |
|                       | interned                |        +323 ns |            +42 ns |         48 |

The bare probe in each row cost 121–144 ns per call with tcc and 125–138 ns with `cc -O2`.
At depth 50 the target itself is slow (3.7M calls/s unattached), and the `cc -O2` rows
there are within run-to-run noise of each other.

Three things follow:

- **The compiler is the cost.** The walk is about 5.5 ns a frame under tcc and about
  1 ns a frame under `cc -O2`. tcc does not optimise at all: every local lives in
  memory, and every helper is a real call. At depth 20, the interned stack is +115% on
  the shipped probe under tcc and +25% under `cc -O2`.
- **Interning keeps the drain where it is.** Once a stack has been sent, a call costs the
  two event records it costs today. Writing every frame on every call multiplies drain
  bytes by 2.5–10×. That would bring the drops of `docs/spike-shared-memory.md` back,
  and buy nothing.
- **Hashing and looking up are cheap.** "Interned" is within a few ns of "walk + hash".
  Nearly all the cost is reading the frames.

### Cost against distinct stacks (depth 20, cc -O2)

Each thread keeps a direct-mapped table of the stacks it has sent, keyed by the hash.
A miss writes the stack's frames to the stacks ring.

| distinct stacks | table entries |    over none | bytes/call | miss rate |
| --------------: | ------------: | -----------: | ---------: | --------: |
|               1 |  1024 / 16384 | +33 / +34 ns |    48 / 49 |    0 / 0% |
|             256 |  1024 / 16384 | +32 / +28 ns |   108 / 56 |   25 / 3% |
|            1024 |  1024 / 16384 | +47 / +57 ns |   194 / 61 |   64 / 6% |
|            4096 |  1024 / 16384 | +40 / +72 ns |   271 / 99 |  98 / 22% |
|           65536 |  1024 / 16384 | +39 / +45 ns |  274 / 269 | 100 / 98% |

- **A miss costs bytes more than time.** Even at 100% misses the probe stays within
  ~40 ns of the bare one. What grows is the drain: at worst, it falls back to
  every-frame-every-call.
- **A bigger table helps until it stops fitting in cache.** 16384 entries (256 KiB per
  thread) keeps 1024 stacks at a 6% miss rate. At 4096 stacks it is slower than the small
  table, because its lookups miss the cache.
- **How many distinct stacks real programs have per instrumented function is not
  known.** This target makes them on purpose. The table's size should be chosen against a
  real program (see "What this does not establish").

### What an instrumented caller does to the walk

Frida swaps an instrumented function's return address for its own on-leave trampoline.
This is how Frida runs the exit probe. Walking from the leaf through an instrumented
`spike_mid` shows it directly (depth 3; `spike_hop1`'s return into `spike_mid` should be
`…c84`):

```
spike_mid instrumented too, walking straight through it:
  stack 2 (parent 0)
    0x10213bbc4 (flambe-spike-target)     spike_leaf's caller
    0x10213bbf0 (flambe-spike-target)
    0x10213bc30 (flambe-spike-target)
    0x10acc000c (in no module; unmapped)  ← Frida's trampoline, not spike_mid's caller
    0x10213bc7c (flambe-spike-target)
    ...
```

The trampoline address names nothing, and nothing in a CModule translates it back.
`gum_invocation_stack_translate` is not exported to CModules (below). So **the walk must
stop at the nearest instrumented caller**. The probe keeps a small per-thread stack of
the instrumented calls it is inside. On entry, it stops at the frame record that belongs
to the enclosing one and records that call's stack id as the new stack's _parent_. The
host rebuilds the full stack by following parents:

```
spike_mid instrumented too, stopping at it:
  stack 2 (parent 1)            spike_leaf, up to spike_mid
    0x10065bbc4 ...bbf0 ...bc30
  stack 1 (parent 0)            spike_mid, up to the thread's entry
    0x10065bc84 ...bc7c ...bc7c ...bc7c ...bea0 (dyld)
```

That reads correctly, all the way through. It also saves work, because the frames above
the instrumented caller were walked once, when it was entered (depth 20, `cc -O2`):

| leaf calls per instrumented caller | full walk: frames, over none | stopping: frames, over none |
| ---------------------------------: | ---------------------------: | --------------------------: |
|                                  1 |                 24.5, +52 ns |                13.0, +34 ns |
|                                 16 |                 25.8, +29 ns |                  4.2, +8 ns |

Stopping is not an optimisation to add later. Without it the stack is wrong.

### What a CModule can link against

Checked by compiling a one-line CModule for each:

| wanted                                                      | available |
| ----------------------------------------------------------- | --------- |
| compare-and-swap (`g_atomic_*_compare_and_exchange`)        | no        |
| Frida's invocation stack (`gum_invocation_stack_translate`) | no        |
| Frida's backtracer (`gum/gumbacktracer.h`)                  | no        |

With no compare-and-swap, a table of stacks shared by threads cannot be updated safely.
Hence a table **per thread**. It needs no atomics, and it costs one duplicate stack per
thread that reaches the same stack, which the host merges. Stack ids are therefore
per-thread, and the host keys a stack by `(thread, id)`.

The shipped probe keeps the table per thread, but takes ids from `g_atomic_int_add`.
glib's atomic add does link, so ids are unique for the session.

## Compiling the probe ahead of time

Frida's `CModule` also accepts a compiled dylib instead of C source. The spike compiles
the same C with `/usr/bin/cc -O2 -shared -undefined dynamic_lookup`, sends the bytes to
the agent and loads them. It works, and every `cc -O2` row above is that. The source
declares the few gum and glib types it needs by hand, behind `#ifdef PRECOMPILED`,
because no Frida headers are available outside tcc.

What that would take in Flambé:

> **Not built.** Issue #35 puts only the walk in assembly instead, which rustc
> assembles into the host and the host copies into the target, so nothing is
> shipped per platform. See
> [m1-acquisition.md](m1-acquisition.md#the-walk-in-assembly-issue-35). Frida's external
> toolchain (clang in the target) was tried later and was not adopted either. It is as
> fast, but costs every attach a compile.

- **A build step.** A `build.rs` would compile the probe with the host's C compiler and
  embed the dylib, as `agent.js` is embedded now. Flambé builds only on macOS on Apple
  Silicon, where `cc` is always present.
- **A layout check.** The hand-declared `GumInvocationContext` and `GumCpuContext` must
  match the Frida that loads them. At setup, a tiny tcc CModule can report the real
  `offsetof`s, and the agent can refuse the precompiled probe (and fall back to tcc) if
  they differ. A Frida upgrade then degrades speed, not correctness.
- **tcc as the fallback, as RPC is for shared memory.** The agent keeps the same C, so
  the fallback costs nothing to keep.

## Decision

**A stack on every call**, interned per thread, walked only up to the nearest
instrumented caller, with the probe compiled ahead of time.

- **First N calls per function: no.** The tab shows the stack of _the call the user
  selected_, and the slow call worth selecting is rarely among the first N. It would also
  put a hole in the thesis's "captured when the probe fired" exactly where it matters.
- **A per-function switch: not needed, if precompiled.** At depth 20 a stack adds
  ~33 ns to a ~130 ns probe. Instrumentation is already budgeted by call rate
  (`docs/spike-instrumentation.md`). +25% moves that budget, but not enough to justify a
  second toggle per function in the UI. Under tcc (+115%, more at depth) the answer flips,
  and the switch is the fallback.

The shape the implementation should take:

1. **Event record unchanged at 24 bytes.** The entry record's `kind` field carries the
   stack id in its upper 31 bits; bit 0 is still enter or exit. That needs a `ring::VERSION`
   bump.
2. **A third ring, for stacks:** variable-length records of `{thread, id}`,
   `{parent id, count}`, then the frames, with the same reserve/commit and drop
   accounting. A stack lost to a lapped ring must show as "stack not captured" in the tab,
   never as a wrong stack.
3. **Per-thread state, in the probe:** the thread's stack bounds, its table of sent
   stacks, and the instrumented calls it is inside. The state needs a destructor on the
   thread key (the spike leaks it). A Mach thread port can be reused after its thread
   exits, so the host must not key stacks by port alone across a thread's death.
4. **Symbolication is unchanged.** Frames are addresses, symbolicated by the host as
   sampled stacks once were.

Items 1, 3 and 4 shipped as described. Item 2 shipped as a ring of the usual 24-byte
records instead (see "What shipped" at the top). The capture interns the stacks into its
`StackTable` at freeze.

## Findings along the way

### Detaching probes from a hot target crashed it

Four times in this spike, the target crashed while its probes were being detached at
over 3M probed calls/s (crash reports `flambe-spike-target-2026-11-17-*.ips`). Three
overflowed the thread's stack, in code that belongs to no module: Frida's or the
probe's, the report cannot say which. One read address `0x30` in the probe's own code,
called from Frida's trampoline.
After one of them, the harness's next RPC call never returned, which is frida 0.17.2's
known hang on a dead target. The harness was changed to kill the target before letting
go of it, and a watchdog aborted any run that took over 30 s. No crash came after that.

The shipped agent detached the same way (`listener.detach()`, `Interceptor.flush()`),
and the crash reproduced against Flambé itself as issue #32. The cause was Gum freeing a
trampoline that a thread was still running through. The fix, which holds the target's
threads clear while probes change, is described in
[m1-acquisition.md](m1-acquisition.md#changing-a-probe-on-a-busy-target-issue-32).

## Permissions

Nothing new for the tcc probe: the same agent, the same attach. **The precompiled probe
is untested against a hardened-runtime target.** M0 found that a hardened target needs
`get-task-allow` and `allow-unsigned-executable-memory`, but not
`disable-library-validation`, for a tcc CModule. A precompiled one is a Mach-O image, and
whether Frida's loader then needs library validation disabled is unknown. That has to
be checked before the precompiled probe ships. If it does need it, tcc is the fallback
for such targets.

The precompiled probe did not ship, so this question no longer matters for Flambé. A
related answer came later: a CModule built by Frida's external toolchain needs only tcc's
entitlements on a hardened target, not `disable-library-validation`
([m1-acquisition.md](m1-acquisition.md#the-external-toolchain-revisited-spike-2026-11-24)).
The assembled walk shipped instead, and it is untested against a hardened target.

## What this does not establish

- **Real programs.** The target's stacks are uniform and its leaf does nothing. How many
  distinct stacks a real instrumented function has, and therefore how big the per-thread
  table must be, is unknown. The call-stack tab is built now, and the shipped table
  (1,024 entries per thread) is still unmeasured against a real program.
- **Code without frame pointers.** Apple's ABI requires them, but hand-written assembly
  or a binary built with `-fomit-frame-pointer` can break the chain. The walk then ends
  early, safely, at the break, and the stack is short, not wrong. How often this happens
  in practice is unmeasured.
- **arm64e.** Return addresses there carry pointer authentication codes. The probe masks
  them off, but an arm64e target was not tested ([#30](https://github.com/BenLeadbetter/flambe/issues/30)).
- **Inlined callers** have no frame record and do not appear
  ([#11](https://github.com/BenLeadbetter/flambe/issues/11)).
- **Many threads.** The target is single-threaded. The design has no shared state
  between threads, but that was not measured. The shipped probe's integration test
  checks that stacks on two threads are correct, but it does not measure cost.
- **The precompiled probe on a hardened target** (see "Permissions"). It did not ship.

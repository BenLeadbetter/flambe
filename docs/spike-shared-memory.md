# Spike: a shared-memory drain (design.md §9 Q12)

**Verdict: it lands.** Events now reach the host through memory it shares with the
target, and no event crosses Frida's RPC boundary. In release builds the old ceiling of
~230k events/s is gone:

- the C test target at 2.95M events/s, a+b+c instrumented: **nothing dropped**;
- at 15M events/s, the most that target can produce: 14.1M kept.

The binding limit is no longer the transport. It is how far the target's writers can
get ahead of a reader that drains every ~33 ms, which is ring size, which is memory.

> **The question:** instrumenting `flambe_probe_a`, `b` and `c` on the demo target dropped
> 4.19M of 5.39M events in a 5.8 s capture. The drain carried ~210k events/s however many
> functions were instrumented. Can moving the rings into shared memory lift that ceiling
> far enough that it stops limiting Flambé?

## What changed

| before                                                                          | after                                                                                   |
| ------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------- |
| rings in the agent's own memory                                                 | rings in a POSIX shared-memory region the host creates (`shared/`)                      |
| every event crossed RPC as JSON numbers, encoded in the target, parsed by serde | the host reads 24-byte records where they lie; RPC is for control                       |
| a reader could read a slot that was reserved but not yet written                | each record carries `seq = slot + 1`, stored last; the reader stops at a slot not whole |
| a 32-bit `head`, wrapped in JS                                                  | a 64-bit `head`                                                                         |
| a lapped reader resumed at the oldest slot                                      | it resumes half a ring behind `head` (see "Overload")                                   |
| 2^18-slot instrumentation ring (6 MiB)                                          | 2^20 slots (24 MiB)                                                                     |
| a target that died took its undrained events with it                            | the host's mapping outlives the target; `Session::freeze_drained` reads it once more    |

The layout and protocol are written down once, in `crates/flambe-acquisition/src/shared/ring.rs`,
and the agent's C writer in `agent.js` must match it. The agent checks the header the host
wrote, magic and version included, and refuses a ring it does not recognise.

### Why not an off-the-shelf ring buffer

We considered [rtrb](https://github.com/mgeier/rtrb), and Rust ring-buffer crates in
general. None fits, for three reasons.

- **There are many writers.** Every target thread that calls an instrumented function
  writes into the same ring. rtrb is single-producer, single-consumer.
- **The writer is C.** It runs in the agent's CModule, compiled by tcc inside the target,
  so a crate could only ever be the reader's half. The record layout and the commit
  protocol have to be ones C can match field by field. A crate that lays out its own
  memory, with heap buffers, indices inside Rust structs and pointers, cannot be placed
  in a named region and shared with another process.
- **When the ring is full, the writer overwrites.** It never waits on the host and never
  reads anything the host writes. The reader works out what it lost: overwritten records
  are counted as dropped, and torn copies are thrown away. rtrb does the opposite: it
  never loses data, and `push` fails when the buffer is full.

The hard part is the protocol, written twice: once in `ring.rs` and once in `agent.js`.
A crate would not remove that. The racing-writers test in `ring.rs` checks it: every
record is either read whole or counted as dropped.

Two ideas from rtrb are worth keeping in mind:

- **A ring per thread.** That would take the atomic add off every probe. It needs:
  - rings created as threads appear;
  - per-thread storage in the CModule;
  - a directory of rings in the region.

  It is worth doing only if the atomic add is a large share of the probe's cost. The
  probe costs ~62 ns a boundary (this once said 12 ns, a measurement bug: issue #33),
  and nothing has measured the atomic's share of that.

- **`head` on a cache line of its own.** It shares one with the header's read-only fields
  today. That is harmless, but padding it is cheap if contention ever shows up.

If the agent cannot open the region, it lays the same rings out in pages of its own, and
the old `drain` RPC carries them. Attaching still works, at the old speed, and the log
says why (`FridaBackend::transport()` says which happened). A test forces this path.

## Measurements

All on Apple Silicon, macOS 26.7, SIP enabled, no `sudo`. Rates are instrumentation
events (enters + exits) per second over a 2 s capture with `flambe_probe_a`, `b` and `c`
instrumented. The live test is `shared_rings_carry_a_busy_target_without_dropping_anything`.
`--work N` sets the C target's work per leaf call, and fewer iterations means more calls.

### Throughput, release build

| target        | 2^18 ring                  | 2^20 ring (shipped)         | 2^21 ring          |
| ------------- | -------------------------- | --------------------------- | ------------------ |
| `--work 2000` | 2.95M/s, 0 dropped         |                             |                    |
| `--work 1000` | 2.6M/s kept, 8.4M dropped  | 5.5M/s, 0 dropped           | 6.5M/s, 0 dropped  |
| `--work 0`    | 1.5M/s kept, 29.6M dropped | 14.1M/s kept, 4.0M dropped¹ | 15.9M/s, 0 dropped |

¹ After the change in "Overload". Before it, the same run kept 8.1M/s.

The old JSON drain measured 233k events/s (`docs/m1-acquisition.md`). Its own pass, at
2^18, already carries 12.8× that with nothing dropped.

### Throughput, debug build

`just run` and `just test` build unoptimised, and there the host's per-event ingest is
slower than the ring.

| target        | 2^18 ring                 | 2^20 ring                   |
| ------------- | ------------------------- | --------------------------- |
| `--work 6000` | 1.0M/s, 0 dropped         | (the live test's setting)   |
| `--work 4000` | 1.9M/s, 0 dropped         |                             |
| `--work 2000` | 1.4M/s kept, 3.7M dropped |                             |
| `--work 0`    |                           | 2.8M/s kept, 25.9M dropped¹ |

¹ After the change in "Overload". Before it, the same run kept 0.29M/s.

Optimising just this crate in dev builds closes the gap: with
`--config 'profile.dev.package.flambe-acquisition.opt-level=2'`, `--work 2000` carried
2.73M/s with nothing dropped, as in release. That is a workspace decision, so it is left
as a recommendation.

### Overload

In the first runs, a lapped reader resumed at the oldest slot still in the ring, as the
JSON drain had. That slot is the next one the writers overwrite. A reader slower than the
writers then races them for every record it copies, and the torn-read check throws most
of the copies away. Debug, overloaded, kept 294k events/s, _worse_ than the JSON drain.

Now a lapped reader skips to half a ring behind `head` and counts the skipped records as
dropped. They were the next to be overwritten anyway. The same run keeps 2.84M/s. A unit
test pins the resume point (`a_lapped_reader_counts_what_it_lost_and_resumes_half_a_ring_behind`).

### Cost per drain and per probe

`cargo run --release --example m1-measure`, which drains at UI rate on the C target with
two probes. Two runs of each, back to back; "before" is the parent commit, built in a
worktree.

|                                         | before (JSON)       | after (shared memory) |
| --------------------------------------- | ------------------- | --------------------- |
| mean drain                              | 151.6 ms, 163.5 ms  | 0.3 ms, 0.4 ms        |
| drain throughput                        | 284k, 291k events/s | 25.5M, 24.2M events/s |
| share of wall time spent draining       | 81%, 82%            | 1%, 1%                |
| target slowdown, 2 probes + 1 kHz poll¹ | 10.1%, 15.7%        | 9.9%, 5.8%            |
| cost per boundary (tight loop)²         | 51 ns, 39 ns        | 12 ns, 12 ns          |

¹ Too noisy to call either way, so no claim is made from it.

² Wrong, both columns. `m1-measure` took its first counter reading straight after
attaching, and the target publishes one only every 100 ms, so the probed window
included up to 100 ms of unprobed calls (issue #33). With the harness fixed, the
shared-memory probe costs ~62 ns a boundary. The "before" column was not re-measured,
so this table says nothing about whether the change made the probe cheaper.

This section used to say the probe got cheaper despite one more atomic per event
(committing `seq`; see "The commit store"), and called that unexplained. It was the
measurement bug above.

## Findings along the way

### The commit store

A writer must publish `seq` only after the record's other fields are visible: a release
store. tcc, the CModule compiler, has no `__atomic` builtins. The CModule headers declare
`g_atomic_int_set` only as a macro over those builtins, and glib's real function of that
name is not exported to CModules (`tcc: undefined symbol '_g_atomic_int_set'`). The writer
uses `g_atomic_int_add` instead, which is exported and is a full barrier. Only the writer
holding a slot touches its `seq` until the slot is reused a lap later, so adding the
difference stores the value. `g_atomic_pointer_add`, for the 64-bit `head`, compiles and
links as is.

### An exception in an RPC export hangs the host

frida 0.17.2's `Exports::call` deserialises the reply into a four-field struct. A JS
exception's error reply has more fields, fails to parse, is routed to the message handler
instead of the RPC channel, and the call waits for ever. The first CModule compile error
in this spike showed up as a test that hung, not as an error. `setup`, which does the most
that can fail, now catches its own exceptions and returns them as a value. The host
reports them as `AcquisitionError::Agent`. Other exports already return `{ok, error}`.

### `Memory.alloc` for the fallback rings stalled `Interceptor.attach`

The RPC fallback first put both rings in one `Memory.alloc` of ~6.6 MiB. With one function
instrumented and writing into that block, instrumenting a second timed out
(`instrument took over 2s`) every time. Backing the fallback rings with anonymous `mmap`
pages instead fixed it, and three repeated runs passed. **Not root-caused.** The old code
used two separate `Memory.alloc`s and did not hit it.

### Target death is noticed by asking nothing

With shared rings, a drain never calls the agent, so a drain would no longer fail when the
target died. Each drain now sends the agent thread an `Alive` command. It does not call
into the target; the thread answers from `Session::is_detached`. Once a second it sends
`refreshDeny` instead, which recomputes the list of Frida's own threads that the poller
skips. The JSON drain used to do that on every call.

## Live, through the app

The demo target, debug, `--sleeper`, a+b+c instrumented through the symbol browser, and
`flambe serve` driven over its socket:

- the log says `attached … transport=SharedMemory`;
- a 40.3 s capture: 10,899,552 enters, 10,899,549 exits, **0 dropped**, ~541k events/s;
- the status line shows no dropped-events warning.

Before, the same setup dropped 4.19M of 5.39M events in 5.8 s.

## Permissions

Nothing new. The host creates the region with `shm_open(O_CREAT | O_EXCL, 0600)`, so only
the same user can open it. The agent opens it without `O_CREAT`. The host removes the name
as soon as the agent has mapped it, so a crash leaves nothing behind. No entitlement, no
`sudo`, SIP enabled.

**Not tested:**

- a target running as a different user;
- a target under App Sandbox, which restricts POSIX shared-memory names to its app group.

Both should fail at `shm_open`, and the agent then falls back to the RPC drain. That
fallback is tested, but not from either of these causes.

## Cross-platform

Only macOS ships. The part of this that is per platform is small, and it is kept apart:

- **`shared/posix.rs`** creates, maps and unlinks a named region. That is POSIX, and Linux
  has the same calls (`/dev/shm`). The agent's `openRegion()` takes the same branch for
  `linux` as for `darwin`.
- **Windows** has the same shape under other names. It would use:
  - `CreateFileMappingW` with a `Local\flambe-…` name in the host;
  - `OpenFileMappingW` in the agent;
  - `MapViewOfFile` on both sides;
  - nothing to unlink, because a section disappears with its last handle.

  `shared/mod.rs` says so where that module would go. Until it exists,
  `SharedRegion::create` returns `Unsupported`, and the backend uses RPC.

- **Everything else is the same on every platform:** the ring layout, the commit protocol,
  the reader and its tests, including a racing-writers test that checks every record is
  either read whole or counted as dropped.

It is a module per platform, as `std::sys` is, not a trait: each platform has exactly one
way to share memory.

## What this does not establish

- **Real programs.** Every figure is from a synthetic target whose instrumented functions
  do nothing but call each other. The host's per-event cost in `Session`'s `Ingest`, not
  the transport, is what a debug build hits first.
- **The UI under this load.** The live run below held 21.8M events in 527 MB of event
  rows after 40 s; at 15M events/s that would be ~360 MB a second. The drain keeps up. Whether the thread lanes, the call matching and the coming
  flame graph keep up at that size is slice 4's question.
- **Memory in the target.** 24 MiB of rings mapped into every target attached to. 2^21
  (48 MiB) carried the C target's maximum. Whether to make this configurable is open.

## Reproducing

```sh
cargo test -p flambe-acquisition --lib shared                       # the ring protocol
cargo test -p flambe-acquisition --all-features --test acquisition  # live, debug
cargo test --release -p flambe-acquisition --all-features --test acquisition \
  -- shared_rings --nocapture                                      # live, release, prints the rate
cargo run --release -p flambe-acquisition --example m1-measure      # drain and probe cost
```

Change `--work` in the live test, or `INSTRUMENTATION_CAPACITY` in
`backends/frida/mod.rs`, to reproduce the other cells.

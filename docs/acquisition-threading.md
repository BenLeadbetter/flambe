# Threading model — `flambe-aquisition`

Which code runs on which thread, at which rate, and what it is therefore allowed
to do. Measurements live in [m1-acquisition.md](m1-acquisition.md); this is the
shape.

## Five contexts

| #   | Context                 | Thread                                   | Rate                      | Language                 | May allocate? |
| --- | ----------------------- | ---------------------------------------- | ------------------------- | ------------------------ | ------------- |
| 1   | Probe bodies, sampler   | **the target's own threads**             | per event (up to MHz)     | compiled C in `agent.js` | **never**     |
| 2   | Ring → RPC reply        | Frida's JS thread, **inside the target** | per poll                  | QuickJS                  | freely        |
| 3   | Batch ingest, interning | whoever calls `Session::poll`            | per poll, loops per event | Rust                     | not per event |
| 4   | Frida actor             | one owned `std::thread`                  | per command               | Rust                     | freely        |
| 5   | Publish                 | the store's thread                       | per poll                  | Rust                     | one `Arc`     |

"Per poll" is UI rate — tens of times a second, set by whoever drives
`Session::poll`, not by the target.

## What each context may do

**1 — the only realtime code in the project.** `push_event` claims a ring slot
with one `g_atomic_int_add`, writes 24 bytes into preallocated memory, and reads
`CLOCK_UPTIME_RAW` off the arm64 commpage. Multi-producer, wait-free, no lock, no
allocation, no syscall, ~60 ns per boundary. Nothing may be added here that
allocates, takes a lock, calls into JavaScript, or can block: any of them puts
the profile in reach of lying about the thing it is measuring. The rings are
fixed (instrumentation 2^18 × 24 B = 6 MiB; samples 4096 × 528 B ≈ 2.1 MiB) and
**overwrite** rather than block when the host falls behind — a wrap is counted
and reported as `dropped`, never hidden.

**2 — the throughput ceiling.** Reads the rings and flattens them for the RPC
reply. Everything expensive per event ends up here, which is why this is where
the ceiling is (~233k events/s, mean drain 76–85 ms) and not in the probe.

**3 — batch, not realtime.** `Recorder::push` is called per event but only ever
inside a drain: ~20k events in one burst, on one thread, with nothing else
touching the recorder. So it is written for throughput, not for latency or
concurrency — no locks, no atomics, no lock-free structures. What it does avoid
is allocation: the row buffer is amortised (`EventLog`), interning is per
_distinct_ function and stack, and the per-sample frame buffer is scratch owned
by the `Session` and reused. Anything deferrable is deferred to context 5 —
the batched round trip that names frames the host could not read from disk is
`Session::poll`'s job, not the drain loop's.

**4 — an actor because `frida::Script` is not `Send`.** It holds
`Rc<RefCell<..>>`, so one thread owns the runtime, device, session and script for
their whole lifetime and `FridaBackend` is a handle that sends it commands over
an `mpsc` channel. Teardown then has one obvious place to happen. Callers of
`Session::poll` **block** on this thread for the duration of a drain.

**5 — refcounts only.** `Recorder::snapshot` publishes one `Arc<Capture>`. The
persistent structures inside mean this copies a root pointer per collection plus
the one partially-filled tail chunk, bounded by `CHUNK_ROWS` (64 Ki rows,
1.5 MiB) however long the capture has run. `Capture`'s `PartialEq` is
`(id, generation)`, so a `Reader` watching one never scans an event array.

## Invariants

1. **Pull, don't push.** Nothing delivers events into the application. The host
   asks, the agent answers, and the drain cadence _is_ the reducer cadence. No
   action ever carries a single event.
2. **Hot and heavy are the same thread.** Contexts 3 and 5 run sequentially
   inside one `poll()`; they are not concurrent and are not synchronised.
   Nothing in the Rust crate is contended, which is why persistent structures
   cost a pointer chase here instead of a lock.
3. **One owner per stage.** The rings are the _only_ shared mutable state in the
   design: many producers (context 1), one consumer (context 2), and the
   consumer never leaves the target. Everything else is owned outright by one
   thread.
4. **Services are single-threaded, values cross threads.** `Session`,
   `Recorder`, `SymbolIndex` and `FridaBackend` are services: owned, `&mut`, and
   free to use `std` collections. Only `Arc<Capture>` crosses into the model —
   see the value-semantics rule in CLAUDE.md.

## Two sharp edges, recorded rather than fixed

**A drain can overrun a UI frame.** A mean drain of 76–85 ms against a 33 ms
budget means that under a heavy instrumented set the capture updates at ~12 Hz,
not 30, and `Session::poll` blocks its caller for that long. It must therefore
be driven from a blocking task, never from a tokio worker. Fixing the cause is
design.md §9 Q12.

**A record can be read torn.** `push_event` claims its slot atomically and _then_
writes the four fields, while `drainInstrumentation` reads every slot below
`ihead`. A probe that has claimed a slot but not finished writing it when the
host drains yields one bad record — at most one per producing thread per drain,
with a window of a few instructions, so rare rather than theoretical. The
comment in `agent.js` about only atomicity being required is accurate for the
flags and counters and **not** for the ring records. The fix is a commit marker
written last with a release barrier and a drain that stops at the first
uncommitted slot; it is not free, because tcc has no atomic builtins (which is
why `g_atomic_int_add` is used and `g_atomic_int_get` is not) so the barrier
needs inline asm on the ~60 ns path.

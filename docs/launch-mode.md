# Spike: spawn suspended, run to exit, nothing lost (design.md §9 Q13–Q15)

**Verdict: launch mode works, unprivileged, and the shared rings already keep a short
run's events.** Frida starts the program suspended. Flambé attaches, places the probes
and starts the thread-state poll, then lets it run. The capture then holds every call
the program made from the first statement of `main`. With the shared-memory transport,
the counts are exact whether the program returns from `main`, calls `exit` or `_exit`,
aborts or is killed with `SIGKILL`. No hold at exit was needed for that. What a hold
would still buy is narrower: thread names, the RPC fallback, and the last calls of
threads still running while another thread exits.

> **The questions** ([#14](https://github.com/BenLeadbetter/flambe/issues/14)):
>
> - **Q13.** Can Frida spawn a target unprivileged and keep the attach guarantees: a
>   probe in place before `main`, the thread-state poll working from the first
>   instruction, and no entitlements beyond those an attach needs?
> - **Q14.** How long does a spawn take before the program's first instruction?
> - **Q15.** Can the agent hold the process at exit until the host has drained it? Does
>   that hold for a program that calls `_exit` directly, or exits from another thread?

Everything below is reproducible with
`cargo run --release -p flambe-acquisition --example launch-measure`. The claim the
design rests on, exact counts from a launched target, is asserted by
`a_launched_target_is_traced_from_its_first_call_to_its_exit` in
`crates/flambe-acquisition/tests/acquisition.rs`.

## Method

`FridaBackend::launch` (new in this spike) asks frida-core to spawn the program. Frida
starts it suspended, before its first instruction, with its standard input, output and
error on pipes Frida holds, so the target cannot write to the terminal the TUI owns. The
backend then attaches and loads the agent exactly as an attach does. `Backend::resume`
lets the program run. `Session::launch` and `Session::resume` are the same at the
session's level.

The target is the C integration target (`tests/support/target.c`), with a short-lived
mode added for this spike: `--calls N` has each of its two threads call
`flambe_probe_a → b → c` N times, and `--exit` says how the program then ends. Each
thread counts its own trips round the loop, which can never lose an increment, and the
target writes those counts to the file `--report` names, since its stdout is a pipe.

For each way to end, on each transport, five runs:

1. launch the target with `--calls 1000`, about 50 ms of work per thread;
2. instrument a, b and c by name, start a capture, resume;
3. poll at UI rate (33 ms) until the session reports the target gone, then
   `Session::freeze_drained`, which reads the shared rings once more;
4. compare the capture's calls of a, b and c with the target's report.

Machine: Apple M3 Pro, macOS 26.7.1, SIP enabled, run as an ordinary user (uid 501). The
target is built with `cc -O0 -g`, which leaves it ad-hoc signed by the linker with no
entitlements.

## Q13: the attach guarantees hold

**Yes.** With the shared-memory transport, all 25 runs that did not end with a thread
exiting under another (below) captured exactly the 2,000 calls of each function the
target made, with nothing dropped:

| how the run ended      | runs | calls made | captured a / b / c | dropped |
| ---------------------- | ---- | ---------- | ------------------ | ------- |
| return from `main`     | 5    | 2,000      | 2,000 each         | 0       |
| `exit(0)` from `main`  | 5    | 2,000      | 2,000 each         | 0       |
| `_exit(0)` from `main` | 5    | 2,000      | 2,000 each         | 0       |
| `abort()`              | 5    | 2,000      | 2,000 each         | 0       |
| `SIGKILL` to itself    | 5    | 2,000      | 2,000 each         | 0       |

The main thread's first call is its first loop after argument parsing, so a probe not
in place before `main` would show as a short count, and none did.

- **The poll runs from the start.** In every shared-memory run, the earliest thread
  state in the capture comes before the earliest instrumented call.
- **Permissions: nothing beyond an attach.** No `sudo`, SIP enabled, a target with only
  the linker's ad-hoc signature. The hardened-runtime rules are the attach's
  ([spike-instrumentation.md](spike-instrumentation.md), Q4); launching is no way round
  them, and this spike did not test a hardened target.
- **Probes are placed by name before the program runs.** The host resolves the names
  from the executable on disk, as for an attach, so the module map Frida reports for a
  suspended process already has the executable in it.

## Q14: the cost is the injection, ~150 ms

From asking for the launch to the first statement of `main`, median **~150 ms** (all
twelve configurations between 144 and 164 ms). A plain exec of the same binary from
Rust reaches `main` in a median 26 ms, so Frida adds ~125 ms. The backend's own timings
(60 launches) say where it goes:

| step                                                | median  | range        |
| --------------------------------------------------- | ------- | ------------ |
| spawn, suspended                                    | 1.9 ms  | 1.3 – 287 ms |
| attach: inject frida-agent into the target          | 142 ms  | 124 – 191 ms |
| load and set up Flambé's agent script               | 5.7 ms  | 5.2 – 8.5 ms |
| read the module map, place three probes (`prepare`) | 2.2 ms  | —            |
| resume → the first statement of `main`              | 0.46 ms | —            |

- The **287 ms spawn** is the first of the process: frida-helper starting. Every later
  spawn takes about 2 ms.
- **The attach is the whole cost**, and it is the same injection an attach to a running
  process does. A launch is not slower than an attach; it just cannot hide the cost
  behind a process that was already running.
- None of it is in the capture: the program does not run until the resume, and from the
  resume to `main` is under half a millisecond (dyld finishing its work). For the loop,
  "run again" costs ~150 ms before the program starts, on top of the program itself.

## Q15: no hold needed for the counts; a hold would still buy three things

**A hold at exit is not needed for exact call counts.** That's the result above. The
rings are in memory the host maps, and the host's mapping outlives the target
([spike-shared-memory.md](spike-shared-memory.md)). A record finished before the process
died is still there for the final read, however the process died. `_exit`, `abort` and
`SIGKILL` lose nothing, and none of those could be intercepted at all.

Nothing was built to hold the process at exit, so whether a hold works for `_exit`, or
for an exit from another thread, is still untested. These are what it would still buy:

1. **Thread names.** No shared-memory run had a single thread named in its capture,
   though the worker names itself. Names reach the host over RPC, at a refresh once a
   second and at `stop`, and a run of ~50 ms has neither. Names are what the thread
   lanes are labelled with.
2. **The RPC fallback.** When the agent cannot map the shared region, events live in
   the agent's memory and die with the process. Of 30 RPC runs, 22 captured nothing at
   all and the rest only part of the run. That is the 33 ms drain interval against a
   ~50 ms program.
3. **Threads still calling while another exits.** With `--exit thread` the worker calls
   `exit` while `main` is still in its loop. The capture held all the calls made before
   `exit` was called, and about a hundred more (≈5 ms), but missed the last 13–15
   calls before the target's report, with nothing dropped from the rings:

   | calls made | made before `exit` | captured |
   | ---------- | ------------------ | -------- |
   | 1,626      | 1,515              | 1,611    |
   | 1,641      | 1,532              | 1,628    |
   | 1,932      | 1,822              | 1,919    |
   | 2,286      | 2,054              | 2,272    |
   | 2,104      | 1,997              | 2,091    |

   Nothing was dropped, so the probes stopped firing; the records weren't lost. The likely
   cause is Frida's own exit handling taking the agent down part way through `exit`,
   while `main` keeps calling. This spike did not confirm that. It loses a few calls at
   the very end, and only from threads that keep working through another thread's
   `exit`.

**What is still unknown for #16:** why a session ended. The frida crate (0.17.2) says
only that a session is detached, not whether the process exited, crashed or was killed,
and its exit status is not ours to `waitpid`: frida-helper is the process's parent.
A truncated capture has to say so, so #16 needs that reason, from frida-core's
`detached` signal or elsewhere.

## What it means for the rest of launch mode

- **#15, launch from the app.** `FridaBackend::launch`, `Backend::resume` and
  `LaunchSpec` (program, arguments, working directory; a value type for the model) are
  in place. The target's output is on Frida's pipes. Showing it needs frida-core's
  `output` signal, which the crate does not wrap. `Phase` and the intents are still to
  do.
- **#16, the final drain at exit.** Most of its premise is gone: with shared memory a
  normal exit already loses nothing. What remains: thread names before exit (written
  into the shared region, or sent when the agent is disposed), the RPC fallback, and
  telling exit from crash from kill.
- **#17, relaunch.** Nothing here changes it. Probes are placed by name, resolved
  afresh in each process, as the issue says.
- **#18, pending probes in dlopened libraries.** Not measured. Frida's module observer
  is the obvious way to see a library load. Whether it fires before the library's code
  can run is the question #18 has to answer first.

## Changes

- `LaunchSpec` and `Backend::resume`, in `backend.rs`; `AcquisitionError::Launch`.
- `FridaBackend::launch`: the agent thread now takes a target, to attach to or to
  spawn. A launched target that cannot be set up is killed, and so is one dropped
  before it was resumed: it would otherwise stay suspended for good.
- `Session::launch` and `Session::resume`.
- `target.c`: `--calls`, `--exit`, `--report`.
- `examples/launch-measure.rs`, and the integration test.

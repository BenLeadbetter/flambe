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

- **#15, launch from the app.** Done: see [In the app](#in-the-app-15-17). The
  target's output is on Frida's pipes, and unread output does not block it (a test
  writes 2 MiB). Showing it needs frida-core's `output` signal, which the crate does not
  wrap: a follow-up issue.
- **#16, the final drain at exit.** Most of its premise is gone: with shared memory a
  normal exit already loses nothing. What remains: thread names before exit (written
  into the shared region, or sent when the agent is disposed), the RPC fallback, and
  telling exit from crash from kill.
- **#17, relaunch.** Done: the instrumented set is kept by module and offset, which
  is the same in every run. See [In the app](#in-the-app-15-17).
- **#18, pending probes in dlopened libraries.** Done in the acquisition layer (see
  below), and the app shows a probe waiting for its library as `~` until it goes on.

## Probes that wait for their library (#18)

A library a program opens with `dlopen` is not mapped when the program starts, so a
function in it has no address to put a probe on. Now such a probe **waits**:
`Session::instrument_when_loaded` takes a function by module and offset, which is how
#17 will carry a set from one run to the next. If the module is loaded, the probe goes
on at once. If not, it waits in `Session::waiting()` and goes on as the module loads.

- **The agent places it before any of the library's code runs.** Frida 17's module
  observer (`Process.attachModuleObserver`) calls the agent on the thread that is
  loading the library, inside `dlopen`, before dyld runs the library's initialisers. A
  test library whose constructor calls the instrumented function shows it: the capture
  holds every call, the constructor's included, and that call's stack runs back
  through dyld's `runInitializers` to `dlopen`. Placing the probe took ~2 ms, with the
  target's other threads held still, as for any probe (issue #32).
- **The host learns where the probe went from the ring.** Before the probe goes on, the
  agent writes a placement record (kind 3, the probe's index and its address) into the
  instrumentation ring. So the placement comes ahead of the probe's first call, even
  when the target exits before it can be asked anything. The session turns it into a
  `RawEvent::ProbePlaced`, and the probe's calls are its function's from then on. A
  placement made while nothing was recording has been skipped with the ring's old
  records, so `start` asks the agent for the placements it made. `ring::VERSION` is now 3.
- **Only a module and offset can wait.** A spec that names a function alone, and is in
  no loaded module, is still an error: waiting for it would make a typo look like a
  probe waiting for a library.

**What is not done:**

- **A target that exits before the next poll leaves the function named by its spec**
  (`libfoo.dylib+0x3f5c`), and frames in the library unresolved. Both need the target
  to be asked, for the module map and the name, and it is gone. A spec with the
  module's path would let the host read the library from disk instead.
- **A probe in a library that is then `dlclose`d** is not handled, here or for a probe
  placed by address in a library that was already loaded. Taking the probe off code that
  is no longer mapped would write to memory that isn't there:
  [#36](https://github.com/BenLeadbetter/flambe/issues/36).

The tests are `a_probe_waits_for_its_library_and_traces_it_from_its_load`,
`a_probe_placed_while_idle_traces_the_next_capture` and
`a_waiting_probe_that_is_removed_never_goes_on`, against `tests/support/library.c`.

## In the app (#15, #17)

`flambe launch ./bin --env NAME=VALUE -- args` opens the TUI with the program ready to
run, and `flambe` alone opens it with no process. The **launch panel** (`P`) holds the
launch config: program, arguments, working directory and extra environment, a
`LaunchSpec` in the model. Arguments and environment are typed as a shell would split
them. A paste goes into the field being typed into, and `y` copies the selected field,
quoted as it is shown.

**Functions are chosen before the first run.** With nothing attached, the program's
functions are read from its file as if it were loaded at 0, so a listed address is the
function's offset into its module. `i` then chooses a function (marked `x`) rather than
instrumenting it.

**A run.** `space` launches the program suspended. The chosen functions go on, each placed
or waiting for its module, a capture starts, and only then does the program run. The
phase goes `Launching`, `Recording`, then `Exited { pid }` when the program ends. The
capture stays up, there is no error, and the set stays chosen. `space` freezes early and
leaves the program running. `X` kills it, and so do detaching and quitting: Flambé
started it, and holds its output's pipes. While nothing records, the acquisition thread
checks every 100 ms that the program is still there, since no drain would notice it
exit.

**The set by module and offset.** The instrumented set is keyed by
`Function { module, offset }`, serialised `module+0xoffset`, rather than by runtime
address, which ASLR makes wrong in the next run. Addresses stay the handle in the keys
and intents: an address is turned into a function from the symbol browser's list
(`FunctionList` keeps the base it was read at) or the selected call's stack. Every probe
goes on through `Session::instrument_when_loaded`, so attaching and launching share one
path. `space` after an exit runs the program again with the same set, and the end-to-end
test shows a set chosen in one run on the next from its first instruction.

Tested end to end over remote control (`crates/flambe/tests/launch.rs`). A run of
`demo-target --calls 500` with `flambe_probe_a`, `b` and `c` chosen holds exactly 3,000
entries and exits, with nothing dropped. A relaunch with `a` and `c`, chosen in a
previous run, holds exactly 2,000.

## Changes

- `LaunchSpec` and `Backend::resume`, in `backend.rs`; `AcquisitionError::Launch`.
- `FridaBackend::launch`: the agent thread now takes a target, to attach to or to
  spawn. A launched target that cannot be set up is killed, and so is one dropped
  before it was resumed: it would otherwise stay suspended for good.
- `Session::launch` and `Session::resume`.
- `target.c`: `--calls`, `--exit`, `--report`.
- `examples/launch-measure.rs`, and the integration test.

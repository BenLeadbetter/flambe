# Flambé

**An interactive profiling workbench for macOS.** Choose a few functions, instrument
them in the still-running process, see exactly their calls, follow the slow one back up
its call stack, instrument more, record again — in seconds, from the terminal.

> **Status: pre-alpha.** The acquisition layer is real and tested against live
> processes. It attaches, polls each thread's run state, instruments chosen functions,
> and gets exact entry and exit events back on the same timeline. The TUI attaches,
> records and freezes a capture, and draws thread lanes. Its symbol browser
> instruments and uninstruments functions on the live process, and a flame chart under
> the lanes shows their calls. The call-stack tab shows how a selected call was
> reached, and instruments its callers from there. See
> [docs/design.md](docs/design.md) for the design, the
> [roadmap](https://github.com/users/BenLeadbetter/projects/1) for what is planned, and
> [docs/m1-acquisition.md](docs/m1-acquisition.md) for what has been measured. To
> build, test or run it, see [CONTRIBUTING.md](CONTRIBUTING.md).

---

## The idea

Conventional profilers collect everything, then let you look at it. Flambé inverts that:

> collect just enough information to decide what information to collect next.

```
        record  ──▶  inspect  ──▶  select a function
          ▲                              │
          │                              ▼
          └──────────────────────  instrument it
```

Flambé shows you only what you asked for. Attach, and you see thread lanes — which
threads are running, blocked or waiting — and nothing else. Open the symbol browser,
type `update`, and press `i` on `updateScene()`. Flambé instruments that one function in
the live process. Press `space` to record a two-second window. Now the flame graph holds
_exact_ calls of `updateScene()` — count, total time, median — and nothing you did not
choose. One call is slow. Select it and open the call-stack tab: it shows how that call
was reached, including callers nobody has instrumented. Press `i` on the frames you
suspect. Record again. Repeat.

No recompiling. No relaunching. No leaving the terminal.

## Why

macOS has excellent profiling pieces and no tool that combines them this way:

- **Instruments** is the benchmark integrated solution, but it ties you to the Xcode
  environment and does not let you say "instrument exactly these functions, right now".
- **[samply](https://github.com/mstange/samply)** is a great modern CLI sampling
  profiler — but it is sampling only, and hands you off to a browser UI.
- **[Frida](https://frida.re/)** does arbitrary dynamic function instrumentation
  beautifully, but it is a scripting toolkit, not a profiler UI.
- **DTrace** is a powerful native substrate that few people want to write by hand.
- **[Orbit](https://orbitprofiler.com/)** had exactly this sampling + dynamic
  instrumentation workflow — on Windows and Linux, and it is unmaintained.

Flambé is the orchestration and interaction layer that none of them provides. Where it
can, it stands on their engines rather than writing new ones.

## Planned shape

```
┌─ Process: MyApp (48172) ─────────────────────────────────────┐
│ Recording: OFF     1.24s capture     8 threads     10 cores  │
├──────────────────────────────────────────────────────────────┤
│ CPU / scheduling                                             │
│  0  ███████████░░██████████████░░░░████████████              │
│  1  ░░░████████████████░░░░███████████████████               │
│                                                              │
│ Threads                                                      │
│  main       ███████████████████████████████████              │
│  render     ░░█████████████████████████████████              │
│  worker-1   ░░░░░░████████████████████░░░░░░░                │
│             <------ selected window ------>                  │
├──────────────────────────────┬───────────────────────────────┤
│ Flame graph (instrumented)   │ [Symbols]  Call stack         │
│ renderFrame        82 ms     │ filter: update_               │
│  updateScene  41ms ·····     │   I  function                 │
│   updateNodes 35ms           │   X  updateScene              │
│                              │      updateLights             │
├──────────────────────────────┴───────────────────────────────┤
│ [space] record  [tab] symbols/stack  [i] toggle instrumented │
└──────────────────────────────────────────────────────────────┘
```

Intended CLI:

```console
$ flambe                     # open with no process: launch one (P) or attach
$ flambe attach 48172        # attach to a running process
$ flambe attach mixxx        # ... or to the one process with that name
$ flambe launch ./my-app -- --flag   # run it under Flambé (space), traced from its first instruction
$ flambe inspect capture.fl  # open a saved capture in the TUI
$ flambe export --gecko      # hand off to the Firefox Profiler
```

The flame graph is built from **instrumented calls only** — no sampled stacks — so
everything in it is exact, and a capture with nothing instrumented is deliberately
empty apart from the thread lanes. The TUI is optimised for the fast investigation loop;
exporting to the Firefox Profiler stays available when you want the large polished
visualisation.

## What has to be true first

The project rests on one unproven question: _can we get exact entry/exit events for a
chosen subset of functions in an already-running process on current macOS, under normal
developer permissions, without relaunching it?_

Milestone 0 is a spike that answers that with Frida, DTrace and `xctrace` before a line
of UI is written. If the answer is no, the design changes. See
[docs/design.md](docs/design.md) §3.

## Name

**Flambé** is the tool; `flambe` is the crate, repo and binary.

> _flamegraph_ is the visualisation. _Flambé_ is what you use to cook a profile.

There is a deprecated Haxe game engine, a dormant ML framework, and an Erlang profiler
called `eflambe` in the world. None is a native systems profiler; see
[docs/design.md](docs/design.md) §8.

## Prior art and thanks

[Orbit](https://orbitprofiler.com/) for the workflow, [samply](https://github.com/mstange/samply)
and the [Firefox Profiler](https://profiler.firefox.com/) for the sampling and data
model, [Frida](https://frida.re/) for the instrumentation mechanism,
[Tracy](https://github.com/wolfpld/tracy) for showing how rich a timeline can be, and
the [flamegraph](https://crates.io/crates/flamegraph) crate for making all of this normal.

## License

TBD — likely MIT/Apache-2.0 dual, matching the Rust ecosystem.

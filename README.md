# Flambé

**An interactive profiling workbench for macOS.** Sample broadly, find something
suspicious, instrument exactly that function on the still-running process, record again
— in seconds, from the terminal.

> **Status: pre-alpha.** The acquisition layer is real and tested against live
> processes — attach, sample, instrument a chosen function, get exact entry/exit events
> back on the same timeline as the samples. The TUI is a bare shell so far: it attaches,
> records and freezes a capture, and has no views yet. See [PLAN.md](../PLAN.md) for the
> architecture and milestones, and [docs/m1-acquisition.md](../docs/m1-acquisition.md)
> for what has been measured.

---

## Development

The day-to-day commands are in the [justfile](justfile). [`just`](https://github.com/casey/just)
comes with the Nix dev shell (`nix develop`), or install it with `brew install just`.
`just` alone lists the commands:

| Command | What it does |
| --- | --- |
| `just run` | Runs the `flambe` binary. Arguments after `run` go to `flambe`; `just run --help` lists its subcommands. |
| `just test` | Runs every test in the workspace with all features enabled. The acquisition tests compile a small C target and attach to it, so they need `cc`. |
| `just log` | Streams Flambé's own logs (subsystem `dev.flambe`) from the macOS unified log. The TUI owns the terminal, so this is where its logging goes. A copy is also written to `~/Library/Logs/flambe/`. |
| `just run-example` | Starts the demo target: two threads calling `flambe_probe_a → b → c` in a loop. It prints its pid. |

## The idea

Conventional profilers collect everything, then let you look at it. Flambé inverts that:

> collect just enough information to decide what information to collect next.

```
        record  ──▶  inspect  ──▶  select a function
          ▲                              │
          │                              ▼
          └──────────────────────  instrument it
```

You start with cheap statistical sampling — thread lanes, CPU occupancy, a flame graph.
You spot that `updateNodes()` looks expensive but you cannot tell why. You put the cursor
on it and press `i`. Flambé instruments that one function in the live process. You press
`space` to record a two-second window. Now you have *exact* calls — count, total time,
median, and what they called — laid over the same timeline as the samples. You see
`expensiveThing()` inside it. Press `i` again. Repeat.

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
├──────────────────────────────────────────────────────────────┤
│ Call tree                                                    │
│ > renderFrame()                             38.2%            │
│   > updateScene()                           21.4%            │
│     > updateNodes()                         17.9%            │
├──────────────────────────────────────────────────────────────┤
│ [space] record  [enter] inspect  [i] instrument  [←→] zoom   │
└──────────────────────────────────────────────────────────────┘
```

Intended CLI:

```console
$ flambe attach 48172        # attach to a running process
$ flambe record ./my-app     # launch and capture
$ flambe inspect capture.fl  # open a saved capture in the TUI
$ flambe export --gecko      # hand off to the Firefox Profiler
```

Samples and instrumented calls are **two kinds of evidence about one timeline**, not two
separate modes. The TUI is optimised for the fast investigation loop; exporting to the
Firefox Profiler stays available when you want the large polished visualisation.

## What has to be true first

The project rests on one unproven question: *can we get exact entry/exit events for a
chosen subset of functions in an already-running process on current macOS, under normal
developer permissions, without relaunching it?*

Milestone 0 is a spike that answers that with Frida, DTrace and `xctrace` before a line
of UI is written. If the answer is no, the design changes. See PLAN.md §3.

## Name

**Flambé** is the tool; `flambe` is the crate, repo and binary.

> *flamegraph* is the visualisation. *Flambé* is what you use to cook a profile.

There is a deprecated Haxe game engine, a dormant ML framework, and an Erlang profiler
called `eflambe` in the world. None is a native systems profiler; see PLAN.md §8.

## Prior art and thanks

[Orbit](https://orbitprofiler.com/) for the workflow, [samply](https://github.com/mstange/samply)
and the [Firefox Profiler](https://profiler.firefox.com/) for the sampling and data
model, [Frida](https://frida.re/) for the instrumentation mechanism,
[Tracy](https://github.com/wolfpld/tracy) for showing how rich a timeline can be, and
the [flamegraph](https://crates.io/crates/flamegraph) crate for making all of this normal.

## License

TBD — likely MIT/Apache-2.0 dual, matching the Rust ecosystem.

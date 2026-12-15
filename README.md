```text
             {_  {______{_______ {__                       {__
       {_  {___ {____{____       {__                       {__           {__
  {_     {____{________{__       {__   {__    {___ {__ {__ {__         {__
{   {_ {___{__________{_______   {__ {__  {__  {__  {_  {__{__ {__   {_   {__
  {_     {____{__________{       {__{__   {__  {__  {_  {__{__   {__{_____ {__
       {_  {___ {______{__       {__{__   {__  {__  {_  {__{__   {__{_
             {_  {____{___      {___  {__ {___{___  {_  {__{__ {__    {____
```

An interactive profiling workbench.

Dynamically browse the symbols of a running process, instrumenting them to record
flame charts in real time. Inspect each recorded call from the instrumented set.
Follow the call stack of any captured function call. Get a summary of the process'
logical threads and their respective states across the timeline of the capture.

With Flambé you can get hands-on with a running process and hunt down performance
bugs and bottlenecks.

## Demo

Here's a short demonstration, attaching to a running
[Mixxx](https://github.com/mixxxdj/mixxx) process.

- Instrumenting the main waveform's render method
- Recording a short capture where we can see the render method called over time
- Inspecting the call stack and extending the instrumented set
- Recording a second capture with more of the call stack and information

[![Flambé demo](docs/demo.png)](https://asciinema.org/a/5VKBmH05TXWAVYbJ)

## Features

- 🔌 **Attach** to a running process
- 🚀 **Launch** and relaunch a process from within the app with custom args
- 🔍 **Browse** the process's symbols to instrument or de-instrument live
- 🎯 **Exact** entry and exit times (via Frida). Not sampled.
- ⏯️ **Pause** and resume the recording to capture and re-capture
- 🔥 **Flame chart** with zoom, scroll and selection
- 📚 **Call stack** inspector to dig in to particular call
- 🧵 **Thread lanes** display sampled run state (running, blocked, waiting)
- ⚡ **Fast**: (blazingly?) around 140ns per instrumented call

## Installation

```sh
cargo install flambe --locked
```

The build needs:

- Rust 1.88 or newer;
- the Xcode command-line tools (`xcode-select --install`), for the C and assembly in the
  probe's stack walk;
- network access the first time, to download Frida's devkit.

## Permissions

Flambé doesn't need `sudo`, and SIP can stay enabled.

| Target type                     | Support                           |
| ------------------------------- | --------------------------------- |
| Local build                     | Just works ✅                     |
| Hardened runtime target         | Must be signed with entitlements* |
| System binary and App Store app | Can't be attached to ❌           |

*Hardened binaries need signing with

- `com.apple.security.get-task-allow`
- `com.apple.security.cs.allow-unsigned-executable-memory`

## Platform Support

- macOS (arm64)

Linux (x86-64) is planned for a future iteration.

## Credits

- [Orbit](https://orbitprofiler.com/) - The original inspiration for Flambé.
- [Frida](https://frida.re/) - The "backend" of Flambé allowing dynamic instrumentation of a running process.
- [Ratatui](https://ratatui.rs/) - The front-end for Flambé's Elm-like application model.
- [Claude](https://claude.com/) - Who helped me turn this ambitious side project into a reality.

## Contributing

Contributions generally welcome!

Please see [CONTRIBUTING.md](CONTRIBUTING.md) for more information.

## Name

> Flambé | (of food) covered with alcohol, especially brandy and allowed to burn for a short time

Use Flambé to cook up flame charts 🔥

## License

Dual licenced MIT/Apache-2.0

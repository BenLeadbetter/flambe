# Remote control

Status: **done** (2026-11-11). Slice 1 adds `flambe-remote`, `flambe serve` and an E2E test.
Slice 2 adds `flambe mcp`. Both are tested against a live process.

Remote control lets a test, a script or an agent drive a running Flambé and read back
what it shows, without a terminal. It adds no new path into the reducer. Remote control
sends the same requests the keyboard does, and reads the same state the TUI draws.

`flambe-remote` knows neither the application nor the TUI: its `Server` is generic over
the state it serves (any `Serialize` value) and the intents it takes (any
`Deserialize` type), and the binary instantiates it with the composed store's
`flambe_tui::State` and `flambe_tui::Request`. A request is an application
`flambe_core::Intent` (`"ToggleRecording"`, `{"Attach":{"pid":N}}`) or one of the
TUI's own (`{"Focus":{"pane":"Timeline"}}`), told apart by shape, so either is sent as
it always was. The state is the application's model and the TUI's flattened into one
object: `phase` and `capture` sit beside `focus`, `tab`, `filter_editing` and
`launch_panel`.

```sh
cargo test -p flambe-remote                   # protocol and the doc examples, over a scripted session
cargo test -p flambe --test remote            # the real binary on demo-target, over the socket
cargo test -p flambe --test launch            # the same, launching demo-target rather than attaching
cargo test -p flambe --test mcp               # the same, as an MCP client sees it
```

## Three ways in

| Command                                               | What it is                                                                                    |
| ----------------------------------------------------- | --------------------------------------------------------------------------------------------- |
| `FLAMBE_REMOTE=<path> flambe attach <process>`        | the TUI, also listening on a socket (or `--socket <path>`)                                    |
| `FLAMBE_REMOTE=<path> flambe [launch <program>]`      | the TUI with no process, or with a program ready to launch, also listening on a socket        |
| `flambe serve [--attach <process>] [--socket <path>]` | headless: no terminal, exits on `Quit`, SIGINT or SIGTERM after detaching                     |
| `flambe mcp [--socket <path>]`                        | an MCP server on stdio, over a socket; without `--socket` it starts and stops its own `serve` |

A `<process>` is a pid, or a name if exactly one running process has it: the file name
of its executable, matched exactly. A name that matches no process, or several, is an
error that lists them. The `Attach` intent takes only a pid.

## The wire

The format is newline-delimited JSON over a Unix socket. Each request is one line, and
each reply is one line, in order.

| `op`     | request fields    | `ok` reply                                   |
| -------- | ----------------- | -------------------------------------------- |
| `intent` | `intent`          | `null`, sent at once; the effect comes later |
| `state`  |                   | the whole state                              |
| `screen` | `width`, `height` | `{ "text": … }`                              |

A failure replies `{"error": "…"}`, and the connection stays open. An intent that is
neither kind fails with serde's message for an untagged enum ("data did not match any
variant"), not the name of the unknown variant. The request lines and replies are shown,
and run, as examples in `flambe-remote`'s crate docs and in `flambe_core::intent`. The socket's privacy is tested in `flambe-remote/tests/roundtrip.rs`,
and the capture summary in `flambe-acquisition/tests/session_model.rs`.

A length of time, such as the timeline's zoom, is serde's form of a `Duration`: whole
seconds and the nanoseconds past them. So 10 ms a column, from 1.5 s into the capture,
is this request, laid out here for reading and sent as one line:

```json
{
  "op": "intent",
  "intent": {
    "SetViewport": {
      "viewport": {
        "At": {
          "start": { "secs": 1, "nanos": 500000000 },
          "per_column": { "secs": 0, "nanos": 10000000 }
        }
      }
    }
  }
}
```

`"Fit"` shows the whole capture and `{"Follow":{"per_column":…}}` the newest time. The
model's `viewport` is what was set, kept on a column boundary and a zoom step.

```sh
just serve --attach <pid> --socket /tmp/f.sock
echo '{"op":"intent","intent":"ToggleRecording"}'      | socat - UNIX-CONNECT:/tmp/f.sock
echo '{"op":"intent","intent":{"Attach":{"pid":123}}}' | socat - UNIX-CONNECT:/tmp/f.sock
echo '{"op":"state"}'                                  | socat - UNIX-CONNECT:/tmp/f.sock
echo '{"op":"screen","width":120,"height":40}'         | socat - UNIX-CONNECT:/tmp/f.sock
```

**The wire format is derived, never written by hand.** Both intent enums derive
`Deserialize`, and both models derive `Serialize`. A new key binding is a new `Intent`
variant, and a new model field shows up in `state`. Neither change touches
`flambe-remote`. The one written
choice is `Capture`'s `Serialize`. It sends a summary (id, generation, frozen, duration,
span, thread count, the threads' names by id, event counts, dropped) and never the
events. A test holds a 50,000-sample capture under 1 KB.

**This is not a stable API.** The format changes whenever the model changes. It is meant
for tests and agents that work from this repository.

**Only intents go in.** `Action` mixes user requests with results that only effects
produce (`Attached`, `CaptureAdvanced`). An `Intent` is only the first kind, and the TUI's
components send `Request`s of intents too. So a remote client can do exactly what a
keypress can, and cannot forge a result.

**Clients wait by polling.** `Client::wait_until` polls `state` until a condition holds
or a deadline passes. It never sleeps and hopes. Nothing so far needs push, so there is
no subscription.

**The socket is private.** It is mode `0600`, set right after `bind`. The default path is
`$TMPDIR/flambe-<pid>.sock`, and on macOS `$TMPDIR` is a per-user `0700` directory, so
the moment between bind and chmod is not exposed. Whoever can connect can attach to
processes as you. If a socket file is left over and nothing listens on it, it is
replaced. If something does listen on it, `bind` refuses with `AddrInUse`.

## Launching

A client can run a program under Flambé as a user at the terminal would (issue #15):

1. `{"SetLaunch":{"program":"/path/to/bin","args":["--flag"],"env":["NAME=VALUE"]}}`
   sets the launch config, the model's `launch`. With nothing attached, the program's
   functions are read from disk, so they can be listed and chosen before it runs.
2. `Instrument` with an address the browser lists chooses a function: it is in the
   `instrumented` set as `"Chosen"`.
3. `"Launch"` runs it suspended, puts the set on it, starts a capture and only then lets
   it run. The phase goes `Launching`, then `Recording`, then `{"Exited":{"pid":N}}` when
   the program ends, with the capture kept and no notice. `"Kill"` ends it early, and
   `Quit` kills it too.
4. `"Launch"` again runs it again, with the same set.

The `instrumented` set is keyed `module+0xoffset`, a function's offset into its module.
That is the same in every run, wherever ASLR puts the module, and it is why the set
carries from one run to the next (issue #17). A probe's state is `"Chosen"`, `"Adding"`,
`{"On":n}`, `{"Waiting":n}` (its library is not loaded yet) or `{"Removing":n}`.

**`SetLaunch` and `Launch` run any program, as the user Flambé runs as.** That is the same
trust as `Attach`, and the socket is the same `0600`. **`Copy` writes the clipboard** of
the Mac Flambé runs on, as `y` does at its terminal.

## MCP

MCP (Model Context Protocol) is how an AI client calls tools that a program offers. The
client starts the program and speaks JSON-RPC over its stdin and stdout. Register Flambé
with:

```sh
cargo build -p flambe
claude mcp add flambe -- "$PWD/target/debug/flambe" mcp
```

| Tool       | Does                                                                             |
| ---------- | -------------------------------------------------------------------------------- |
| `intent`   | sends a request; its JSON schema (an `anyOf` of the two intent enums) is derived |
| `state`    | the state as JSON                                                                |
| `screen`   | the screen as text                                                               |
| `wait_for` | waits for a phase, then returns the state; on timeout, fails with the last state |

The adapter is built on `rmcp` (pinned at `=3.9.0`). That raises the `flambe` binary's
minimum Rust version to 1.88. The library crates stay at the workspace's 1.85. In this
process stdout is the MCP channel, so nothing else may write to it, which matches the
TUI's rule.

## Deferred

- **Replaying intents from a file.** The NDJSON intent lines already work as a replay
  format. Nothing reads them back yet.
- **Push (subscribe).** Add it if polling `state` turns out to be too slow.

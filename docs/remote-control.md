# Remote control

Status: **done** (2026-11-11). Slice 1 adds `flambe-remote`, `flambe serve` and an E2E test.
Slice 2 adds `flambe mcp`. Both are tested against a live process.

Remote control lets a test, a script or an agent drive a running Flambé and read back
what it shows, without a terminal. It adds no new path into the reducer. Remote control
sends the same `Intent` values the keyboard does, and reads the same `Model` the TUI
draws.

```sh
cargo test -p flambe-remote                   # protocol and the doc examples, over a scripted session
cargo test -p flambe --test remote            # the real binary on demo-target, over the socket
cargo test -p flambe --test mcp               # the same, as an MCP client sees it
```

## Three ways in

| Command                                               | What it is                                                                                    |
| ----------------------------------------------------- | --------------------------------------------------------------------------------------------- |
| `FLAMBE_REMOTE=<path> flambe attach <process>`        | the TUI, also listening on a socket (or `--socket <path>`)                                    |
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
| `state`  |                   | the whole `Model`                            |
| `screen` | `width`, `height` | `{ "text": … }`                              |

A failure replies `{"error": "…"}`, and the connection stays open. The request lines
and replies are shown, and run, as doctests: the wire in `flambe-remote`'s crate docs, the
socket's privacy on `Server::bind`, the intent forms in `flambe_app::intent`, and the
capture summary on `Capture`'s `Serialize`.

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

**The wire format is derived, never written by hand.** `Intent` derives `Deserialize` and
`Model` derives `Serialize`. A new key binding is a new `Intent` variant, and a new
model field shows up in `state`. Neither change touches `flambe-remote`. The one written
choice is `Capture`'s `Serialize`. It sends a summary (id, generation, frozen, duration,
span, thread count, the threads' names by id, event counts, dropped) and never the
events. Its doctest holds a 50,000-sample capture under 1 KB.

**This is not a stable API.** The format changes whenever the model changes. It is meant
for tests and agents that work from this repository.

**Only intents go in.** `Action` mixes user requests with results that only effects
produce (`Attached`, `CaptureAdvanced`). An `Intent` is only the first kind, and the TUI's
key map returns `Intent` too. So a remote client can do exactly what a keypress can, and
cannot forge a result.

**Clients wait by polling.** `Client::wait_until` polls `state` until a condition holds
or a deadline passes. It never sleeps and hopes. Nothing so far needs push, so there is
no subscription.

**The socket is private.** It is mode `0600`, set right after `bind`. The default path is
`$TMPDIR/flambe-<pid>.sock`, and on macOS `$TMPDIR` is a per-user `0700` directory, so
the moment between bind and chmod is not exposed. Whoever can connect can attach to
processes as you. If a socket file is left over and nothing listens on it, it is
replaced. If something does listen on it, `bind` refuses with `AddrInUse`.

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
| `intent`   | sends an `Intent`; its JSON schema is derived from the type                      |
| `state`    | the model as JSON                                                                |
| `screen`   | the screen as text                                                               |
| `wait_for` | waits for a phase, then returns the model; on timeout, fails with the last model |

The adapter is built on `rmcp` (pinned at `=3.9.0`). That raises the `flambe` binary's
minimum Rust version to 1.88. The library crates stay at the workspace's 1.85. In this
process stdout is the MCP channel, so nothing else may write to it, which matches the
TUI's rule.

## Deferred

- **Replaying intents from a file.** The NDJSON intent lines already work as a replay
  format. Nothing reads them back yet.
- **Push (subscribe).** Add it if polling `state` turns out to be too slow.

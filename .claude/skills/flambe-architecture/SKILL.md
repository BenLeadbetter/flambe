---
name: flambe-architecture
description: Flambé's store architecture and value-semantics rules. Use this whenever you write or change code in flambe-core, flambe-app or flambe-tui (actions, intents, the reducer, effects, Deps, the model, the TUI's own model and reducer, views, key bindings), and whenever you define or change any type that could end up in the model, such as Capture. Also use it for design questions like "where should this logic live?", "how does a keypress reach the model?" or "can I store X in the model?", even if the user never says "architecture".
---

# Flambé architecture: the store and its values

`flambe-app` is a [uniflow](https://crates.io/crates/uniflow) store. These rules keep it
a store you can trust. If a request would break one of them, say so before you
implement anything.

## Where things live

- **`flambe-core`** holds the values: the capture model (with the `Recorder` that
  writes it), the pure projections over a capture (lanes, flame chart, call stacks), the
  application's `Model` and the `Intent`s that change it. Plain data and inherent
  accessors only: nothing that needs a service, an effect or a scan of the target.
- **`flambe-app`** holds the application's behaviour over that model: its `Action`s
  (intents plus the results effects report), the reducer, effects and `Deps`.
- **`flambe-acquisition`** holds the services that make captures: sessions, backends,
  symbols, formats.
- **`flambe-tui`** depends on `flambe-core` alone, tests included. State only a terminal
  UI needs (focus, the tab shown, text being typed) is in its own `Model`, changed by
  its own `Intent`s; `flambe_tui::store::wrap` wraps the application's reducer with
  `uniflow::StoreBuilder::wrap`, and the binary builds the composed store. Never put UI
  state in `flambe_core::Model`, and never make the TUI reducer write the
  application's model: hand the application an intent instead, as finishing a launch
  edit does with `SetLaunchField`.

## All user interaction is an action

A keypress becomes an `Action`, a pure reducer turns the old model into a new one, and
the UI draws that new model. No other path leads from input to the model, and nothing
outside the reducer changes it.

Anything asynchronous or impure is reached through an `Effect` and uniflow's `Deps`,
never from inside the reducer. That covers the live session, the `Backend`, symbol
lookup and file IO.

**Why:** with a pure reducer, any state can be rebuilt from a sequence of actions. That
is what makes the model testable without a terminal or a process (see
`crates/flambe-app/tests/reducer.rs`). One side door would end that.

## State is values; behaviour is services

Anything Flambé _stores_ is one of three things: plain old data, `rpds` persistent
structures, or `Arc`-wrapped shared data. All of it is cheap to clone, cheap to compare
and `Send + Sync`. This is not limited to the app model. It applies to every type any
crate defines that could end up in the store, `flambe-core`'s first of all, so that
bringing a type into uniflow takes a re-export, not a rewrite.

| Instead of | Use                                           |
| ---------- | --------------------------------------------- |
| `String`   | `Arc<str>`                                    |
| `Vec<T>`   | `rpds::VectorSync<T>`                         |
| `HashMap`  | `rpds::HashTrieMapSync`                       |
| `BTreeMap` | `rpds::RedBlackTreeMapSync`                   |
| `Rc`       | never; the model crosses tokio worker threads |

Always use the `Sync` variants of `rpds` types.

Anything stateful or impure is a _service_. That includes a `Session`, a `Backend`, a
symbol index and a file handle. A service lives in `Deps` and is never stored in the
model.

These do not need to be stored values, so `std` collections are fine for them:

- local variables inside a function
- transient errors
- command payloads

**The one named exception** is the per-event row array in `EventLog`. It is a flat `Vec`
of POD rows sealed behind an `Arc`, and its module docs explain why. Do not widen this
exception.

`crates/flambe-core/tests/value_semantics.rs` asserts that cloning a `Capture`
allocates nothing at all. If a field you add breaks that test, fix the field, not the
test.

## The reducer runs at UI rate, never at event rate

Instrumentation events arrive at millions per second. A pure reducer over persistent
structures cannot keep up with that, so events build up inside `flambe-acquisition`. A
capture enters the model as one `Arc<Capture>` value, at UI rate.

If you find yourself writing an action that carries a single event, the design has gone
wrong. Say so instead of implementing it.

uniflow dedupes what a `Reader` watches using `PartialEq`, so everything a `Reader`
watches must be cheap to compare. Never derive `PartialEq` on a type that holds event
arrays.

## Where the rest lives

- Acquisition-side rules (one timeline, the `Backend` trait, the hot path): the
  `flambe-acquisition` skill.
- How UI is built and tested (`flambe-tui` components, props, local actions): the
  `flambe-ui-components` skill.
- How to prove a change works: the `flambe-verification` skill.
- The design itself: docs/design.md, and `docs/m3-app.md` for the app's current state.

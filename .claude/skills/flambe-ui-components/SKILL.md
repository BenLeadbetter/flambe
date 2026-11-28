---
name: flambe-ui-components
description: Flambé's UI component policy. Use this whenever you write, change, review or test anything in flambe-tui (a view, widget, panel, pane, key binding, the shell's layout or key routing, the remote-control screen), and whenever you add a new piece of UI such as the symbol browser, flame graph or call-stack tab. Also use it for questions like "where does this UI state live?", "how does a key reach the store?" or "how do I test this view?", even if the user never says "component".
---

# Flambé UI components

The full policy is `crates/flambe-tui/README.md`. Read it before writing a component.
The rules that matter most:

## Every piece of UI is a `Component`

The trait is `flambe_tui::Component` (`crates/flambe-tui/src/component.rs`). A component
is a marker type with four associated pieces:

- **`Props`**: what it draws. A stored value, following the `flambe-architecture` skill:
  `Arc<str>` not `String`, `rpds::VectorSync` not `Vec`, cheap `PartialEq`.
- **Mounted on a `Reader<Props>`**: `Mounted::new(props, context)`. The component does
  not know where its props come from.
- **`Action`**: its own enum of what it can ask for, plus
  `impl From<Action> for Intent`. Never map straight to `flambe_app::Action`: going
  through `Intent` is what stops a UI forging a result.
- **`View`**: layout remembered from the last draw. Never model state.

`on_key` and `render` are pure functions of the props and the view.

## Rules

- **No component touches a store, `Session`, `Backend` or `Deps`.** If it needs data,
  the data goes in the model and the component selects it.
- **Actions name their target.** Resolve the selected row against the props in `on_key`,
  then dispatch `Instrument { address }`, not "toggle the selected row".
- **Props are a tree of values.** `select.rs` is the only UI code that sees the
  model: `select::shell` builds the root's props, and a composite (`Shell`, `Tab`)
  mounts each child on a zoom of its own (`props.zoom(uniflow::field!(Props, child))`),
  holding each child's props in an `Arc` and mounting it with `Mounted::shared`.
  A selector zooms into each part of the model it shows (`part!(phase)`), narrows it to
  what is read of it, and composes with `uniflow::with`, so props are rebuilt only when
  what they show changes. Never `model.map(..)` of the whole model: that reruns on
  every change, about 30 times a second while recording. Test that a change a
  component shows reaches its props and one it does not show does not
  (`support::props_changes`).
- **A long list is an index in the props, and rows only at the draw.** Never build a
  row per item of a list that grows with the target (functions, calls). Hold shared
  values that index it, as the browser's `Rows` does, and build the rows on screen in
  `render`. Anything that walks the whole list (a filter's scan) is an effect, not a
  selector or the reducer.
- **A costly draw is cached under a cheap overlay.** Set `Component::CACHED` and a
  `key` (the props the base reads); `Mounted` replays `render`'s cells until the key or
  area changes, and draws `overlay` every time. Put the selection and other cheap,
  fast-changing marks in `overlay`. Test drawing through `draw_props`.
- **Composites compose and route keys, nothing more.** A component that takes free
  text goes first in the key order while it is editing.
- **One drawing path.** `shell::draw` (remote control's `screen`) draws the same props
  through the same `render` functions as the mounted UI. Never special-case one of
  them.

## Testing

Each component gets `crates/flambe-tui/tests/<component>.rs`, covering:

- its selector in `select`, including what it must not react to;
- every key in `on_key`, including the ones it must ignore;
- `render` into `TestBackend`, asserting text, colour and modifiers;
- the `Action`-to-`Intent` mapping;
- **mounted**, on `tests/support/harness.rs`'s `Harness<C>` (mounted on a selector): a key after a draw (a key
  that reads the `View`, such as a zoom), the model changing underneath, and what
  arrives at the context, asserted as the store's `Action`s.

Pure tests from props come first; the harness covers what only a mounted component
shows. `tests/shell.rs` holds the layout and key routing, on the same recording
context (`harness::Sent`).

**E2E tests assert on the model, not the screen.** The UI is covered exhaustively at the
component boundary, which is the justification. Don't add new `screen` assertions to
`crates/flambe/tests/`. The `flambe-verification` skill covers the rest of how to prove
a change.

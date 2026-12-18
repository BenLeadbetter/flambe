# Contributing to flambe-tui

How to add a UI component, test it and benchmark it. Why the rules are what they are
is in the [README](README.md); the repository-wide Rust guidelines are in the root
[CONTRIBUTING.md](../../CONTRIBUTING.md).

A component's whole boundary is **props in, requests out**. It is mounted on a
`uniflow::Reader` of its props, and it sends [`Request`](src/intent.rs)s (an application
`flambe_core::Intent`, or one of the TUI's own [`Intent`](src/intent.rs)s) into the
context it is given. It never sees the model, the reducer, the store, a session or a
backend: the binary selects the props from the store's state
(`crates/flambe/src/select.rs`) and maps the requests onto the store's actions. The
crate depends on `flambe-core` and on nothing else of ours, tests and benchmarks
included.

## Writing a component

A component is a marker type implementing [`Component`](src/component.rs), in a module
of its own under `src/`:

1. **`Props`**: what it draws, as a stored value. Plain data, `Arc` or `rpds`, never
   `Vec` or `String`, with a cheap `PartialEq`: props are compared on every change. A
   list that grows with the target (functions, calls) is an index, as the browser's
   `Rows` is, and rows are built only at the draw, for what is on screen.
2. **`Action`**: its own enum of what it can ask for, and
   `impl From<Action> for Request`. An action names its target: resolve the
   selected row against the props in `on_key` and send `Instrument { address }`, never
   "toggle the selected row". A component that asks for nothing uses `NoAction`.
3. **`View`**: layout the last draw learned that a key needs (how many rows fit, how
   many columns the lanes took). Never model state. `()` if it needs none. State that
   outlives a draw and only the TUI cares about (which pane has the keys, text being
   typed) goes in the TUI's [`Model`](src/model.rs), changed by a TUI `Intent` in
   [`store`](src/store.rs), and reaches the component as props like any other.
4. **`on_key`** (and **`on_paste`** if it takes text): the action a key means, a pure
   function of the props and the view.
5. **`render`**: draws the props into an area. Pure apart from the frame; it may write
   layout into the view.
6. **`CACHED`, `key`, `overlay`**, if its base is costly: `Mounted` replays the base's
   cells while the key (the part of the props `render` reads) and the area are
   unchanged, and draws the overlay every time. Put what changes often and costs little,
   such as a selection, in the overlay. Only for a `render` that is a pure function of
   the key and the area and draws nothing outside it.

### Composites

A composite (`Shell`, `Tab`) is a struct, not a `Component`. It is built from a reader of
its props and a `Context<Request>`, and only composes:

- its props hold each child's props in an `Arc` (unless they are as small as one), and
  it mounts each child with `Mounted::shared(props.zoom(field), context)`;
- it offers each key and paste to its children in turn, a child that takes free text
  first while it is editing;
- it lays its children out and draws them, and has a `draw(frame, &Props, area)` free
  function that draws the same props from scratch, which remote control's `screen` uses.

### Wiring it in

1. Add its props to its parent's (`shell::Props`, `tab::Props`, …), behind an `Arc`.
2. Mount it in its parent on a zoom of the parent's props. Give it an area, and decide
   where it comes in the key order.
3. Add its selector to the binary's `crates/flambe/src/select.rs`: zoom the `Parts` it
   reads, narrow each to what it shows of it (`.map(|t| t.is_some())`), and compose with
   `uniflow::with`. Never `state.map(..)` of the whole state.
4. Test the selector there, beside the others: a change to a part it shows reaches its
   props, and one it does not show does not (`changes`). This is where what is
   selected is tested; the component's own tests never see the store.

## Testing a component

Each component has `tests/<component>.rs`. The component is tested entirely at its
boundary: give it props, check the requests it sends and what it draws.

### Pure, from props

Most tests need no mounting at all:

- **`on_key`**: every key it takes, every key it must ignore (including while another
  pane has the focus), and every props-dependent case.
- **`render`**: drawn into ratatui's `TestBackend` with `draw_props` (both layers), and
  asserted on text, colour and modifiers (`support::buffer`, `row`, `text`).
- **`From<Action> for Request`**: each action to the request it becomes.

### Mounted, on the `Harness`

[`Harness<C>`](tests/support/harness.rs) mounts the component exactly as its parent
does: on a reader of props held in a `uniflow::State`, with a context that records the
requests it sends. Use it for what only a mounted component shows: a key that reads the
layout of the last draw, the props changing underneath it, and the requests a key sends.

```rust
let ui = Harness::<LaunchPanel>::new(props(LaunchField::Program, None));
ui.draw(60, 9);
assert!(ui.press(KeyCode::Char('j')));
assert_eq!(ui.sent(), [Request::Tui(tui::Intent::SelectLaunchField { field: LaunchField::Args })]);
ui.set(props(LaunchField::Args, None)); // the props that request leads to
assert!(ui.press(KeyCode::Enter));
assert_eq!(ui.sent(), [Request::Tui(tui::Intent::EditLaunch { field: LaunchField::Args })]);
```

Assert on **requests**, never on the store's actions or on a model: there is neither on
this side of the boundary.

### Fixtures

Props can be written out by hand, and for small components should be. Realistic ones (a
capture, a call stack, a filter's answer) are easier to take from a fixture state:

- `support::recorded` and `recorded_with` build a `tui::State` over a capture of a
  script, written by `flambe_core::testing` as a session over the scripted backend
  would record it (`flambe-acquisition`'s `tests/fixtures.rs` holds the two to each
  other). `support::apply` runs requests through the TUI's real reducer, wrapped
  around [`support::app`](tests/support/app.rs): a stand-in for the application's
  reducer that does what `flambe-app` does with the few intents tests follow
  (selecting a call or a frame, the viewport, the filter, instrumenting). Anything else
  it leaves alone. The binary's `src/composed.rs` checks it against the real reducer for
  every intent it handles, so a change to `flambe-app` that it no longer matches fails
  there;
- `support::props::<component>(&state)` takes a component's props from one. These are
  fixtures, plain copies of the state's parts, and not the binary's selectors.

A test that walks a component through several steps, each depending on the last, can
follow its requests to the next props: `support::follow(&ui, &mut state, props)` runs the
requests sent through those reducers and sets the props of the result, and
`support::Driven<C>` is a `Harness` that keeps its state and does so on `settle()`. If a
step needs an intent `support::app` does not handle, write the next props by hand, or add
the intent there as `flambe-app` does it: never depend on `flambe-app`.

The TUI's own reducer is tested in `tests/store.rs`, against a fake application.

Composites are tested the same way, in `tests/shell.rs` and `tests/tab.rs`, on a
`uniflow::State` of their props and the recording context `support::harness::Sent`.

## Benchmarking a component

Every component has a case in [`benches/components.rs`](benches/components.rs), and a
new one needs one too. A case is what the app pays per change: the props change under
the mounted component, and it is drawn.

```rust
change::<Inspector>(
    c,
    "inspector/select a call",
    INSPECTOR,                    // the area it gets in the shell's layout
    props::inspector(&first),     // two props a user sees one after the other
    props::inspector(&second),
);
```

- Flip between two props a user would see one after the other, with data of a realistic
  size (the browser's case lists 100,000 functions).
- Draw in the area the component gets in the shell's layout, not the whole terminal:
  the terminal's own cost (`terminal/draw nothing`, about 45 µs at 160×45) would swamp
  a small component's.
- A cached component gets two cases: a change outside its key (the overlay alone
  redrawn) and one inside it (the base redrawn).
- A composite's case mounts it as the app does and draws it whole.

Run them with `just bench-tui` (all) or `just bench-tui -- <name>` (one). To see what a
change costs, save a baseline before it and compare after:

```sh
just bench-tui -- --save-baseline before
# make the change
just bench-tui -- --baseline before
```

## Before you finish

- [ ] The component's `tests/<component>.rs`: `on_key`, `render`, the requests, and a
      mounted case on the `Harness`.
- [ ] Its selector in `crates/flambe/src/select.rs`, with what it reacts to and what
      it must not.
- [ ] A case in `benches/components.rs`, two if it is cached.
- [ ] Mounted in its parent, in the key order, and drawn by the parent's `draw` too.
- [ ] `just test` and `cargo clippy --workspace --all-targets --all-features` pass.

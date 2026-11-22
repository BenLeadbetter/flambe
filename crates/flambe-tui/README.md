# flambe-tui

Flambé's terminal frontend: ratatui components over the `flambe-app` model.

## The component policy

Every piece of the UI is a **component**: a type implementing
[`Component`](src/component.rs). A component meets the application at exactly two
points, both uniflow types:

```text
   store                                          component
  ┌──────────────┐   Reader<Model>.map(props)   ┌─────────────────────────┐
  │ Model        │ ───────────────────────────▶ │ Props   (a stored value)│
  │              │                              │   on_key(props, key)    │
  │ Action ◀─────┼── Intent ◀── Context.map ◀── │   render(props, frame)  │
  └──────────────┘                              │ Action  (its own enum)  │
                                                └─────────────────────────┘
```

- **Data goes down as props.** A component declares a `Props` type and a pure
  `props(&Model) -> Props` selector. `Mounted` zooms the model's `Reader` into a
  `Reader<Props>` with uniflow's `Reader::map`. A component never sees the whole
  model, a store, a session or a backend.
- **Props are stored values.** They follow the `flambe-architecture` skill's rules:
  plain data, `Arc`, or `rpds` (`VectorSync`, `HashTrieMapSync`), never `Vec` or
  `String`. That keeps them cheap to clone and cheap to compare. A list of rows is an
  `rpds::VectorSync`, so it scales to tens of thousands of rows.
- **A list too long for that is an index, not rows.** A large target has hundreds of
  thousands of functions, and building a row for each on a change takes seconds. The
  symbol browser's props hold `Rows`: the function list, which of it a filter shows,
  and the instrumented set, all shared values. `render` builds only the rows that fit
  on screen, and finding the selected row is a binary search.
- **Actions go up as the component's own enum.** Each component declares an `Action`
  enum of what it can ask for, and `impl From<ItsAction> for Intent`. `Mounted` maps a
  component action through `Intent` onto the store's `Action` with uniflow's
  `Context::map`. Going through `Intent` means a component can ask for nothing a remote
  client cannot, and can never forge a result such as `Attached`. A component that asks
  for nothing uses `NoAction`.
- **Actions are explicit.** A component resolves a key against its props before it
  dispatches, so its action names its target, such as "instrument the function at
  `0x1000`" rather than "instrument the selected row". Actions then replay exactly and
  can be driven over remote control.
- **Behaviour is pure.** `on_key(&Props, &View, KeyEvent) -> Option<Action>` and
  `render(&Props, &mut View, &mut Frame, Rect)` are functions of the props.
- **`View` is layout only.** It holds what the last draw learned that a key needs, such
  as how many columns the lanes were drawn across. It is never model state.

**Expensive props zoom in two stages.** uniflow recomputes a derived reader on every
model change, and stops propagating when the result is `==` to the last one. While
recording, the model changes at about 30 Hz. A component whose props are costly to
build overrides `Component::zoom`:

- the first `map` selects its inputs, which compare cheaply (an `Arc` pointer or an
  `rpds` root);
- the second `map` builds the props from them, and reruns only when an input changed.

**A costly draw is cached, under a cheap overlay.** A draw has two layers: `render`
draws the base and `overlay` draws over it. A component whose base is costly sets
`Component::CACHED` and a `key`, the part of its props the base reads. `Mounted` then
replays the base's cells while the key and the area are unchanged, and draws the
overlay every time. So what changes often and costs little, such as the timeline's
selected call, goes in the overlay. Opt in only when `render` is a pure function of the key
and the area and draws nothing outside it: the browser can't, because its spinner
advances inside `render`, and has no need to, because its draw is only the rows on
screen. Tests call `draw_props`, which draws both layers.

**The `Shell` only composes.** It lays out the components and offers each key to them
in turn. It has no behaviour of its own. Remote control's `screen` draws through the
same `props` and `render` functions (`shell::draw`), so a remote client sees exactly
what the terminal shows.

## Testing

A component is tested completely at its own boundary, with no store, no backend and no
process. Each component has a file in `tests/` covering:

1. **`props`**, against models built by the real reducer (see `tests/support`).
2. **`on_key`**, for every key it takes, every key it must ignore, and every
   props-dependent case.
3. **`render`**, into ratatui's `TestBackend`, asserting on text, colour and modifiers.
4. **`From<Action> for Intent`**, mapping each action to the intent it becomes.
5. **Mounted**, on [`Harness`](tests/support/harness.rs): the component as the shell
   mounts it, reading a `uniflow::State<Model>` the test changes underneath it and
   dispatching into a context that records what it is sent. This covers what the pure
   tests cannot: a key that reads the layout of the last draw (a zoom works out where
   to go from what was drawn), the reader updating with no key pressed, and the exact
   store `Action` a key ends as, after the mapping through `Intent`.

uniflow's `Context` is made only by a store, so the recording context (`Sent`) is a
store that reduces nothing and writes each action down. `tests/shell.rs` uses it too,
for the layout and the key routing.

**This is why E2E tests do not test the UI.** The tests in `crates/flambe/tests/` drive
the real binary over its socket and assert on the **model**. The UI is covered here,
exhaustively, across the props and action boundary. Some older E2E tests still read the
`screen` as a smoke check. Don't add new ones.

## Adding a component

1. Add a module with a marker type, `Props`, an `Action` enum (or `NoAction`) and a
   `View` (or `()`), and implement `Component`.
2. Add a `tests/<component>.rs` covering the four points above.
3. Mount it in the `Shell`, give it an area, and decide where it comes in the key order.
   A component that takes free text, such as a filter being edited, goes first.

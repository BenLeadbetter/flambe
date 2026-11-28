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

- **Data goes down as props.** A component declares a `Props` type and is mounted
  on a `Reader<Props>` (`Mounted::new(props, context)`). It does not know where its
  props come from, and never sees the model, a store, a session or a backend.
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

**Props are a tree of values.** `select` maps the model to the root's props
(`select::shell`), and a composite mounts each child on a zoom of its own:
`Model → shell::Props → tab::Props → (launch::Props, browser::Props,
callstack::Props)`. `select` is the only code in the UI that sees the model. Each
selector zooms into the parts of the model it shows with a lens
(`part!(phase)`, `uniflow::field!` through the model's `Arc`), narrows a part to what
it reads of it (`.map(|t| t.is_some())`), and composes the props with `uniflow::with`.
uniflow rebuilds a derived reader only when a reader it is built from changed, and
stops when the result is `==` to the last one: while recording the model changes at
about 30 Hz, and a poll that moves the capture on never reaches the key bar's props.
Never `model.map(..)` of the whole model: that reruns on every change.
`select::read(select::browser, &model)` reads a selector's props once from a plain
model, as remote control's `screen` (`select::shell_of`) and the tests do.

A parent's props hold each child's in an `Arc` (unless they are as small as one), and
the child is mounted with `Mounted::shared` on a zoom of that `Arc`: every child's zoom
is handed a copy of its parent's props, which then costs a reference per child, and a
child's props are never copied to hand them over. `select` zooms each part of the
model once (`Parts`) and every selector reads those.

**A costly draw is cached, under a cheap overlay.** A draw has two layers: `render`
draws the base and `overlay` draws over it. A component whose base is costly sets
`Component::CACHED` and a `key`, the part of its props the base reads. `Mounted` then
replays the base's cells while the key and the area are unchanged, and draws the
overlay every time. So what changes often and costs little, such as the timeline's
selected call, goes in the overlay. Opt in only when `render` is a pure function of the key
and the area and draws nothing outside it: the browser can't, because its spinner
advances inside `render`, and has no need to, because its draw is only the rows on
screen. Tests call `draw_props`, which draws both layers.

**Composites only compose.** The `Shell` and the `Tab` are mounted on a reader of their
props, mount each child on a zoom of it, lay their children out and offer each key to
them in turn. They have no behaviour of their own. Remote control's `screen` draws the
same props through the same `render` functions (`shell::draw`, `tab::draw`), so a
remote client sees exactly what the terminal shows.

## Testing

A component is tested completely at its own boundary, with no store, no backend and no
process. Each component has a file in `tests/` covering:

1. **Its selector**, against models built by the real reducer (see `tests/support`):
   what it selects, and that a change it shows reaches its props and one it does not
   show does not (`support::props_changes`).
2. **`on_key`**, for every key it takes, every key it must ignore, and every
   props-dependent case.
3. **`render`**, into ratatui's `TestBackend`, asserting on text, colour and modifiers.
4. **`From<Action> for Intent`**, mapping each action to the intent it becomes.
5. **Mounted**, on [`Harness`](tests/support/harness.rs): the component mounted on its
   selector's props of a `uniflow::State<Model>` the test changes underneath it, and
   dispatching into a context that records what it is sent. This covers what the pure
   tests cannot: a key that reads the layout of the last draw (a zoom works out where
   to go from what was drawn), the reader updating with no key pressed, and the exact
   store `Action` a key ends as, after the mapping through `Intent`.

uniflow's `Context` is made only by a store, so the recording context (`Sent`) is a
store that reduces nothing and writes each action down. `tests/shell.rs` and
`tests/tab.rs` use it too, for the layout and the key routing of the composites.

**This is why E2E tests do not test the UI.** The tests in `crates/flambe/tests/` drive
the real binary over its socket and assert on the **model**. The UI is covered here,
exhaustively, across the props and action boundary. Some older E2E tests still read the
`screen` as a smoke check. Don't add new ones.

## Adding a component

1. Add a module with a marker type, `Props`, an `Action` enum (or `NoAction`) and a
   `View` (or `()`), and implement `Component`.
2. Add a `tests/<component>.rs` covering the four points above.
3. Add its selector to `select`, its props to its parent's, and mount it in its
   parent (the `Shell` or a composite such as the `Tab`) on a zoom of the parent's
   props. Give it an area, and decide where it comes in the key order. A component
   that takes free text, such as a filter being edited, goes first.

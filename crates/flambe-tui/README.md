# flambe-tui

Flambé's terminal frontend: ratatui components, each mounted on a reader of its props.

This file is the policy and why. How to add a component, test it and benchmark it is in
[CONTRIBUTING.md](CONTRIBUTING.md).

## The component policy

Every piece of the UI is a **component**: a type implementing
[`Component`](src/component.rs). A component meets the rest of the program at exactly
two points, both uniflow types:

```text
   its parent (or the binary)                       component
  ┌────────────────────────┐   Reader<Props>     ┌─────────────────────────┐
  │ props, as a value      │ ──────────────────▶ │ Props   (a stored value)│
  │                        │                     │   on_key(props, key)    │
  │ Request ◀──────────────┼── Context.map ◀──── │   render(props, frame)  │
  └────────────────────────┘                     │ Action  (its own enum)  │
                                                 └─────────────────────────┘
```

No component sees the model, the reducer or the store. The binary maps the store's state
to the root's props (`crates/flambe/src/select.rs`) and the requests onto the store's
actions; `flambe-app` knows nothing of any UI.

**The crate depends on `flambe-core` alone,** for the values its props hold and the
intents it sends: never on `flambe-app` or `flambe-acquisition`, its tests and
benchmarks included.

## The TUI's own state

What only a terminal UI cares about is the TUI's, not the application's: which pane has
the keys, the tab shown, whether the filter is being typed, and the launch panel's field
and draft. It lives in this crate's [`Model`](src/model.rs), changed by its own
[`Intent`](src/intent.rs)s, so a GUI over the same application would not inherit it.

[`store::wrap`](src/store.rs) is the reducer for them. It wraps the application's
reducer, whatever that is, with `uniflow::StoreBuilder::wrap`, so the store holds a
[`State`](src/store.rs): the application's model and the TUI's, flattened side by side
when serialised. An application action passes through, effects and all; a TUI intent
changes only the TUI's model. The one crossing is finishing a launch-panel edit: the
draft goes to the application as the intent `SetLaunchField`, and stays to be put right
if the application refused it. A component sends a [`Request`](src/intent.rs): an
application intent or one of the TUI's, which is also what remote control takes.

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
  enum of what it can ask for, and `impl From<ItsAction> for Request`. `Mounted` maps a
  component action onto a `Request` with uniflow's `Context::map`. A request is all a
  component can send, so it can ask for nothing a remote client cannot, and can never
  forge a result such as `Attached`. A component that asks for nothing uses `NoAction`.
- **Actions are explicit.** A component resolves a key against its props before it
  dispatches, so its action names its target, such as "instrument the function at
  `0x1000`" rather than "instrument the selected row". Actions then replay exactly and
  can be driven over remote control.
- **Behaviour is pure.** `on_key(&Props, &View, KeyEvent) -> Option<Action>` and
  `render(&Props, &mut View, &mut Frame, Rect)` are functions of the props.
- **`View` is layout only.** It holds what the last draw learned that a key needs, such
  as how many columns the lanes were drawn across. It is never model state.

**Props are a tree of values.** The binary's `select::shell` maps the store's state to
the root's props, and a composite mounts each child on a zoom of its own:
`State → shell::Props → tab::Props → (launch::Props, browser::Props,
callstack::Props)`. A selector zooms into each part of the state it shows with a lens,
narrows it to what it reads of it, and composes the props with `uniflow::with`. uniflow
rebuilds a derived reader only when a reader it is built from changed, and stops when
the result is `==` to the last one: while recording the model changes at about 30 Hz,
and a poll that moves the capture on never reaches the key bar's props.

A parent's props hold each child's in an `Arc` (unless they are as small as one), and
the child is mounted with `Mounted::shared` on a zoom of that `Arc`: every child's zoom
is handed a copy of its parent's props, which then costs a reference per child, and a
child's props are never copied to hand them over.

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

A component is tested completely at its own boundary: it is given props and its
requests are checked, with no store, no backend and no process. Fixture captures come
from `flambe_core::testing`, which writes them with the `Recorder` as a session would
(`flambe-acquisition`'s `tests/fixtures.rs` holds the two to each other). The how is in
[CONTRIBUTING.md](CONTRIBUTING.md#testing-a-component).

**This is why E2E tests do not test the UI.** The tests in `crates/flambe/tests/` drive
the real binary over its socket and assert on the **state**. The UI is covered here,
exhaustively, across the props and intent boundary, and what each selector selects is
tested beside it in the binary. Some older E2E tests still read the `screen` as a smoke
check. Don't add new ones.

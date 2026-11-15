//! `Mounted`'s two layers: a cached component's base is drawn again only when
//! its key or its area changes, and its overlay every time.

mod support;

use std::cell::Cell;

use crossterm::event::KeyEvent;
use flambe_app::{Action, Model, Pane, Phase};
use flambe_aquisition::testing::Scripted;
use flambe_aquisition::{CallRef, RunState, ThreadId};
use flambe_tui::component::{NoAction, render_model};
use flambe_tui::timeline::Timeline;
use flambe_tui::{Component, Mounted};
use ratatui::Frame;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use uniflow::Write;

use support::{apply, recorded_with, row};

thread_local! {
    static RENDERS: Cell<usize> = const { Cell::new(0) };
    static OVERLAYS: Cell<usize> = const { Cell::new(0) };
}

fn counts() -> (usize, usize) {
    (RENDERS.get(), OVERLAYS.get())
}

/// Draws the phase as its base and the selected call as its overlay, counting
/// both.
struct Counted<const CACHED: bool>;

impl<const CACHED: bool> Component for Counted<CACHED> {
    type Props = (Phase, Option<usize>);
    type Action = NoAction;
    type View = ();
    type Key = Phase;
    const CACHED: bool = CACHED;

    fn props(model: &Model) -> Self::Props {
        (model.phase, model.selected.map(|c| c.index))
    }

    fn key(props: &Self::Props) -> Phase {
        props.0
    }

    fn on_key(_: &Self::Props, _: &(), _: KeyEvent) -> Option<NoAction> {
        None
    }

    fn render(props: &Self::Props, _: &mut (), frame: &mut Frame, area: Rect) {
        RENDERS.set(RENDERS.get() + 1);
        frame
            .buffer_mut()
            .set_string(area.x, area.y, format!("{:?}", props.0), Style::default());
    }

    fn overlay(props: &Self::Props, _: &(), frame: &mut Frame, area: Rect) {
        OVERLAYS.set(OVERLAYS.get() + 1);
        frame.buffer_mut().set_string(
            area.x,
            area.y + 1,
            format!("{:?}", props.1),
            Style::default(),
        );
    }
}

fn mount<C: Component>() -> (uniflow::State<Model>, Mounted<C>) {
    // NOTE: the executor is process-global; see `tests/shell.rs`.
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let _ = uniflow::manual_spawner::init();
    });
    let state = uniflow::State::new(Model::default());
    let sent = uniflow::Store::new((), |(), _: Action| ());
    let mounted = Mounted::new(&state.reader(), &sent.context());
    (state, mounted)
}

fn draw<C: Component>(
    terminal: &mut Terminal<TestBackend>,
    mounted: &Mounted<C>,
    area: Rect,
) -> Buffer {
    terminal.draw(|f| mounted.draw(f, area)).unwrap();
    terminal.backend().buffer().clone()
}

fn terminal() -> Terminal<TestBackend> {
    Terminal::new(TestBackend::new(40, 4)).unwrap()
}

const AREA: Rect = Rect::new(0, 0, 40, 4);

#[test]
fn a_cached_base_is_drawn_again_only_when_its_key_or_area_changes() {
    let (state, mounted) = mount::<Counted<true>>();
    let mut terminal = terminal();
    let (renders, overlays) = counts();
    let at = |n: (usize, usize)| (n.0 - renders, n.1 - overlays);

    let first = draw(&mut terminal, &mounted, AREA);
    let again = draw(&mut terminal, &mounted, AREA);
    assert_eq!(
        at(counts()),
        (1, 2),
        "the base once, the overlay every draw"
    );
    assert_eq!(first, again, "the replayed base is what was drawn");

    // A change outside the key: the overlay shows it over the kept base.
    state.set(Model {
        selected: Some(fifth()),
        ..Model::default()
    });
    let moved = draw(&mut terminal, &mounted, AREA);
    assert_eq!(at(counts()), (1, 3));
    assert!(row(&moved, 0).starts_with("Detached"), "{moved:?}");
    assert!(row(&moved, 1).starts_with("Some(5)"), "{moved:?}");

    // A change to a part of the model it does not show at all.
    state.set(Model {
        selected: Some(fifth()),
        notice: Some(flambe_app::Notice::error("elsewhere")),
        ..Model::default()
    });
    draw(&mut terminal, &mounted, AREA);
    assert_eq!(at(counts()).0, 1);

    // The key changes.
    state.set(Model {
        phase: Phase::Idle,
        selected: Some(fifth()),
        ..Model::default()
    });
    let idle = draw(&mut terminal, &mounted, AREA);
    assert_eq!(at(counts()).0, 2);
    assert!(row(&idle, 0).starts_with("Idle"), "{idle:?}");

    // The area changes.
    draw(&mut terminal, &mounted, Rect::new(0, 0, 30, 4));
    assert_eq!(at(counts()).0, 3);
}

#[test]
fn an_uncached_base_is_drawn_every_time() {
    let (_state, mounted) = mount::<Counted<false>>();
    let mut terminal = terminal();
    let (renders, _) = counts();
    for _ in 0..3 {
        draw(&mut terminal, &mounted, AREA);
    }
    assert_eq!(counts().0 - renders, 3);
}

/// A call that need not exist: `Counted` shows only its index.
fn fifth() -> CallRef {
    CallRef {
        thread: ThreadId(259),
        depth: 0,
        index: 5,
    }
}

/// Frozen, with thread 259 calling 0x20 three times.
fn called() -> Model {
    let mut script = vec![Scripted::ThreadState {
        thread: 259,
        timestamp: 1_000_000_000,
        state: RunState::Running,
    }];
    for i in 0..3 {
        let at = 1_100_000_000 + i * 500_000_000;
        script.push(Scripted::Enter(0, 259, at));
        script.push(Scripted::Exit(0, 259, at + 300_000_000));
    }
    script.push(Scripted::ThreadState {
        thread: 259,
        timestamp: 2_999_000_000,
        state: RunState::Running,
    });
    recorded_with(&[0x20], script, 0, true)
}

fn select(model: &Model, index: usize) -> Model {
    let call = CallRef {
        thread: ThreadId(259),
        depth: 0,
        index,
    };
    apply(
        model.clone(),
        [Action::SelectCall {
            call: Some(call),
            viewport: None,
        }],
    )
}

#[test]
fn the_selection_and_the_focus_are_outside_the_timelines_key() {
    let model = called();
    let key = |m: &Model| Timeline::key(&Timeline::props(m));
    let selected = select(&model, 1);
    assert!(selected.selected.is_some());
    assert_eq!(key(&model), key(&selected));
    assert_eq!(
        key(&model),
        key(&apply(model.clone(), [Action::Focus(Pane::Timeline)]))
    );
}

/// The timeline's cached layer reads nothing outside its key: a call selected
/// over the kept base draws exactly what a draw from scratch does.
#[test]
fn a_call_selected_over_the_kept_timeline_draws_what_a_fresh_draw_does() {
    let (state, mounted) = mount::<Timeline>();
    let mut terminal = Terminal::new(TestBackend::new(60, 16)).unwrap();
    let area = Rect::new(0, 0, 60, 16);
    let model = apply(called(), [Action::Focus(Pane::Timeline)]);
    state.set(model.clone());
    draw(&mut terminal, &mounted, area);

    for index in 0..3 {
        let moved = select(&model, index);
        state.set(moved.clone());
        let kept = draw(&mut terminal, &mounted, area);
        let mut fresh = Terminal::new(TestBackend::new(60, 16)).unwrap();
        fresh
            .draw(|f| {
                render_model::<Timeline>(&moved, f, area);
            })
            .unwrap();
        assert_eq!(&kept, fresh.backend().buffer(), "call {index}");
        assert!(
            kept.content()
                .iter()
                .any(|c| c.modifier.contains(Modifier::REVERSED)),
            "the call is drawn selected"
        );
    }
}

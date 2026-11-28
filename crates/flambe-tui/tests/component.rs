//! `Mounted`'s two layers: a cached component's base is drawn again only when
//! its key or its area changes, and its overlay every time.

mod support;

use std::cell::Cell;

use ratatui::backend::TestBackend;
use ratatui::layout::Rect;

use flambe_acquisition as acquisition;
use flambe_app as app;
use flambe_tui as tui;

use acquisition::testing::Scripted;
use app::Model;
use tui::component::NoAction;
use tui::timeline::Timeline;
use tui::{Component, Mounted};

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
    type Props = (app::Phase, Option<usize>);
    type Action = NoAction;
    type View = ();
    type Key = app::Phase;
    const CACHED: bool = CACHED;

    fn key(props: &Self::Props) -> app::Phase {
        props.0
    }

    fn on_key(_: &Self::Props, _: &(), _: crossterm::event::KeyEvent) -> Option<NoAction> {
        None
    }

    fn render(props: &Self::Props, _: &mut (), frame: &mut ratatui::Frame, area: Rect) {
        RENDERS.set(RENDERS.get() + 1);
        frame.buffer_mut().set_string(
            area.x,
            area.y,
            format!("{:?}", props.0),
            ratatui::style::Style::default(),
        );
    }

    fn overlay(props: &Self::Props, _: &(), frame: &mut ratatui::Frame, area: Rect) {
        OVERLAYS.set(OVERLAYS.get() + 1);
        frame.buffer_mut().set_string(
            area.x,
            area.y + 1,
            format!("{:?}", props.1),
            ratatui::style::Style::default(),
        );
    }
}

/// `Counted` mounted on `props`, which the test then changes underneath it.
fn mount<C: Component>(props: C::Props) -> (uniflow::State<C::Props>, Mounted<C>) {
    let sent = support::harness::Sent::new();
    let state = uniflow::State::new(props);
    let mounted = Mounted::new(state.reader(), &sent.context());
    (state, mounted)
}

fn draw<C: Component>(
    terminal: &mut ratatui::Terminal<TestBackend>,
    mounted: &Mounted<C>,
    area: Rect,
) -> ratatui::buffer::Buffer {
    terminal.draw(|f| mounted.draw(f, area)).unwrap();
    terminal.backend().buffer().clone()
}

fn terminal() -> ratatui::Terminal<TestBackend> {
    ratatui::Terminal::new(TestBackend::new(40, 4)).unwrap()
}

const AREA: Rect = Rect::new(0, 0, 40, 4);

#[test]
fn a_cached_base_is_drawn_again_only_when_its_key_or_area_changes() {
    use uniflow::Write;

    let (state, mounted) = mount::<Counted<true>>((app::Phase::Detached, None));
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
    state.set((app::Phase::Detached, Some(5)));
    let moved = draw(&mut terminal, &mounted, AREA);
    assert_eq!(at(counts()), (1, 3));
    assert!(row(&moved, 0).starts_with("Detached"), "{moved:?}");
    assert!(row(&moved, 1).starts_with("Some(5)"), "{moved:?}");

    // The key changes.
    state.set((app::Phase::Idle, Some(5)));
    let idle = draw(&mut terminal, &mounted, AREA);
    assert_eq!(at(counts()).0, 2);
    assert!(row(&idle, 0).starts_with("Idle"), "{idle:?}");

    // The area changes.
    draw(&mut terminal, &mounted, Rect::new(0, 0, 30, 4));
    assert_eq!(at(counts()).0, 3);
}

#[test]
fn an_uncached_base_is_drawn_every_time() {
    let (_state, mounted) = mount::<Counted<false>>((app::Phase::Detached, None));
    let mut terminal = terminal();
    let (renders, _) = counts();
    for _ in 0..3 {
        draw(&mut terminal, &mounted, AREA);
    }
    assert_eq!(counts().0 - renders, 3);
}

/// Frozen, with thread 259 calling 0x20 three times.
fn called() -> Model {
    let mut script = vec![Scripted::ThreadState {
        thread: 259,
        timestamp: 1_000_000_000,
        state: acquisition::RunState::Running,
    }];
    for i in 0..3 {
        let at = 1_100_000_000 + i * 500_000_000;
        script.push(Scripted::Enter(0, 259, at));
        script.push(Scripted::Exit(0, 259, at + 300_000_000));
    }
    script.push(Scripted::ThreadState {
        thread: 259,
        timestamp: 2_999_000_000,
        state: acquisition::RunState::Running,
    });
    recorded_with(&[0x20], script, 0, true)
}

fn select(model: &Model, index: usize) -> Model {
    let call = acquisition::CallRef {
        thread: acquisition::ThreadId(259),
        depth: 0,
        index,
    };
    apply(
        model.clone(),
        [app::Action::SelectCall {
            call: Some(call),
            viewport: None,
        }],
    )
}

#[test]
fn the_selection_and_the_focus_are_outside_the_timelines_key() {
    let model = called();
    let key = |m: &Model| Timeline::key(&support::props::timeline(m));
    let selected = select(&model, 1);
    assert!(selected.selected.is_some());
    assert_eq!(key(&model), key(&selected));
    assert_eq!(
        key(&model),
        key(&apply(
            model.clone(),
            [app::Action::Focus(app::Pane::Timeline)]
        ))
    );
}

/// The timeline's cached layer reads nothing outside its key: a call selected
/// over the kept base draws exactly what a draw from scratch does.
#[test]
fn a_call_selected_over_the_kept_timeline_draws_what_a_fresh_draw_does() {
    use uniflow::Write;

    let (state, mounted) = mount::<Timeline>(Default::default());
    let mut terminal = ratatui::Terminal::new(TestBackend::new(60, 16)).unwrap();
    let area = Rect::new(0, 0, 60, 16);
    let model = apply(called(), [app::Action::Focus(app::Pane::Timeline)]);
    state.set(support::props::timeline(&model));
    draw(&mut terminal, &mounted, area);

    for index in 0..3 {
        let moved = select(&model, index);
        state.set(support::props::timeline(&moved));
        let kept = draw(&mut terminal, &mounted, area);
        let mut fresh = ratatui::Terminal::new(TestBackend::new(60, 16)).unwrap();
        fresh
            .draw(|f| {
                tui::draw_props::<Timeline>(
                    &support::props::timeline(&moved),
                    &mut Default::default(),
                    f,
                    area,
                );
            })
            .unwrap();
        assert_eq!(&kept, fresh.backend().buffer(), "call {index}");
        assert!(
            kept.content()
                .iter()
                .any(|c| c.modifier.contains(ratatui::style::Modifier::REVERSED)),
            "the call is drawn selected"
        );
    }
}

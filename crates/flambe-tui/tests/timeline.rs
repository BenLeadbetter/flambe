//! The timeline, drawn from a plain model into ratatui's `TestBackend`: the
//! thread lanes, the flame chart and the time axis, and the selected call
//! painted through them.
//!
//! The capture is laid out so every column's contents are known by hand: ten
//! columns of ~100 ms over 0–999 ms, and the polled thread states placed
//! inside them.

mod support;

use crossterm::event::{KeyCode, KeyModifiers};
use flambe_app::{Action, Intent, Model, Pane, Phase, Probe};
use flambe_aquisition::testing::Scripted;
use flambe_aquisition::{CallRef, Capture, FuncId, ProbeId, RunState, ThreadId};
use flambe_tui::timeline::flame::{DENSE, TITLE, color_of};
use flambe_tui::timeline::{FOCUS, GUTTER, Props, Timeline, TimelineAction, View};
use flambe_tui::{Component, draw_props};
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};

use support::{apply, buffer, press, recorded, recorded_with, row, text};

const MS: u64 = 1_000_000;

fn at(thread: u32, ms: u64, state: RunState) -> Scripted {
    Scripted::ThreadState {
        thread,
        timestamp: ms * MS,
        state,
    }
}

/// Idle over a frozen capture of two threads.
///
/// Thread 259, column by column: all running, half and half, all waiting, one
/// in three running, nothing at all, then one running state in the last
/// column. Thread 515 has one uninterruptible state in column 5.
fn frozen() -> Model {
    use RunState::{Running, Uninterruptible, Waiting};
    let script = vec![
        at(259, 0, Running),
        at(259, 50, Running),
        at(259, 100, Running),
        at(259, 150, Waiting),
        at(259, 200, Waiting),
        at(259, 300, Running),
        at(259, 330, Waiting),
        at(259, 360, Waiting),
        at(515, 550, Uninterruptible),
        at(259, 999, Running),
    ];
    recorded(script, 0, true)
}

/// Draw only the timeline, 27 wide: the gutter is 17 columns, so ten columns
/// of time. Twelve rows: the lanes in 0–3 (a title, then a row per thread),
/// the flame chart in 4–8, then the axis's ruler, info line and border.
fn draw(model: &Model) -> (Buffer, View) {
    draw_at(model, 27, 12)
}

fn draw_at(model: &Model, width: u16, height: u16) -> (Buffer, View) {
    let mut view = View::default();
    let props = Timeline::props(model);
    let drawn = buffer(width, height, |f, area| {
        draw_props::<Timeline>(&props, &mut view, f, area)
    });
    (drawn, view)
}

/// The track's cells of row `y`, past the gutter.
fn cells(buffer: &Buffer, y: u16) -> Vec<&ratatui::buffer::Cell> {
    (GUTTER..GUTTER + 10).map(|x| &buffer[(x, y)]).collect()
}

const RULER: u16 = 9;
const INFO: u16 = 10;
const BORDER: u16 = 11;

#[test]
fn each_column_shows_how_much_was_on_a_core_and_what_dominated() {
    let (buffer, view) = draw(&frozen());
    assert_eq!(view.scale.map(|s| s.columns()), Some(10));
    // Row 0 is the title border.
    assert!(row(&buffer, 0).contains("Threads"), "{}", text(&buffer));
    assert_eq!(row(&buffer, 1), "tid 259          █▓░▒     █");
    assert_eq!(row(&buffer, 2), "tid 515               ░    ");

    let fg: Vec<Color> = cells(&buffer, 1).iter().map(|c| c.fg).collect();
    assert_eq!(
        &fg[..4],
        // A tie goes to running; one in three running is mostly waiting.
        [Color::Green, Color::Green, Color::Blue, Color::Blue]
    );
    assert_eq!(cells(&buffer, 2)[5].fg, Color::Red, "uninterruptible");
}

#[test]
fn the_flame_chart_sits_under_the_lanes_with_no_border_between() {
    let (buffer, _) = draw(&frozen());
    assert!(
        row(&buffer, 4).starts_with("Flame chart"),
        "{}",
        text(&buffer)
    );
    assert!(
        (0..BORDER).all(|y| !row(&buffer, y).contains('─') || y == 0),
        "only the title and the bottom are ruled:\n{}",
        text(&buffer)
    );
    assert_eq!(
        row(&buffer, BORDER),
        "─".repeat(27),
        "closed against the footer"
    );
}

#[test]
fn without_a_selection_the_axis_says_how_long_a_column_is() {
    let (buffer, _) = draw(&frozen());
    assert_eq!(row(&buffer, RULER).trim_end(), "", "nothing marked");
    assert!(
        row(&buffer, INFO).starts_with("one column is 0.100s"),
        "{}",
        text(&buffer)
    );
}

#[test]
fn with_the_focus_the_frame_is_drawn_in_the_accent_colour() {
    let (unfocused, _) = draw(&frozen());
    let (focused, _) = draw(&apply(frozen(), [Action::Focus(Pane::Timeline)]));
    for y in [0, BORDER] {
        assert!((0..27).all(|x| focused[(x, y)].fg == FOCUS), "row {y}");
        assert!((0..27).all(|x| unfocused[(x, y)].fg != FOCUS), "row {y}");
    }
    assert_ne!(
        focused[(GUTTER, 1)].fg,
        FOCUS,
        "the lanes keep their colours"
    );
}

#[test]
fn threads_that_do_not_fit_are_counted_not_dropped() {
    // Title and one lane row, which is spent saying a lane is missing rather
    // than silently showing half the threads.
    let (buffer, _) = draw_at(&frozen(), 27, 8);
    assert_eq!(
        row(&buffer, 1).trim_end(),
        "+2 more threads",
        "{}",
        text(&buffer)
    );
}

#[test]
fn without_a_capture_the_lanes_say_what_to_do() {
    let says = |phase| {
        let props = Props {
            phase,
            ..Props::default()
        };
        let mut view = View::default();
        let drawn = buffer(40, 8, |f, area| {
            draw_props::<Timeline>(&props, &mut view, f, area)
        });
        assert_eq!(view.scale, None, "no lanes, no scale");
        assert!(
            row(&drawn, 0).contains("Threads"),
            "the frame is still drawn"
        );
        row(&drawn, 1)
    };
    assert!(says(Phase::Detached).starts_with("Not attached."));
    assert!(says(Phase::Idle).starts_with("Press space to record."));
}

fn flame_text(props: Props) -> String {
    text(&buffer(60, 12, |f, area| {
        draw_props::<Timeline>(&props, &mut View::default(), f, area)
    }))
}

#[test]
fn with_nothing_instrumented_the_flame_chart_says_where_to_choose() {
    let text = flame_text(Props {
        phase: Phase::Idle,
        ..Props::default()
    });
    assert!(text.contains("Nothing instrumented"), "{text}");
    assert!(text.contains("[i] instrument"), "{text}");
}

#[test]
fn without_calls_the_flame_chart_counts_the_instrumented_set() {
    let props = Timeline::props(&recorded(vec![], 0, true));
    let text = flame_text(Props {
        instrumented: 2,
        pending: 1,
        ..props
    });
    assert!(
        text.contains("2 functions instrumented, 1 changing"),
        "{text}"
    );
    assert!(text.contains("No calls in this capture."), "{text}");

    let text = flame_text(Props {
        phase: Phase::Idle,
        instrumented: 1,
        ..Props::default()
    });
    assert!(text.contains("1 function instrumented"), "{text}");
    assert!(text.contains("Press space to record"), "{text}");
}

#[test]
fn props_count_only_probes_on_the_target_as_instrumented() {
    let model = apply(
        recorded(vec![], 0, false),
        [
            Action::Instrument(1),
            Action::Instrumented {
                address: 1,
                probe: ProbeId(0),
            },
            Action::Instrument(2),
        ],
    );
    let props = Timeline::props(&model);
    assert_eq!((props.instrumented, props.pending), (1, 1));
    assert!(props.attached());
    assert_eq!(model.instrumented.get(&2), Some(&Probe::Adding));
}

#[test]
fn its_actions_are_the_call_selection_intents() {
    let call = CallRef {
        thread: ThreadId(7),
        depth: 2,
        index: 3,
    };
    assert_eq!(
        Intent::from(TimelineAction::Select(call)),
        Intent::SelectCall {
            thread: 7,
            depth: 2,
            index: 3
        }
    );
    assert_eq!(
        Intent::from(TimelineAction::ClearSelection),
        Intent::ClearCall
    );
}

// ── The flame chart ──────────────────────────────────────────────────────────

/// 57 wide: the gutter, then 40 columns of 25 ms over 0–999 ms.
const WIDE: u16 = GUTTER + 40;

fn enter(probe: u32, thread: u32, ms: u64) -> Scripted {
    Scripted::Enter(probe, thread, ms * MS)
}

fn exit(probe: u32, thread: u32, ms: u64) -> Scripted {
    Scripted::Exit(probe, thread, ms * MS)
}

/// Frozen, with 0x20 and 0x40 instrumented. Thread 259 calls 0x20 from 100 to
/// 600 ms (columns 4–24), which calls 0x40 from 200 to 400 ms (8–16). Thread
/// 515 calls 0x40 three times inside column 28.
fn called() -> Model {
    use RunState::Running;
    let script = vec![
        at(259, 0, Running),
        at(515, 0, Running),
        enter(0, 259, 100),
        enter(1, 259, 200),
        exit(1, 259, 400),
        exit(0, 259, 600),
        enter(1, 515, 700),
        exit(1, 515, 701),
        enter(1, 515, 702),
        exit(1, 515, 703),
        enter(1, 515, 704),
        exit(1, 515, 705),
        at(259, 999, Running),
    ];
    recorded_with(&[0x20, 0x40], script, 0, true)
}

/// The track of row `y` as text, past the gutter.
fn track(buffer: &Buffer, y: u16) -> String {
    (GUTTER..buffer.area.width)
        .map(|x| buffer[(x, y)].symbol())
        .collect()
}

fn func_named(capture: &Capture, name: &str) -> FuncId {
    capture
        .tables()
        .functions
        .iter()
        .find(|(id, _)| capture.function_name(*id) == name)
        .map(|(id, _)| id)
        .unwrap_or_else(|| panic!("no function {name}"))
}

#[test]
fn a_band_per_thread_with_calls_labelled_as_its_lane() {
    let (buffer, _) = draw_at(&called(), WIDE, 12);
    let all = text(&buffer);
    assert!(TITLE.starts_with(row(&buffer, 4).trim_end()), "{all}");
    assert!(row(&buffer, 5).starts_with("tid 259 "), "{all}");
    assert!(
        row(&buffer, 6).starts_with(&" ".repeat(usize::from(GUTTER))),
        "depth 1 has no label:\n{all}"
    );
    assert!(row(&buffer, 7).starts_with("tid 515 "), "{all}");
}

#[test]
fn a_call_is_named_inside_its_columns_on_its_functions_colour() {
    let model = called();
    let (buffer, _) = draw_at(&model, WIDE, 12);
    let all = text(&buffer);
    let outer = track(&buffer, 5);
    assert_eq!(
        &outer[..26],
        "    [fake+0x20          ] ",
        "columns 4 to 24:\n{all}"
    );
    assert_eq!(&track(&buffer, 6)[..18], "        [fake+0x] ", "{all}");

    let capture = model.capture.as_ref().expect("capture");
    let (a, b) = (
        func_named(capture, "fake+0x20"),
        func_named(capture, "fake+0x40"),
    );
    let bg = |column: u16, y: u16| buffer[(GUTTER + column, y)].bg;
    assert!((4..=24).all(|c| bg(c, 5) == color_of(a)), "the whole call");
    assert!((8..=16).all(|c| bg(c, 6) == color_of(b)));
    assert_eq!(bg(3, 5), Color::Reset, "nothing before it");
    assert_eq!(
        bg(20, 6),
        Color::Reset,
        "blank under a call: time in code nobody instrumented"
    );
}

#[test]
fn calls_too_short_for_a_column_still_mark_it() {
    let (buffer, _) = draw_at(&called(), WIDE, 12);
    let calls = track(&buffer, 7);
    let marked: Vec<usize> = calls
        .chars()
        .enumerate()
        .filter(|(_, c)| c.to_string() == DENSE)
        .map(|(i, _)| i)
        .collect();
    assert_eq!(marked, [28], "{}", text(&buffer));
    assert!(
        buffer[(GUTTER + 28, 7)].modifier.contains(Modifier::DIM),
        "dim, so it reads as a hint and not a call"
    );
}

#[test]
fn a_call_the_capture_cut_is_open_at_that_end() {
    use RunState::Running;
    // Recording: 0x40 returns with no entry (it began before the capture),
    // and 0x20 is still running.
    let script = vec![
        at(259, 0, Running),
        exit(1, 259, 300),
        enter(0, 259, 500),
        at(259, 999, Running),
    ];
    let model = recorded_with(&[0x20, 0x40], script, 0, false);
    let (buffer, _) = draw_at(&model, WIDE, 12);
    let calls = track(&buffer, 5);
    let at = |column: usize| calls.chars().nth(column).expect("column");
    assert_eq!(at(0), '‹', "began before the capture:\n{}", text(&buffer));
    assert_eq!(at(12), ']');
    assert_eq!(at(20), '[');
    assert_eq!(at(39), '›', "still running");
}

#[test]
fn bands_and_depths_that_do_not_fit_are_counted_not_dropped() {
    use RunState::Running;
    // Each thread is three calls deep.
    let model = |threads: &[u32]| {
        let mut script = vec![at(259, 0, Running)];
        for &thread in threads {
            script.extend([
                enter(0, thread, 100),
                enter(1, thread, 200),
                enter(2, thread, 300),
                exit(2, thread, 400),
                exit(1, thread, 500),
                exit(0, thread, 600),
            ]);
        }
        script.push(at(259, 999, Running));
        recorded_with(&[0x20, 0x40, 0x60], script, 0, true)
    };
    let three = model(&[259, 515, 771]);

    // A title and four rows: the first band, then a row saying two are left.
    let (buffer, _) = draw_at(&three, WIDE, 12);
    let all = text(&buffer);
    assert!(row(&buffer, 5).starts_with("tid 259 "), "{all}");
    assert!(row(&buffer, 8).starts_with("+2 more threads"), "{all}");

    // A title and two rows: one row of the first band, then the count.
    let (buffer, _) = draw_at(&three, WIDE, 8);
    let all = text(&buffer);
    assert!(row(&buffer, 3).starts_with("tid 259 +2 "), "{all}");
    assert!(row(&buffer, 4).starts_with("+2 more threads"), "{all}");

    // One thread in a title and two rows: its last row says what is hidden.
    let (buffer, _) = draw_at(&model(&[259]), WIDE, 8);
    let all = text(&buffer);
    assert!(row(&buffer, 3).starts_with("tid 259 "), "{all}");
    assert!(row(&buffer, 4).starts_with("+1 deeper"), "{all}");
}

// ── The selected call ─────────────────────────────────────────────────────────

fn call(thread: u32, depth: usize, index: usize) -> CallRef {
    CallRef {
        thread: ThreadId(thread),
        depth,
        index,
    }
}

fn select(model: Model, call: CallRef) -> Model {
    apply(model, [Action::SelectCall(Some(call))])
}

#[test]
fn a_selected_call_is_reversed_on_its_row_and_its_time_shaded_in_the_lanes() {
    // 0x40 on thread 259, inside 0x20: columns 8 to 16 of row 6.
    let model = select(called(), call(259, 1, 0));
    let (buffer, _) = draw_at(&model, WIDE, 12);
    let all = text(&buffer);
    let cell = |column: u16, y: u16| &buffer[(GUTTER + column, y)];
    let reversed = |column, y| cell(column, y).modifier.contains(Modifier::REVERSED);
    assert!((8..=16).all(|c| reversed(c, 6)), "{all}");
    assert!(!reversed(7, 6) && !reversed(17, 6), "only its columns");
    assert!((0..40).all(|c| !reversed(c, 5)), "not its caller's row");
    // What is under it still shows through.
    assert_eq!(cell(8, 6).symbol(), "[");

    for y in [1, 2] {
        assert!(
            (8..=16).all(|c| cell(c, y).bg == Color::DarkGray),
            "lane {y}"
        );
        assert_eq!(cell(7, y).bg, Color::Reset, "lane {y}");
    }
    assert_eq!(
        cell(8, 5).bg,
        color_of(func_named(model.capture.as_ref().unwrap(), "fake+0x20"))
    );

    let ruler = track(&buffer, RULER);
    assert_eq!(
        ruler.trim_end(),
        format!("{}<{}>", " ".repeat(8), "-".repeat(7))
    );
    let info = row(&buffer, INFO);
    assert!(
        info.starts_with("fake+0x40 on tid 259: 0.200000s – 0.400000s (200.0 ms)"),
        "{info}"
    );
}

#[test]
fn a_selected_call_too_short_for_a_column_reverses_the_one_it_is_in() {
    let model = select(called(), call(515, 0, 1));
    let (buffer, _) = draw_at(&model, WIDE, 12);
    let reversed: Vec<u16> = (0..40)
        .filter(|&c| {
            buffer[(GUTTER + c, 7)]
                .modifier
                .contains(Modifier::REVERSED)
        })
        .collect();
    assert_eq!(reversed, [28], "{}", text(&buffer));
    assert_eq!(
        track(&buffer, RULER).trim_end(),
        format!("{}|", " ".repeat(28))
    );
}

#[test]
fn a_half_seen_call_is_said_to_run_to_the_capture_edge() {
    use RunState::Running;
    // 0x40 returns at 300 ms with no entry: it began before the capture.
    let script = vec![
        at(259, 0, Running),
        exit(1, 259, 300),
        at(259, 999, Running),
    ];
    let model = select(
        recorded_with(&[0x20, 0x40], script, 0, true),
        call(259, 0, 0),
    );
    let (buffer, _) = draw_at(&model, WIDE, 12);
    let info = row(&buffer, INFO);
    assert!(
        info.starts_with("fake+0x40 on tid 259: ≤0.000000s – 0.300000s (300.0 ms)"),
        "{info}"
    );
}

/// The keys over `model` with the focus on the timeline.
fn on(model: &Model, code: KeyCode) -> Option<TimelineAction> {
    let model = apply(model.clone(), [Action::Focus(Pane::Timeline)]);
    Timeline::on_key(
        &Timeline::props(&model),
        &View::default(),
        press(code, KeyModifiers::NONE),
    )
}

#[test]
fn hjkl_and_the_arrows_walk_the_calls_as_they_are_drawn() {
    let none = called();
    let selected = |at| Some(TimelineAction::Select(at));
    // The first press selects the first call of the first band.
    assert_eq!(on(&none, KeyCode::Char('l')), selected(call(259, 0, 0)));

    let outer = select(called(), call(259, 0, 0));
    assert_eq!(
        on(&outer, KeyCode::Char('j')),
        selected(call(259, 1, 0)),
        "its callee"
    );
    assert_eq!(on(&outer, KeyCode::Down), selected(call(259, 1, 0)));
    assert_eq!(on(&outer, KeyCode::Char('k')), None, "nothing above");
    assert_eq!(on(&outer, KeyCode::Char('h')), None, "nothing before");

    let inner = select(called(), call(259, 1, 0));
    assert_eq!(
        on(&inner, KeyCode::Char('k')),
        selected(call(259, 0, 0)),
        "its caller"
    );
    assert_eq!(on(&inner, KeyCode::Up), selected(call(259, 0, 0)));
    // It calls nothing, so down is the next band, at the call nearest in time.
    assert_eq!(on(&inner, KeyCode::Char('j')), selected(call(515, 0, 0)));

    let short = select(called(), call(515, 0, 1));
    assert_eq!(
        on(&short, KeyCode::Char('l')),
        selected(call(515, 0, 2)),
        "one call a step"
    );
    assert_eq!(on(&short, KeyCode::Right), selected(call(515, 0, 2)));
    assert_eq!(on(&short, KeyCode::Char('h')), selected(call(515, 0, 0)));
    assert_eq!(on(&short, KeyCode::Left), selected(call(515, 0, 0)));
}

#[test]
fn esc_selects_no_call_and_other_keys_are_not_taken() {
    let selected = select(called(), call(259, 0, 0));
    assert_eq!(
        on(&selected, KeyCode::Esc),
        Some(TimelineAction::ClearSelection)
    );
    assert_eq!(on(&called(), KeyCode::Esc), None, "nothing to clear");
    assert_eq!(on(&selected, KeyCode::Char(' ')), None);
    assert_eq!(on(&selected, KeyCode::Char('i')), None);
}

#[test]
fn without_the_focus_or_a_frozen_capture_no_key_is_taken() {
    let selected = select(called(), call(259, 0, 0));
    let props = Timeline::props(&selected);
    assert!(!props.focused, "the browser has the focus to begin with");
    for code in [KeyCode::Char('l'), KeyCode::Char('j'), KeyCode::Esc] {
        let key = press(code, KeyModifiers::NONE);
        assert_eq!(Timeline::on_key(&props, &View::default(), key), None);
    }

    let script = vec![enter(0, 259, 100), exit(0, 259, 200)];
    let recording = recorded_with(&[0x20], script, 0, false);
    assert_eq!(
        on(&recording, KeyCode::Char('l')),
        None,
        "not while recording"
    );
}

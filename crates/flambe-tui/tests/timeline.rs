//! The timeline, drawn from a plain model into ratatui's `TestBackend`: the
//! thread lanes, the flame chart and the time axis, and the selected call
//! painted through them.
//!
//! The capture is laid out so every column's contents are known by hand: ten
//! columns of ~100 ms over 0–999 ms, and the polled thread states placed
//! inside them.

mod support;

use crossterm::event::KeyCode;
use std::time::Duration;

use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};

use flambe_core as core;
use flambe_tui as tui;

use core::Intent;
use core::testing::Scripted;
use core::viewport::Viewport;
use core::{CallRef, RunState};
use tui::model::Pane;
use tui::timeline::empty::{LOGO, LOGO_COLOR};
use tui::timeline::flame::{DENSE, TITLE, color_of};
use tui::timeline::{FOCUS, GUTTER_MAX, GUTTER_MIN, Props, RAMP, Timeline, TimelineAction, View};
use tui::{Component, draw_props};
use tui::{Request, State};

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
/// in three running (running last), nothing at all, then one running state in
/// the last column. Thread 515 has one uninterruptible state in column 5.
fn frozen() -> State {
    use RunState::{Running, Uninterruptible, Waiting};
    let script = vec![
        at(259, 0, Running),
        at(259, 50, Running),
        at(259, 100, Running),
        at(259, 150, Waiting),
        at(259, 200, Waiting),
        at(259, 300, Waiting),
        at(259, 330, Waiting),
        at(259, 360, Running),
        at(515, 550, Uninterruptible),
        at(259, 999, Running),
    ];
    recorded(script, 0, true)
}

/// Draw only the timeline, [`WIDTH`] wide: the gutter at its widest and ten
/// columns of time. Twelve rows: the lanes in 0–3 (a title, a row per thread,
/// then the footer), the flame chart in 4–8, then the axis's ruler, info line and border.
fn draw(model: &State) -> (Buffer, View) {
    draw_at(model, WIDTH, 12)
}

/// The gutter at its widest and ten columns of time.
const WIDTH: u16 = GUTTER_MAX + 10;

/// A row as drawn: `label` in a gutter `GUTTER_MAX` wide, then `track`.
fn lane(label: &str, track: &str) -> String {
    format!("{label:<width$}{track}", width = usize::from(GUTTER_MAX))
}

fn draw_at(model: &State, width: u16, height: u16) -> (Buffer, View) {
    let mut view = View::default();
    let props = support::props::timeline(model);
    let drawn = buffer(width, height, |f, area| {
        draw_props::<Timeline>(&props, &mut view, f, area)
    });
    (drawn, view)
}

/// The track's cells of row `y`, past the gutter.
fn cells(buffer: &Buffer, y: u16) -> Vec<&ratatui::buffer::Cell> {
    (GUTTER_MAX..GUTTER_MAX + 10)
        .map(|x| &buffer[(x, y)])
        .collect()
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
    assert_eq!(row(&buffer, 1), lane("tid 259", "█▓░▒╌╌╌╌╌█"));
    assert_eq!(row(&buffer, 2), lane("tid 515", "     ░    "));

    let fg: Vec<Color> = cells(&buffer, 1).iter().map(|c| c.fg).collect();
    assert_eq!(
        &fg[..4],
        // A tie goes to running; one in three running is mostly waiting.
        [Color::Green, Color::Green, Color::Blue, Color::Blue]
    );
    assert_eq!(cells(&buffer, 2)[5].fg, Color::Red, "uninterruptible");
}

#[test]
fn a_column_between_polls_holds_the_last_polled_state_dimmed() {
    let (buffer, _) = draw(&frozen());
    let polled = cells(&buffer, 1);
    for (column, cell) in polled.iter().enumerate() {
        let held = (4..9).contains(&column);
        assert_eq!(
            cell.modifier.contains(Modifier::DIM),
            held,
            "column {column} is dim only where held"
        );
    }
    assert_eq!(polled[3].fg, Color::Blue, "mostly waiting");
    for cell in &polled[4..9] {
        assert_eq!(cell.fg, Color::Green, "but running was polled last");
    }
    // Thread 515 was polled once: nothing before or after it to hold.
    assert_eq!(row(&buffer, 2), lane("tid 515", "     ░    "));
}

#[test]
fn zoomed_in_between_polls_a_lane_holds_the_state_polled_before_the_view() {
    // About 540–570 ms, a millisecond a column: thread 259 was last polled at
    // 360 ms, running, and next at 999 ms; thread 515 only at 550 ms.
    let model = apply(frozen(), [support::viewport(at_ms(560, 1))]);
    let (buffer, view) = draw(&model);
    let scale = view.scale.expect("scale");
    let (from, to) = scale.range();
    assert!(from > 360 * MS, "after 259's poll at 360 ms: {from}");
    assert!(from < 550 * MS, "before 515's poll at 550 ms: {from}");
    assert!(to > 550 * MS, "after 515's poll at 550 ms: {to}");
    assert!(to < 999 * MS, "before 259's poll at 999 ms: {to}");
    let track = view.track;
    let buffer = &buffer;
    let cells = |y| (track.left()..track.right()).map(move |x| &buffer[(x, y)]);
    for cell in cells(1) {
        assert_eq!(cell.symbol(), "╌", "{}", text(buffer));
        assert_eq!(cell.fg, Color::Green);
        assert!(cell.modifier.contains(Modifier::DIM), "held, not polled");
    }
    let polled = usize::from(scale.column_of(550 * MS));
    let other: String = cells(2).map(|c| c.symbol()).collect();
    let expected: String = (0..track.width)
        .map(|c| if usize::from(c) == polled { '░' } else { ' ' })
        .collect();
    assert_eq!(other, expected, "nothing held either side of one poll");
}

#[test]
fn the_flame_chart_sits_under_the_lanes_with_no_border_between() {
    let (buffer, _) = draw(&frozen());
    assert!(
        row(&buffer, 4).starts_with("Flame chart"),
        "{}",
        text(&buffer)
    );
    for y in 1..BORDER {
        assert!(
            !row(&buffer, y).contains('─'),
            "only the title and the bottom are ruled, not row {y}:\n{}",
            text(&buffer)
        );
    }
    assert_eq!(
        row(&buffer, BORDER),
        format!("{}{}", "─".repeat(usize::from(GUTTER_MAX)), "━".repeat(10)),
        "closed against the footer, the whole capture in view on the scrollbar"
    );
}

#[test]
fn without_a_selection_the_axis_says_how_long_a_column_is() {
    let (buffer, _) = draw(&frozen());
    assert_eq!(row(&buffer, RULER).trim_end(), "", "nothing marked");
    assert!(
        row(&buffer, INFO).starts_with("[T] Timeline  one column is 100.0 ms"),
        "{}",
        text(&buffer)
    );
    assert!(
        !row(&buffer, INFO).contains("running"),
        "the legend is the lanes'"
    );
}

#[test]
fn the_lanes_end_in_a_footer_with_their_legend_on_the_right() {
    const LEGEND: &str = "█ running  ░ waiting  ░ blocked  ▓ mixed  ╌ held";
    let (buffer, view) = draw_at(&frozen(), WIDE, 12);
    // Rows 1 and 2 are the lanes, row 3 the footer.
    assert_eq!(view.lanes.map(|l| (l.y, l.height)), Some((1, 2)));
    let footer = row(&buffer, 3);
    assert!(footer.ends_with(LEGEND), "{}", text(&buffer));
    assert_eq!(footer.trim_start(), LEGEND, "nothing else in the footer");

    let at = |glyph: usize| {
        let x = WIDE - LEGEND.chars().count() as u16 + glyph as u16;
        &buffer[(x, 3)]
    };
    for (glyph, color) in [
        (0, Color::Green),
        (11, Color::Blue),
        (22, Color::Red),
        (33, Color::Green),
        (42, Color::Green),
    ] {
        assert_eq!(at(glyph).fg, color, "glyph {}", at(glyph).symbol());
    }
    assert!(at(42).modifier.contains(Modifier::DIM), "held is dim");
    assert!(!at(33).modifier.contains(Modifier::DIM), "polled is not");
    assert!(at(2).modifier.contains(Modifier::DIM), "names are dim");
}

#[test]
fn without_lanes_there_is_no_legend() {
    let mut view = View::default();
    let drawn = buffer(WIDE, 12, |f, area| {
        draw_props::<Timeline>(&Props::default(), &mut view, f, area)
    });
    assert!(!text(&drawn).contains("running"), "{}", text(&drawn));
}

#[test]
fn with_the_focus_the_frame_is_drawn_in_the_accent_colour() {
    let (unfocused, _) = draw(&frozen());
    let (focused, _) = draw(&apply(frozen(), [support::focus(Pane::Timeline)]));
    for y in [0, BORDER] {
        for x in 0..WIDTH {
            assert_eq!(focused[(x, y)].fg, FOCUS, "({x}, {y})");
            assert_ne!(unfocused[(x, y)].fg, FOCUS, "({x}, {y})");
        }
    }
    assert_ne!(
        focused[(GUTTER_MAX, 1)].fg,
        FOCUS,
        "the lanes keep their colours"
    );
}

#[test]
fn the_footer_titles_the_timeline_with_the_key_that_focuses_it() {
    let title = |buffer: &Buffer| {
        (0..12)
            .map(|x| buffer[(x, INFO)].clone())
            .collect::<Vec<_>>()
    };
    let (unfocused, _) = draw(&frozen());
    let (focused, _) = draw(&apply(frozen(), [support::focus(Pane::Timeline)]));
    assert!(row(&unfocused, INFO).starts_with("[T] Timeline  "));
    for cell in title(&unfocused) {
        assert!(cell.modifier.contains(Modifier::BOLD));
        assert_ne!(cell.fg, FOCUS, "only with the focus");
    }
    for cell in title(&focused) {
        assert!(cell.modifier.contains(Modifier::BOLD));
        assert_eq!(cell.fg, FOCUS, "in the accent colour, as the tabs are");
    }
    assert_ne!(focused[(14, INFO)].fg, FOCUS, "the scale is not");
}

#[test]
fn without_a_capture_the_footer_still_titles_the_timeline() {
    let mut view = View::default();
    let drawn = buffer(WIDE, 12, |f, area| {
        draw_props::<Timeline>(&Props::default(), &mut view, f, area)
    });
    assert_eq!(
        row(&drawn, INFO).trim_end(),
        "[T] Timeline",
        "{}",
        text(&drawn)
    );
}

#[test]
fn threads_that_do_not_fit_are_counted_not_dropped() {
    // Title and one lane row, which is spent saying a lane is missing rather
    // than silently showing half the threads.
    let (buffer, _) = draw_at(&frozen(), WIDTH, 8);
    assert_eq!(
        row(&buffer, 1).trim_end(),
        "+2 more threads",
        "{}",
        text(&buffer)
    );
}

/// Draw `props` into a timeline `width` by `height`.
fn draw_empty(props: &Props, width: u16, height: u16) -> (Buffer, View) {
    let mut view = View::default();
    let drawn = buffer(width, height, |f, area| {
        draw_props::<Timeline>(props, &mut view, f, area)
    });
    (drawn, view)
}

fn idle() -> Props {
    Props {
        phase: core::Phase::Idle,
        ..Props::default()
    }
}

/// The logo's lines, and the column its block starts at, centred in `width`.
fn logo_at(width: u16) -> (Vec<&'static str>, u16) {
    let lines: Vec<&str> = LOGO.lines().collect();
    let widest = lines.iter().map(|l| l.chars().count()).max().unwrap() as u16;
    (lines, (width - widest) / 2)
}

#[test]
fn without_data_the_logo_is_centred_in_grey_over_a_hint() {
    // 30 rows: the title in 0, the body in 1–26, then the axis. The logo's
    // seven lines, a gap and the hint are nine rows, from (26 - 9) / 2 + 1.
    let (drawn, view) = draw_empty(&idle(), 100, 30);
    let (lines, x) = logo_at(100);
    assert!(
        row(&drawn, 0).contains("Threads"),
        "the frame is still drawn"
    );
    for (y, line) in (9..).zip(&lines) {
        let shown: String = row(&drawn, y).chars().skip(usize::from(x)).collect();
        assert_eq!(shown.trim_end(), *line, "row {y}\n{}", text(&drawn));
        let first = x + line.chars().take_while(|&c| c == ' ').count() as u16;
        assert_eq!(drawn[(first, y)].fg, LOGO_COLOR, "({first}, {y})");
    }
    assert_eq!(
        row(&drawn, 17).trim(),
        "Nothing instrumented. Choose functions in Symbols: [/] filter, [i] instrument."
    );
    assert_eq!(view.scale, None, "no lanes, no scale");
    assert_eq!(view.lanes, None);
    assert!(view.bands.is_empty());
}

#[test]
fn without_data_the_lanes_and_flame_chart_draw_nothing_of_their_own() {
    let (drawn, _) = draw_empty(&idle(), 100, 30);
    let text = text(&drawn);
    assert!(!text.contains(TITLE), "{text}");
    assert!(!text.contains("running"), "no legend\n{text}");
    assert_eq!(text.matches("Press space").count(), 0, "{text}");
}

#[test]
fn the_hint_says_what_to_do_next() {
    let says = |props: Props| {
        let (drawn, _) = draw_empty(&props, 100, 30);
        row(&drawn, 17).trim().to_string()
    };
    assert_eq!(says(Props::default()), "Not attached.");
    assert_eq!(
        says(Props {
            instrumented: 1,
            ..idle()
        }),
        "Press space to record."
    );
    let empty = support::props::timeline(&recorded(vec![], 0, true));
    assert!(
        says(Props {
            instrumented: 1,
            ..empty
        })
        .ends_with("is empty. Press space to record another."),
    );
}

#[test]
fn without_room_for_the_logo_the_hint_is_drawn_alone() {
    let (drawn, _) = draw_empty(&Props::default(), 60, 12);
    let text = text(&drawn);
    assert!(!text.contains("{_"), "{text}");
    // The body is rows 1–8; the hint sits in the middle of it.
    assert_eq!(row(&drawn, 4).trim(), "Not attached.", "{text}");
}

#[test]
fn once_there_is_data_the_logo_gives_way_to_the_lanes() {
    let (drawn, _) = draw_at(&frozen(), 100, 30);
    let text = text(&drawn);
    assert!(!text.contains("{_"), "{text}");
    assert!(text.contains("running"), "the legend is back\n{text}");
}

fn flame_text(props: Props) -> String {
    text(&buffer(60, 12, |f, area| {
        draw_props::<Timeline>(&props, &mut View::default(), f, area)
    }))
}

#[test]
fn without_calls_the_flame_chart_counts_the_instrumented_set() {
    let props = support::props::timeline(&frozen());
    let text = flame_text(Props {
        instrumented: 2,
        pending: 1,
        ..props.clone()
    });
    assert!(text.contains("Flame chart (instrumented)"), "{text}");
    assert!(
        text.contains("2 functions instrumented, 1 changing"),
        "{text}"
    );
    assert!(text.contains("No calls in this capture."), "{text}");

    let text = flame_text(Props {
        instrumented: 0,
        ..props
    });
    assert!(text.contains("Nothing instrumented"), "{text}");
    assert!(text.contains("[i] instrument"), "{text}");
}

#[test]
fn props_count_only_probes_on_the_target_as_instrumented() {
    let mut model = recorded(vec![], 0, false);
    let function = |offset| core::model::Function {
        module: "fake".into(),
        offset,
    };
    let on = core::Probe::On(core::ProbeId(0));
    std::sync::Arc::make_mut(&mut model.app)
        .instrumented
        .insert_mut(function(1), on);
    std::sync::Arc::make_mut(&mut model.app)
        .instrumented
        .insert_mut(function(2), core::Probe::Adding);
    let props = support::props::timeline(&model);
    assert_eq!((props.instrumented, props.pending), (1, 1));
    assert!(props.attached());
}

#[test]
fn its_actions_are_the_call_selection_intents() {
    let call = CallRef {
        thread: core::ThreadId(7),
        depth: 2,
        index: 3,
    };
    let there = Viewport::At {
        start: Duration::from_millis(30),
        per_column: Duration::from_millis(1),
    };
    assert_eq!(
        Request::from(TimelineAction::Select {
            call,
            viewport: Some(there)
        }),
        Request::App(core::Intent::SelectCall {
            thread: 7,
            depth: 2,
            index: 3,
            viewport: Some(there),
        })
    );
    assert_eq!(
        Request::from(TimelineAction::ClearSelection),
        Request::App(core::Intent::ClearCall)
    );
    assert_eq!(
        Request::from(TimelineAction::Show(there)),
        Request::App(core::Intent::SetViewport { viewport: there })
    );
}

// ── The flame chart ──────────────────────────────────────────────────────────

/// 67 wide: the gutter, then 50 columns. Fitting 0–999 ms into them makes a
/// column 20 ms.
const WIDE: u16 = GUTTER_MAX + 50;

fn enter(probe: u32, thread: u32, ms: u64) -> Scripted {
    Scripted::Enter(probe, thread, ms * MS)
}

fn exit(probe: u32, thread: u32, ms: u64) -> Scripted {
    Scripted::Exit(probe, thread, ms * MS)
}

/// Frozen, with 0x20 and 0x40 instrumented. Thread 259 calls 0x20 from 100 to
/// 600 ms (columns 5–30 of [`WIDE`]), which calls 0x40 from 200 to 400 ms
/// (10–20). Thread 515 calls 0x40 three times inside column 35.
fn called() -> State {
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

/// Row `y` as text from column [`GUTTER_MAX`]: the track from the view's
/// `start`, however far the gutter has given way.
fn track(buffer: &Buffer, y: u16) -> String {
    from(buffer, GUTTER_MAX, y)
}

/// Row `y` as text from column `x`.
fn from(buffer: &Buffer, x: u16, y: u16) -> String {
    (x..buffer.area.width)
        .map(|x| buffer[(x, y)].symbol())
        .collect()
}

fn func_named(capture: &core::Capture, name: &str) -> core::FuncId {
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
        row(&buffer, 6).starts_with(&" ".repeat(usize::from(GUTTER_MAX))),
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
        &outer[..32],
        format!("     [fake+0x20{}] ", " ".repeat(15)),
        "columns 5 to 30:\n{all}"
    );
    assert_eq!(&track(&buffer, 6)[..22], "          [fake+0x40] ", "{all}");

    let capture = model.app.capture.as_ref().expect("capture");
    let (a, b) = (
        func_named(capture, "fake+0x20"),
        func_named(capture, "fake+0x40"),
    );
    let bg = |column: u16, y: u16| buffer[(GUTTER_MAX + column, y)].bg;
    for c in 5..=30 {
        assert_eq!(bg(c, 5), color_of(capture, a), "the whole call, column {c}");
    }
    for c in 10..=20 {
        assert_eq!(bg(c, 6), color_of(capture, b), "column {c}");
    }
    assert_eq!(bg(4, 5), Color::Reset, "nothing before it");
    assert_eq!(
        bg(25, 6),
        Color::Reset,
        "blank under a call: time in code nobody instrumented"
    );
}

#[test]
fn a_call_two_or_three_columns_across_is_brackets_on_its_functions_colour() {
    use RunState::Running;
    // At 20 ms a column: 110–125 ms is under a column but crosses from 5 into
    // 6, and 310–345 ms is under two but touches 15, 16 and 17.
    let script = vec![
        at(259, 0, Running),
        enter(0, 259, 110),
        exit(0, 259, 125),
        enter(0, 259, 310),
        exit(0, 259, 345),
        at(259, 999, Running),
    ];
    let model = recorded_with(&[0x20], script, 0, true);
    let (buffer, _) = draw_at(&model, WIDE, 12);
    let all = text(&buffer);
    assert_eq!(
        &track(&buffer, 5)[..19],
        "     []        [f] ",
        "brackets, and as much of the name as fits:\n{all}"
    );
    assert!(!all.contains(DENSE), "{all}");

    let capture = model.app.capture.as_ref().expect("capture");
    let func = func_named(capture, "fake+0x20");
    let bg = |column: u16| buffer[(GUTTER_MAX + column, 5)].bg;
    for c in [5, 6, 15, 16, 17] {
        assert_eq!(bg(c), color_of(capture, func), "column {c}");
    }
    assert_eq!(bg(7), Color::Reset, "nothing after it");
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
    assert_eq!(marked, [35], "{}", text(&buffer));
    assert!(
        buffer[(GUTTER_MAX + 35, 7)]
            .modifier
            .contains(Modifier::DIM),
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
    // The whole capture, rather than the newest 10 ms columns a
    // recording follows.
    let model = apply(
        recorded_with(&[0x20, 0x40], script, 0, false),
        [support::viewport(Viewport::Fit)],
    );
    let (buffer, _) = draw_at(&model, WIDE, 12);
    let calls = track(&buffer, 5);
    let at = |column: usize| calls.chars().nth(column).expect("column");
    assert_eq!(at(0), '‹', "began before the capture:\n{}", text(&buffer));
    assert_eq!(at(15), ']');
    assert_eq!(at(25), '[');
    assert_eq!(at(49), '›', "still running");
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
        thread: core::ThreadId(thread),
        depth,
        index,
    }
}

fn select(model: State, call: CallRef) -> State {
    apply(model, [support::select(call, None)])
}

#[test]
fn a_selected_call_is_reversed_on_its_row_and_its_time_shaded_in_the_lanes() {
    // 0x40 on thread 259, inside 0x20: columns 10 to 20 of row 6.
    let model = select(called(), call(259, 1, 0));
    let (buffer, _) = draw_at(&model, WIDE, 12);
    let all = text(&buffer);
    let cell = |column: u16, y: u16| &buffer[(GUTTER_MAX + column, y)];
    let reversed = |column, y| cell(column, y).modifier.contains(Modifier::REVERSED);
    for c in 10..=20 {
        assert!(reversed(c, 6), "column {c}:\n{all}");
    }
    assert!(!reversed(9, 6), "only its columns");
    assert!(!reversed(21, 6), "only its columns");
    for c in 0..50 {
        assert!(!reversed(c, 5), "not its caller's row, column {c}");
    }
    // What is under it still shows through.
    assert_eq!(cell(10, 6).symbol(), "[");

    for y in [1, 2] {
        for c in 10..=20 {
            assert_eq!(cell(c, y).bg, Color::DarkGray, "lane {y}, column {c}");
        }
        assert_eq!(cell(9, y).bg, Color::Reset, "lane {y}");
    }
    let capture = model.app.capture.as_ref().expect("capture");
    assert_eq!(
        cell(10, 5).bg,
        color_of(capture, func_named(capture, "fake+0x20"))
    );

    let ruler = track(&buffer, RULER);
    assert_eq!(
        ruler.trim_end(),
        format!("{}<{}>", " ".repeat(10), "-".repeat(9))
    );
    // What the call is and when it ran is the inspector's to say.
    let info = row(&buffer, INFO);
    assert!(
        info.starts_with("[T] Timeline  one column is 20.0 ms"),
        "{info}"
    );
    assert!(!info.contains("fake+0x40"), "{info}");
}

#[test]
fn a_selected_call_too_short_for_a_column_reverses_the_one_it_is_in() {
    let model = select(called(), call(515, 0, 1));
    let (buffer, _) = draw_at(&model, WIDE, 12);
    let reversed: Vec<u16> = (0..50)
        .filter(|&c| {
            buffer[(GUTTER_MAX + c, 7)]
                .modifier
                .contains(Modifier::REVERSED)
        })
        .collect();
    assert_eq!(reversed, [35], "{}", text(&buffer));
    assert_eq!(
        track(&buffer, RULER).trim_end(),
        format!("{}|", " ".repeat(35))
    );
}

/// The keys over `model` with the focus on the timeline.
fn on(model: &State, code: KeyCode) -> Option<TimelineAction> {
    let model = apply(model.clone(), [support::focus(Pane::Timeline)]);
    Timeline::on_key(
        &support::props::timeline(&model),
        &View::default(),
        press(code, crossterm::event::KeyModifiers::NONE),
    )
}

#[test]
fn hjkl_and_the_arrows_walk_the_calls_as_they_are_drawn() {
    let none = called();
    // No draw yet, so nothing to scroll from: just the selection.
    let selected = |call| {
        Some(TimelineAction::Select {
            call,
            viewport: None,
        })
    };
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
    let props = support::props::timeline(&selected);
    assert!(!props.focused, "the browser has the focus to begin with");
    for code in [KeyCode::Char('l'), KeyCode::Char('j'), KeyCode::Esc] {
        let key = press(code, crossterm::event::KeyModifiers::NONE);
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

// ── Mounted: zoom, scroll and follow, from what was last drawn ───────────────

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn at_ms(start: u64, per_column: u64) -> Viewport {
    Viewport::At {
        start: ms(start),
        per_column: ms(per_column),
    }
}

/// [`called`] with the timeline focused and a call selected, mounted and drawn
/// at [`WIDE`]: the whole second at 20 ms a column.
fn mounted(selected: CallRef) -> support::Driven<Timeline> {
    let ui = support::Driven::<Timeline>::new(
        select(apply(called(), [support::focus(Pane::Timeline)]), selected),
        support::props::timeline,
    );
    ui.draw(WIDE, 12);
    assert_eq!(
        ui.view(|v| v.resolved.map(|r| r.per_column)),
        Some(ms(20)),
        "fitted"
    );
    ui
}

#[test]
fn plus_zooms_in_about_the_selected_call_and_names_what_was_too_short() {
    // 0x40 at 200 ms is column 10. At 10 ms it is column 20 of the grid, so
    // the view starts 10 columns earlier, at 100 ms.
    let ui = mounted(call(259, 1, 0));
    assert!(ui.press(KeyCode::Char('+')));
    assert_eq!(
        ui.settle(),
        [Request::App(Intent::SetViewport {
            viewport: at_ms(100, 10)
        })]
    );

    let buffer = ui.draw(WIDE, 12);
    let all = text(&buffer);
    assert!(
        track(&buffer, 6)[10..].starts_with("[fake+0x40"),
        "still at column 10, twice as wide:\n{all}"
    );
    // Ten columns along, so the gutter has given ten columns to the
    // time before 100 ms.
    assert!(
        row(&buffer, 0).contains("0.00s–0.60s of 1.00s"),
        "the title gives the range drawn:\n{all}"
    );
    // The scrollbar: the whole second across the 60 columns of the track,
    // with the 0–599 ms drawn heavy, columns 0 to 36.
    let bar = from(&buffer, GUTTER_MAX - 10, BORDER);
    assert!(bar.starts_with('━'), "{bar}");
    assert_eq!(bar.chars().filter(|&c| c == '━').count(), 37, "{bar}");

    assert!(ui.press(KeyCode::Char('-')));
    assert_eq!(
        ui.sent(),
        [Request::App(Intent::SetViewport {
            viewport: at_ms(0, 20)
        })]
    );
}

#[test]
fn z_fits_the_view_to_a_call_too_short_to_see() {
    // A 1 ms call at 702 ms: 50 µs a column, 21 columns of it, centred.
    let ui = mounted(call(515, 0, 1));
    assert!(ui.press(KeyCode::Char('z')));
    let fitted = Viewport::At {
        start: Duration::from_micros(701_300),
        per_column: Duration::from_micros(50),
    };
    assert_eq!(
        ui.settle(),
        [Request::App(Intent::SetViewport { viewport: fitted })]
    );

    let buffer = ui.draw(WIDE, 12);
    let all = text(&buffer);
    // Only thread 515 has a call in view, so its band is the first.
    let calls: String = track(&buffer, 5).chars().skip(14).collect();
    assert!(
        calls.starts_with("[fake+0x40"),
        "named where it was a ┇:\n{all}"
    );
    // Far along, so the gutter has given way its whole ramp.
    assert!(
        row(&buffer, 0).contains("0.700400s–0.703800s"),
        "to the microsecond at this zoom:\n{all}"
    );
}

#[test]
fn capital_h_and_l_scroll_half_a_view_and_0_shows_the_whole_capture() {
    let ui = mounted(call(259, 1, 0));
    ui.press(KeyCode::Char('+'));
    ui.settle();
    ui.draw(WIDE, 12);

    assert!(ui.press(KeyCode::Char('L')));
    assert_eq!(
        ui.sent(),
        [Request::App(Intent::SetViewport {
            viewport: at_ms(350, 10)
        })]
    );
    assert!(ui.press(KeyCode::Char('H')));
    assert_eq!(
        ui.sent(),
        [Request::App(Intent::SetViewport {
            viewport: at_ms(0, 10)
        })],
        "no further back than the start"
    );
    assert!(ui.press(KeyCode::Char('0')));
    assert_eq!(
        ui.sent(),
        [Request::App(Intent::SetViewport {
            viewport: Viewport::Fit
        })]
    );
    assert!(
        !ui.press(KeyCode::Char('G')),
        "nothing to follow in a frozen capture"
    );
}

#[test]
fn walking_onto_a_call_off_screen_scrolls_to_it() {
    let ui = mounted(call(259, 1, 0));
    ui.press(KeyCode::Char('+'));
    ui.settle();
    ui.draw(WIDE, 12);

    // Down from 0x40 is thread 515's first call, at 700 ms: past the view's
    // 100–599 ms, so the view moves to put it four columns from the right.
    assert!(ui.press(KeyCode::Char('j')));
    assert_eq!(ui.sent(), [picked(call(515, 0, 0), Some(at_ms(250, 10)))]);
    // Up to its caller, which is in view: no scroll.
    assert!(ui.press(KeyCode::Char('k')));
    assert_eq!(ui.sent(), [picked(call(259, 0, 0), None)]);
}

/// [`called`] with the timeline focused, a call selected and the view at
/// `viewport`, mounted and drawn at [`WIDE`]: 50 columns of track.
fn mounted_at(selected: CallRef, viewport: Viewport) -> support::Driven<Timeline> {
    let model = apply(
        called(),
        [support::focus(Pane::Timeline), support::viewport(viewport)],
    );
    let ui = support::Driven::<Timeline>::new(select(model, selected), support::props::timeline);
    ui.draw(WIDE, 12);
    ui
}

#[test]
fn selecting_a_call_that_runs_off_the_edge_scrolls_it_whole_into_view() {
    // 0–249 ms at 5 ms a column. 0x40, 200–400 ms, is columns 40–80: it
    // starts in view and runs off the right edge.
    let ui = mounted_at(call(259, 0, 0), at_ms(0, 5));
    assert!(ui.press(KeyCode::Char('j')));
    // Its 41 columns fit in the 50 with four to spare either side, so
    // its end lands four short of the right edge: the view starts at column
    // 35, 175 ms.
    assert_eq!(ui.sent(), [picked(call(259, 1, 0), Some(at_ms(175, 5)))]);
}

#[test]
fn selecting_a_call_wider_than_the_view_with_its_start_in_view_does_not_scroll() {
    // 0–499 ms at 10 ms a column. 0x20, 100–600 ms, is columns 10–60: 51
    // columns, one more than the track holds. No scroll shows all of it, and
    // its start, where reading it begins, is already in view (issue #41).
    let ui = mounted_at(call(259, 1, 0), at_ms(0, 10));
    assert!(ui.press(KeyCode::Char('k')));
    assert_eq!(ui.sent(), [picked(call(259, 0, 0), None)]);
}

#[test]
fn selecting_a_call_wider_than_the_view_from_behind_shows_its_start() {
    // 300–799 ms at 10 ms a column, with 18 columns of lead before it, so
    // drawn from column 12. 0x20, 100–600 ms, starts at column 10, behind
    // that: it comes back with four columns before it, so the view starts at
    // column 6, 60 ms.
    let ui = mounted_at(call(259, 1, 0), at_ms(300, 10));
    assert!(ui.press(KeyCode::Char('k')));
    assert_eq!(ui.sent(), [picked(call(259, 0, 0), Some(at_ms(60, 10)))]);
}

/// Recording, focused on the timeline, with thread states up to `last` ms.
fn recording_to(last: u64) -> State {
    use RunState::Running;
    let script = vec![at(259, 0, Running), at(259, last, Running)];
    apply(recorded(script, 0, false), [support::focus(Pane::Timeline)])
}

#[test]
fn while_recording_the_view_follows_the_newest_time_as_it_arrives() {
    let mut model = recording_to(999);
    let ui = support::Driven::<Timeline>::new(model.clone(), support::props::timeline);
    let buffer = ui.draw(WIDE, 12);
    // 10 ms a column, the last instant in column 99, so columns 50 to 99,
    // and the 18 before them where the gutter has given way.
    assert_eq!(ui.view(|v| v.resolved.map(|r| r.start)), Some(ms(500)));
    assert!(
        row(&buffer, 0).contains("0.32s–1.00s of 1.00s"),
        "{}",
        text(&buffer)
    );
    assert!(row(&buffer, INFO).contains("[follow]"), "{}", text(&buffer));

    // A second later, with no key pressed, the view has moved with it.
    ui.set(support::props::timeline(&recording_to(1_999)));
    let buffer = ui.draw(WIDE, 12);
    assert_eq!(ui.view(|v| v.resolved.map(|r| r.start)), Some(ms(1_500)));
    assert!(
        row(&buffer, 0).contains("1.32s–2.00s of 2.00s"),
        "{}",
        text(&buffer)
    );

    // Scrolling by hand leaves follow mode; `G` goes back to it.
    assert!(ui.press(KeyCode::Char('H')));
    assert_eq!(
        support::follow(&ui, &mut model, support::props::timeline),
        [Request::App(Intent::SetViewport {
            viewport: at_ms(1_250, 10)
        })]
    );
    let buffer = ui.draw(WIDE, 12);
    assert!(
        !row(&buffer, INFO).contains("[follow]"),
        "{}",
        text(&buffer)
    );
    assert!(ui.press(KeyCode::Char('G')));
    assert_eq!(
        ui.sent(),
        [Request::App(Intent::SetViewport {
            viewport: Viewport::Follow { per_column: ms(10) }
        })]
    );
}

#[test]
fn a_view_cut_through_a_call_runs_its_name_to_the_edge() {
    // From 400 ms at 10 ms a column, drawn from 220 ms with the gutter given
    // way: 0x20 (100–600 ms) began before the view and 0x40 (200–400 ms) too,
    // so neither has an opening bracket.
    let ui = support::Driven::<Timeline>::new(
        apply(called(), [support::viewport(at_ms(400, 10))]),
        support::props::timeline,
    );
    let buffer = ui.draw(WIDE, 12);
    let left = ui.view(|v| v.track.x);
    assert_eq!(left, GUTTER_MAX - RAMP);
    let outer = from(&buffer, left, 5);
    assert!(outer.starts_with("fake+0x20"), "{}", text(&buffer));
    assert_eq!(outer.chars().nth(38), Some(']'), "closed where it returned");
    assert!(
        from(&buffer, left, 6).starts_with("fake+0x40"),
        "{}",
        text(&buffer)
    );
}

// ── Mounted: getting to a call in a dense row ────────────────────────────────

/// Frozen and focused, with 0x20 called 500 times on thread 259: 1 ms long,
/// every 2 ms from 0 to 998 ms. Fitted at [`WIDE`], a column is 20 ms and
/// holds ten of them.
fn dense() -> State {
    use RunState::Running;
    let mut script = vec![at(259, 0, Running)];
    for start in (0..1_000).step_by(2) {
        script.push(enter(0, 259, start));
        script.push(exit(0, 259, start + 1));
    }
    script.push(at(259, 999, Running));
    apply(
        recorded_with(&[0x20], script, 0, true),
        [support::focus(Pane::Timeline)],
    )
}

fn selects(ui: &support::Driven<Timeline>, code: KeyCode) -> CallRef {
    assert!(ui.press(code), "{code:?} was not taken");
    match ui.sent().as_slice() {
        [
            Request::App(Intent::SelectCall {
                thread,
                depth,
                index,
                ..
            }),
        ] => CallRef {
            thread: core::ThreadId(*thread),
            depth: *depth,
            index: *index,
        },
        sent => panic!("{code:?} sent {sent:?}"),
    }
}

#[test]
fn the_first_key_selects_in_the_middle_of_the_view_not_at_the_start() {
    let mut model = dense();
    let ui = support::Driven::<Timeline>::new(model.clone(), support::props::timeline);
    ui.draw(WIDE, 12);
    // Fifty columns of 20 ms show 0–1000 ms. Just short of 500 ms, the
    // middle is nearer the call from 500 ms than the one ending at 499 ms.
    assert_eq!(selects(&ui, KeyCode::Char('l')), call(259, 0, 250));

    // Scrolled to 800–849 ms at 1 ms a column, drawn from 782 ms with the
    // gutter given way, with that call out of view.
    model = support::apply(
        model.clone(),
        [
            support::select(call(259, 0, 249), None),
            support::viewport(at_ms(800, 1)),
        ],
    );
    ui.set(support::props::timeline(&model));
    ui.draw(WIDE, 12);
    assert!(ui.press(KeyCode::Char('l')));
    assert_eq!(
        ui.sent(),
        [picked(call(259, 0, 408), None)],
        "the call at 816 ms, the middle of 782–849 ms, in view, so no scroll"
    );
}

#[test]
fn h_and_l_step_a_column_at_a_time_and_one_call_once_each_has_its_own() {
    let ui = support::Driven::<Timeline>::new(
        select(dense(), call(259, 0, 249)),
        support::props::timeline,
    );
    ui.draw(WIDE, 12);
    // 498 ms is in the column from 480 ms: right is the first call of the
    // column from 500 ms, left the first of the column from 460 ms.
    assert_eq!(selects(&ui, KeyCode::Char('l')), call(259, 0, 250));
    assert_eq!(selects(&ui, KeyCode::Char('h')), call(259, 0, 230));

    let ui = support::Driven::<Timeline>::new(
        select(dense(), call(259, 0, 250)),
        support::props::timeline,
    );
    ui.draw(WIDE, 12);
    assert_eq!(
        selects(&ui, KeyCode::Char('l')),
        call(259, 0, 260),
        "past the nine others in its column"
    );

    // At 1 ms a column every call has a column of its own.
    ui.apply([support::viewport(at_ms(480, 1))]);
    ui.draw(WIDE, 12);
    assert_eq!(selects(&ui, KeyCode::Char('l')), call(259, 0, 251));
    assert_eq!(selects(&ui, KeyCode::Char('h')), call(259, 0, 249));
}

// ── The gutter gives way as the view scrolls ────────────────────────────────

/// A thread name too long for the gutter at its narrowest, whole at its widest.
const NAME: &str = "tokio-runtime-worker";

/// Frozen and focused over two seconds. Thread 259 is named [`NAME`], polled
/// every 10 ms in a pattern that differs from one column to the next, and
/// calls 0x20 from 100 to 600 ms, which calls 0x40 from 200 to 400 ms. Thread
/// 515 is unnamed and calls 0x40 at 700 ms.
fn ramped() -> State {
    use RunState::{Running, Uninterruptible, Waiting};
    let mut script = vec![Scripted::ThreadName {
        thread: 259,
        name: NAME.into(),
    }];
    for i in 0..200 {
        let state = [Running, Waiting, Running, Uninterruptible, Waiting][i % 5];
        script.push(at(259, i as u64 * 10, state));
    }
    script.extend([
        at(515, 0, Running),
        enter(0, 259, 100),
        enter(1, 259, 200),
        exit(1, 259, 400),
        exit(0, 259, 600),
        enter(1, 515, 700),
        exit(1, 515, 705),
        at(515, 1_999, Running),
    ]);
    apply(
        recorded_with(&[0x20, 0x40], script, 0, true),
        [support::focus(Pane::Timeline)],
    )
}

/// `p` columns along at 10 ms a column.
fn along(p: u64) -> Viewport {
    at_ms(p * 10, 10)
}

/// [`ramped`] with the view `p` columns along, mounted and drawn at [`WIDE`].
fn ramped_along(p: u64) -> (support::Driven<Timeline>, Buffer) {
    let ui = support::Driven::<Timeline>::new(
        apply(ramped(), [support::viewport(along(p))]),
        support::props::timeline,
    );
    let buffer = ui.draw(WIDE, 12);
    (ui, buffer)
}

/// The gutter's width as drawn: where the track begins.
fn gutter_of(ui: &support::Driven<Timeline>) -> u16 {
    ui.view(|v| v.track.x)
}

/// Every position from the start to well past the end of the ramp.
fn positions() -> impl Iterator<Item = u64> {
    0..u64::from(RAMP) + 6
}

#[test]
fn the_gutter_gives_up_a_column_for_each_column_scrolled_down_to_its_narrowest() {
    for p in positions() {
        let (ui, buffer) = ramped_along(p);
        let given = p.min(u64::from(RAMP)) as u16;
        assert_eq!(gutter_of(&ui), GUTTER_MAX - given, "{p} along");
        // Time starts at the capture's start until the gutter is at its
        // narrowest, and only then moves.
        let first = ui.view(|v| v.resolved.map(|r| r.first()));
        assert_eq!(
            first,
            Some(ms(p.saturating_sub(u64::from(RAMP)) * 10)),
            "{p}"
        );
        assert_eq!(
            ui.view(|v| v.resolved.map(|r| r.per_column)),
            Some(ms(10)),
            "a column is as long at every gutter width"
        );
        // Every label fits the gutter, with a space before the track: the
        // lanes' rows, and the first row of each band.
        for y in [1, 2, 5, 7] {
            assert_eq!(
                buffer[(gutter_of(&ui) - 1, y)].symbol(),
                " ",
                "{p} along, row {y}:\n{}",
                text(&buffer)
            );
        }
    }
    assert_eq!(gutter_of(&ramped_along(1_000).0), GUTTER_MIN, "far along");
}

#[test]
fn each_scroll_step_moves_everything_one_column_left() {
    // The lane of thread 259 has a different state in each column, so a step
    // that moved it by anything but one column would show.
    let cell = |buffer: &Buffer, x: u16| {
        let c = &buffer[(x, 1)];
        (c.symbol().to_string(), c.fg)
    };
    for p in positions() {
        let (before_ui, before) = ramped_along(p);
        let (after_ui, after) = ramped_along(p + 1);
        let from = gutter_of(&before_ui).max(gutter_of(&after_ui) + 1);
        for x in from..WIDE {
            assert_eq!(
                cell(&after, x - 1),
                cell(&before, x),
                "{p} → {}: column {x} should be one to the left",
                p + 1
            );
        }
    }
}

#[test]
fn the_tracks_right_edge_never_moves() {
    for p in positions() {
        let (ui, _) = ramped_along(p);
        assert_eq!(ui.view(|v| v.track.right()), WIDE, "{p} along");
        assert_eq!(
            ui.view(|v| v.scale.map(|s| s.columns())),
            Some(WIDE - gutter_of(&ui)),
            "{p}: as many columns of time as the track is wide"
        );
    }
}

#[test]
fn scrolling_there_and_back_gives_back_the_same_screen() {
    // On the ramp, at its end, and past it.
    for p in [0, 5, u64::from(RAMP), u64::from(RAMP) + 3, 40] {
        let (ui, before) = ramped_along(p);
        assert!(ui.press(KeyCode::Char('L')), "{p}");
        ui.settle();
        ui.draw(WIDE, 12);
        assert!(ui.press(KeyCode::Char('H')), "{p}");
        assert_eq!(
            ui.settle(),
            [Request::App(Intent::SetViewport { viewport: along(p) })],
            "{p}"
        );
        assert_eq!(ui.draw(WIDE, 12), before, "{p} along");
    }
}

#[test]
fn half_a_view_across_the_end_of_the_ramp_lands_where_single_steps_would() {
    // Five along, `L` is 25 columns: 13 more of the ramp, then 12 of time.
    let (ui, _) = ramped_along(5);
    assert!(ui.press(KeyCode::Char('L')));
    assert_eq!(
        ui.settle(),
        [Request::App(Intent::SetViewport {
            viewport: along(30)
        })]
    );
    let scrolled = ui.draw(WIDE, 12);
    let (stepped_ui, stepped) = ramped_along(30);
    // Below the title, which names a capture of its own.
    for y in 1..12 {
        assert_eq!(row(&scrolled, y), row(&stepped, y), "row {y}");
    }
    assert_eq!(gutter_of(&stepped_ui), GUTTER_MIN);
    assert_eq!(
        stepped_ui.view(|v| v.resolved.map(|r| r.first())),
        Some(ms(120)),
        "12 columns of time along"
    );
}

#[test]
fn scrolling_stops_at_either_end() {
    let (ui, _) = ramped_along(0);
    assert!(!ui.press(KeyCode::Char('H')), "nothing before the start");
    assert!(ui.sent().is_empty());

    // The last column of two seconds at 10 ms is column 199.
    let (ui, _) = ramped_along(199);
    assert!(!ui.press(KeyCode::Char('L')), "nothing after the end");
    assert!(ui.sent().is_empty());
}

#[test]
fn a_label_is_cut_to_the_gutter_with_its_id_whole() {
    let label = |p: u64, y: u16| {
        let (ui, buffer) = ramped_along(p);
        (0..gutter_of(&ui))
            .map(|x| buffer[(x, y)].symbol())
            .collect::<String>()
            .trim_end()
            .to_string()
    };
    // Row 1 is thread 259's lane, row 2 thread 515's.
    assert_eq!(label(0, 1), format!("259 {NAME}"), "whole at its widest");
    assert_eq!(label(0, 2), "tid 515");
    // Nine along, the gutter is 20 wide: 19 of label.
    assert_eq!(label(9, 1), "259 tokio-runtime-…");
    assert_eq!(label(100, 1), "259 tokio…", "at its narrowest");
    assert_eq!(label(100, 2), "tid 515", "short enough to stay whole");
}

#[test]
fn every_part_of_the_timeline_draws_on_the_one_track_part_way_down_the_ramp() {
    // Nine along: the gutter is 20 wide and the track begins at the capture's
    // start, so 0x20, from 100 ms, begins ten columns into it.
    let ui = support::Driven::<Timeline>::new(
        apply(
            select(ramped(), call(259, 0, 0)),
            [support::viewport(along(9))],
        ),
        support::props::timeline,
    );
    let buffer = ui.draw(WIDE, 12);
    let all = text(&buffer);
    let x = GUTTER_MAX - 9 + 10;
    assert_eq!(gutter_of(&ui), GUTTER_MAX - 9);

    // The lanes, from the first column of the track.
    assert_ne!(buffer[(gutter_of(&ui), 1)].symbol(), " ", "{all}");
    // The flame chart: 0x20 on thread 259's band, the first.
    assert_eq!(buffer[(x, 5)].symbol(), "[", "{all}");
    assert_eq!(buffer[(x - 1, 5)].symbol(), " ", "{all}");
    // The ruler under it.
    assert_eq!(buffer[(x, RULER)].symbol(), "<", "{all}");
    // Its time shaded in the lanes, and reversed on its row.
    assert_eq!(buffer[(x, 1)].bg, Color::DarkGray);
    assert_eq!(buffer[(x - 1, 1)].bg, Color::Reset);
    assert!(buffer[(x, 5)].modifier.contains(Modifier::REVERSED));
    // The scrollbar, from the capture's start at the track's first column.
    assert_eq!(buffer[(gutter_of(&ui), BORDER)].symbol(), "━", "{all}");
    assert_eq!(buffer[(gutter_of(&ui) - 1, BORDER)].symbol(), "─", "{all}");
}

/// Where the ruler marks the selected call's start.
fn ruler_at(buffer: &Buffer) -> Option<u16> {
    (0..WIDE).find(|&x| buffer[(x, RULER)].symbol() == "<")
}

#[test]
fn zooming_on_the_ramp_keeps_the_selected_call_in_its_screen_column() {
    // Five along, 0x40 at 200 ms is in column 44. Zoomed to 5 ms it is
    // column 40 of the grid, and the view 25 along puts it in column 44.
    let mut model = apply(
        select(ramped(), call(259, 1, 0)),
        [support::viewport(along(5))],
    );
    let ui = support::Driven::<Timeline>::new(model.clone(), support::props::timeline);
    let before = ui.draw(WIDE, 12);
    assert_eq!(ruler_at(&before), Some(44));
    assert!(ui.press(KeyCode::Char('+')));
    assert_eq!(
        support::follow(&ui, &mut model, support::props::timeline),
        [Request::App(Intent::SetViewport {
            viewport: at_ms(125, 5)
        })]
    );
    let after = ui.draw(WIDE, 12);
    assert_eq!(ruler_at(&after), Some(44), "{}", text(&after));
    assert_eq!(gutter_of(&ui), GUTTER_MIN, "the zoom took it past the ramp");
}

#[test]
fn zooming_about_a_call_where_the_gutter_gave_way_keeps_it_there() {
    // Fifteen along, the gutter has given way 15 columns, and 0x20 at 100 ms
    // is in the lead, before `start`: column 24.
    let mut model = apply(
        select(ramped(), call(259, 0, 0)),
        [support::viewport(along(15))],
    );
    let ui = support::Driven::<Timeline>::new(model.clone(), support::props::timeline);
    let before = ui.draw(WIDE, 12);
    assert!(ruler_at(&before).is_some_and(|x| x < GUTTER_MAX));
    assert_eq!(ruler_at(&before), Some(24));
    assert!(ui.press(KeyCode::Char('+')));
    assert_eq!(
        support::follow(&ui, &mut model, support::props::timeline),
        [Request::App(Intent::SetViewport {
            viewport: at_ms(125, 5)
        })]
    );
    let after = ui.draw(WIDE, 12);
    assert_eq!(ruler_at(&after), Some(24), "{}", text(&after));
}

#[test]
fn zero_shows_the_whole_capture_with_the_gutter_at_its_widest() {
    let (ui, _) = ramped_along(100);
    assert_eq!(gutter_of(&ui), GUTTER_MIN);
    assert!(ui.press(KeyCode::Char('0')));
    ui.settle();
    ui.draw(WIDE, 12);
    assert_eq!(gutter_of(&ui), GUTTER_MAX);
}

#[test]
fn while_following_the_gutter_gives_way_before_time_starts_to_scroll() {
    // At 10 ms a column, fifty columns of time fit beside the widest gutter.
    // Each column the capture grows past that takes one from the gutter, and
    // only once it is at its narrowest does time move.
    let ui = support::Driven::<Timeline>::new(recording_to(400), support::props::timeline);
    for last in (400..=800).step_by(10) {
        ui.set(support::props::timeline(&recording_to(last)));
        ui.draw(WIDE, 12);
        let past = (last / 10 + 1).saturating_sub(50);
        let given = past.min(u64::from(RAMP)) as u16;
        assert_eq!(gutter_of(&ui), GUTTER_MAX - given, "at {last} ms");
        assert_eq!(
            ui.view(|v| v.resolved.map(|r| r.first())),
            Some(ms(past.saturating_sub(u64::from(RAMP)) * 10)),
            "at {last} ms"
        );
        assert_eq!(ui.view(|v| v.track.right()), WIDE);
    }
}

#[test]
fn a_timeline_too_narrow_for_its_gutter_draws_without_time() {
    for width in [0, 1, GUTTER_MIN - 1, GUTTER_MIN, GUTTER_MAX - 1, GUTTER_MAX] {
        for p in [0, 100] {
            let (ui, _) = {
                let ui = support::Driven::<Timeline>::new(
                    apply(ramped(), [support::viewport(along(p))]),
                    support::props::timeline,
                );
                let buffer = ui.draw(width, 12);
                (ui, buffer)
            };
            assert_eq!(ui.view(|v| v.resolved), None, "{width} wide, {p} along");
        }
    }
    let ui = support::Driven::<Timeline>::new(ramped(), support::props::timeline);
    ui.draw(GUTTER_MAX + 1, 12);
    assert_eq!(ui.view(|v| v.scale.map(|s| s.columns())), Some(1));
}

#[test]
fn zooming_out_and_back_in_with_no_call_selected_keeps_the_capture_in_view() {
    // Thread states only, so no call to zoom about. Far out, the
    // capture fills the left of the view; zooming back in must not keep the
    // empty middle of the view and leave nothing of the capture on screen.
    let model = apply(frozen(), [support::focus(Pane::Timeline)]);
    let length = support::props::timeline(&model)
        .length()
        .expect("a capture");
    let mut model = model;
    let ui = support::Driven::<Timeline>::new(model.clone(), support::props::timeline);
    // How much of the capture is drawn, and how much it could fill.
    let covered = |ui: &support::Driven<Timeline>| {
        let buffer = ui.draw(WIDE, 12);
        let r = ui.view(|v| v.resolved).expect("drawn");
        let shown = r.end().min(length).saturating_sub(r.first().min(length));
        let room = (r.end() - r.first()).min(length);
        (shown, room, text(&buffer))
    };
    covered(&ui);
    let mut out = 0;
    while ui.press(KeyCode::Char('-')) {
        support::follow(&ui, &mut model, support::props::timeline);
        out += 1;
        let (shown, room, all) = covered(&ui);
        assert_eq!(shown, room, "zoomed out {out}, all of it:\n{all}");
    }
    assert!(out > 3, "zoomed well out, {out} steps");
    let mut step = 0;
    while ui.press(KeyCode::Char('+')) {
        support::follow(&ui, &mut model, support::props::timeline);
        step += 1;
        let (shown, room, all) = covered(&ui);
        assert!(
            shown >= room / 2,
            "zoomed back in {step}, {shown:?} of the {room:?} it could fill:\n{all}"
        );
    }
    assert!(step > out, "back in past where it started");
}

/// The intent that selects `call`, scrolling to `viewport` if it has one.
fn picked(call: CallRef, viewport: Option<Viewport>) -> Request {
    Request::App(Intent::SelectCall {
        thread: call.thread.0,
        depth: call.depth,
        index: call.index,
        viewport,
    })
}

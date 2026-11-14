//! The timeline, drawn from a plain model into ratatui's `TestBackend`: the
//! thread lanes, the flame chart and the time axis, and the cursor painted
//! through them.
//!
//! The capture is laid out so every column's contents are known by hand: ten
//! columns of ~100 ms over 0–999 ms, and the polled thread states placed
//! inside them.

mod support;

use crossterm::event::{KeyCode, KeyModifiers};
use flambe_app::{Action, Intent, Model, Phase, Probe};
use flambe_aquisition::testing::Scripted;
use flambe_aquisition::{Capture, FuncId, ProbeId, RunState};
use flambe_tui::timeline::flame::{DENSE, TITLE, color_of};
use flambe_tui::timeline::{GUTTER, Props, Timeline, TimelineAction, View};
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
fn draw(model: &Model) -> (Buffer, u16) {
    draw_at(model, 27, 12)
}

fn draw_at(model: &Model, width: u16, height: u16) -> (Buffer, u16) {
    let mut view = View::default();
    let props = Timeline::props(model);
    let drawn = buffer(width, height, |f, area| {
        draw_props::<Timeline>(&props, &mut view, f, area)
    });
    (drawn, view.columns)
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
    let (buffer, columns) = draw(&frozen());
    assert_eq!(columns, 10);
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
fn the_cursor_is_one_line_through_the_lanes_and_the_flame_chart() {
    let step = |by| Action::MoveCursor {
        by,
        columns: 10,
        extend: false,
    };
    // Place the cursor at column 0, then move it to 3.
    let model = apply(frozen(), [step(1), step(3)]);
    let (buffer, _) = draw(&model);
    for y in 1..RULER {
        let cells = cells(&buffer, y);
        assert!(
            cells[3].modifier.contains(Modifier::REVERSED),
            "row {y}:\n{}",
            text(&buffer)
        );
        assert!(!cells[2].modifier.contains(Modifier::REVERSED), "row {y}");
    }
    // The title is not painted, and neither is the gutter.
    assert!(
        !buffer[(GUTTER + 3, 0)]
            .modifier
            .contains(Modifier::REVERSED)
    );
    assert!(!buffer[(3, 1)].modifier.contains(Modifier::REVERSED));
    // What is under the cursor still shows through.
    assert_eq!(cells(&buffer, 1)[3].symbol(), "▒");

    assert_eq!(row(&buffer, RULER), format!("{}   ^      ", " ".repeat(17)));
    assert!(
        row(&buffer, INFO).starts_with("cursor at 0.300s"),
        "{}",
        text(&buffer)
    );
}

#[test]
fn the_selection_is_shaded_through_both_and_marked_on_the_axis() {
    let step = |by, extend| Action::MoveCursor {
        by,
        columns: 10,
        extend,
    };
    // Place the cursor at column 0, move to 2, then drag the selection to 4.
    let model = apply(
        frozen(),
        [step(1, false), step(2, false), step(1, true), step(1, true)],
    );
    let (buffer, _) = draw(&model);
    assert_eq!(row(&buffer, RULER), format!("{}  <->     ", " ".repeat(17)));
    for y in [1, 6] {
        let cells = cells(&buffer, y);
        assert!(
            cells[2..=4].iter().all(|c| c.bg == Color::DarkGray),
            "row {y}"
        );
        assert_eq!(cells[1].bg, Color::Reset, "row {y}");
        assert!(cells[4].modifier.contains(Modifier::REVERSED), "the cursor");
    }

    // Wide enough for the whole info line.
    let (buffer, _) = draw_at(&model, 80, 12);
    let info = row(&buffer, INFO);
    assert!(info.contains("selected 0.200s"), "{info}");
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
        assert_eq!(
            view.columns, 0,
            "no lanes, nothing for a cursor to move over"
        );
        row(&drawn, 0)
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
fn arrows_move_by_a_column_of_the_last_draw_and_shift_selects() {
    let view = View {
        columns: 40,
        ..View::default()
    };
    let on = |code, modifiers| Timeline::on_key(&Props::default(), &view, press(code, modifiers));
    let moved = |by, extend| {
        Some(TimelineAction::Move {
            by,
            columns: 40,
            extend,
        })
    };
    assert_eq!(on(KeyCode::Left, KeyModifiers::NONE), moved(-1, false));
    assert_eq!(on(KeyCode::Right, KeyModifiers::SHIFT), moved(1, true));
    assert_eq!(on(KeyCode::Char('h'), KeyModifiers::NONE), moved(-1, false));
    assert_eq!(on(KeyCode::Char('l'), KeyModifiers::NONE), moved(1, false));
    assert_eq!(on(KeyCode::Char('H'), KeyModifiers::SHIFT), moved(-1, true));
    assert_eq!(on(KeyCode::Char('L'), KeyModifiers::SHIFT), moved(1, true));
    assert_eq!(
        on(KeyCode::Esc, KeyModifiers::NONE),
        Some(TimelineAction::ClearSelection)
    );
    assert_eq!(on(KeyCode::Char(' '), KeyModifiers::NONE), None);
}

#[test]
fn its_actions_are_the_cursor_intents() {
    assert_eq!(
        Intent::from(TimelineAction::Move {
            by: -3,
            columns: 80,
            extend: true
        }),
        Intent::MoveCursor {
            by: -3,
            columns: 80,
            extend: true
        }
    );
    assert_eq!(
        Intent::from(TimelineAction::ClearSelection),
        Intent::ClearSelection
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

#[test]
fn the_cursor_runs_through_a_call_and_its_name_shows_through() {
    let step = |by| Action::MoveCursor {
        by,
        columns: 40,
        extend: false,
    };
    let model = apply(called(), [step(1), step(5)]);
    let (buffer, _) = draw_at(&model, WIDE, 12);
    let cell = &buffer[(GUTTER + 5, 5)];
    assert!(
        cell.modifier.contains(Modifier::REVERSED),
        "{}",
        text(&buffer)
    );
    assert_eq!(cell.symbol(), "f");
}

//! The thread lanes, drawn from a plain model into ratatui's `TestBackend`.
//!
//! The capture is laid out so every column's contents are known by hand: ten
//! columns of ~100 ms over 0–999 ms, and the polled thread states placed
//! inside them.

mod support;

use crossterm::event::{KeyCode, KeyModifiers};
use flambe_app::{Action, Intent, Model, Phase};
use flambe_aquisition::RunState;
use flambe_aquisition::testing::Scripted;
use flambe_tui::Component;
use flambe_tui::lanes::{LanesAction, Props, ThreadLanes, View};
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};

use support::{apply, buffer, press, recorded, row};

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

/// Draw only the lanes, `width` wide: the label is `tid 259` plus a space, so
/// 18 leaves exactly ten columns of time.
fn draw(model: &Model, width: u16, height: u16) -> (Buffer, u16) {
    let mut view = View::default();
    let props = ThreadLanes::props(model);
    let drawn = buffer(width, height, |f, area| {
        ThreadLanes::render(&props, &mut view, f, area)
    });
    (drawn, view.columns)
}

/// The lane cells of row `y`, past the label.
fn cells(buffer: &Buffer, y: u16) -> Vec<&ratatui::buffer::Cell> {
    (8..18).map(|x| &buffer[(x, y)]).collect()
}

#[test]
fn each_column_shows_how_much_was_on_a_core_and_what_dominated() {
    let (buffer, columns) = draw(&frozen(), 18, 6);
    assert_eq!(columns, 10);
    // Row 0 is the title border.
    assert_eq!(row(&buffer, 1), "tid 259 █▓░▒     █");
    assert_eq!(row(&buffer, 2), "tid 515      ░    ");

    let fg: Vec<Color> = cells(&buffer, 1).iter().map(|c| c.fg).collect();
    assert_eq!(
        &fg[..4],
        // A tie goes to running; one in three running is mostly waiting.
        [Color::Green, Color::Green, Color::Blue, Color::Blue]
    );
    assert_eq!(cells(&buffer, 2)[5].fg, Color::Red, "uninterruptible");
}

#[test]
fn the_selection_is_marked_under_the_lanes_and_said_in_seconds() {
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
    let (buffer, _) = draw(&model, 18, 6);
    assert_eq!(row(&buffer, 4), "          <->     ");

    let lanes = cells(&buffer, 1);
    assert!(lanes[2..=4].iter().all(|c| c.bg == Color::DarkGray));
    assert_eq!(lanes[1].bg, Color::Reset);
    assert!(lanes[4].modifier.contains(Modifier::REVERSED), "the cursor");

    // Wide enough for the whole info line.
    let (buffer, _) = draw(&model, 80, 6);
    let info = row(&buffer, 5);
    assert!(info.contains("selected 0.200s"), "{info}");
}

#[test]
fn threads_that_do_not_fit_are_counted_not_dropped() {
    // Title, one lane row, ruler, info: room for one row, and it is spent
    // saying a lane is missing rather than silently showing half the threads.
    let (buffer, _) = draw(&frozen(), 18, 4);
    assert_eq!(row(&buffer, 1).trim_end(), "+2 more threads");
}

#[test]
fn without_a_capture_the_body_says_what_to_do() {
    let says = |phase| {
        let props = Props {
            phase,
            ..Props::default()
        };
        let mut view = View::default();
        let drawn = buffer(40, 3, |f, area| {
            ThreadLanes::render(&props, &mut view, f, area)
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

#[test]
fn arrows_move_by_a_column_of_the_last_draw_and_shift_selects() {
    let view = View { columns: 40 };
    let on =
        |code, modifiers| ThreadLanes::on_key(&Props::default(), &view, press(code, modifiers));
    let moved = |by, extend| {
        Some(LanesAction::Move {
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
        Some(LanesAction::ClearSelection)
    );
    assert_eq!(on(KeyCode::Char(' '), KeyModifiers::NONE), None);
}

#[test]
fn its_actions_are_the_cursor_intents() {
    assert_eq!(
        Intent::from(LanesAction::Move {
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
        Intent::from(LanesAction::ClearSelection),
        Intent::ClearSelection
    );
}

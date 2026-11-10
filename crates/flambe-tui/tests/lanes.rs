//! The thread lanes, drawn from a plain model into ratatui's `TestBackend`.
//!
//! The capture is laid out so every column's contents are known by hand: ten
//! columns of ~100 ms over 0–999 ms, and the samples placed inside them.

use flambe_app::{Action, Model, Target, reduce};
use flambe_aquisition::RunState;
use flambe_aquisition::testing::{BASE, Scripted, session_with};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};

const MS: u64 = 1_000_000;

fn at(thread: u32, ms: u64, state: RunState) -> Scripted {
    Scripted::SampleIn {
        thread,
        timestamp: ms * MS,
        frames: vec![BASE + 0x10],
        state,
    }
}

/// Idle over a frozen capture of two threads.
///
/// Thread 259, column by column: all running, half and half, all waiting, one
/// in three running, nothing at all, then one running sample in the last
/// column. Thread 515 has one uninterruptible sample in column 5.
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
    let mut session = session_with(script, 0);
    let target = Target {
        pid: session.pid(),
        backend: session.backend_info().clone(),
    };
    let id = session.start_capture().unwrap();
    let snapshot = session.poll().unwrap();
    let capture = session.freeze().unwrap();
    apply(
        Model::default(),
        [
            Action::Attach(session.pid()),
            Action::Attached(target),
            Action::ToggleRecording,
            Action::RecordingStarted(id),
            Action::CaptureAdvanced(snapshot),
            Action::ToggleRecording,
            Action::CaptureFrozen(capture),
        ],
    )
}

fn apply(model: Model, actions: impl IntoIterator<Item = Action>) -> Model {
    actions.into_iter().fold(model, |m, a| reduce(m, a).0)
}

/// Draw only the lanes, `width` wide: the label is `tid 259` plus a space, so
/// 18 leaves exactly ten columns of time.
fn draw(model: &Model, width: u16, height: u16) -> (Buffer, u16) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    let mut columns = 0;
    let capture = model.capture.clone().unwrap();
    terminal
        .draw(|f| columns = flambe_tui::lanes::draw(f, f.area(), model, &capture))
        .unwrap();
    (terminal.backend().buffer().clone(), columns)
}

fn row(buffer: &Buffer, y: u16) -> String {
    (0..buffer.area.width)
        .map(|x| buffer[(x, y)].symbol())
        .collect()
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

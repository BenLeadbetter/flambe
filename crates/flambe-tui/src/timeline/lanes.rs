//! The thread lanes: each thread's polled run state across the capture, one
//! row per thread, and a footer with the legend to their colours.
//!
//! A column where the thread was polled is drawn solid. One between two polls
//! is drawn as the state polled last before it, held, in a dim broken glyph
//! ([`HELD`]): extrapolated, not observed. Columns are this view's idea, so
//! the hold is worked out here, from the thread's polled states by time.
//!
//! The lanes are built at draw time
//! ([`Lanes::build`](flambe_acquisition::Lanes::build)), over the time the view
//! shows, on the flame chart's scale.

use ratatui::style::{Color, Style};

use flambe_acquisition as acquisition;

use crate::timeline::label;

/// Draw a lane per thread into `rows`: its label in the gutter, then its run
/// state across `track`'s columns, on `scale`. Returns `false`, drawing
/// nothing, when there is no room or nothing to draw.
pub fn draw(
    buffer: &mut ratatui::buffer::Buffer,
    rows: ratatui::layout::Rect,
    track: ratatui::layout::Rect,
    capture: &acquisition::Capture,
    scale: acquisition::TimeScale,
) -> bool {
    // A window over the scale's range, in as many columns, makes the
    // lanes' scale the same value as the chart's.
    let (from, to) = scale.range();
    let window = acquisition::Window::all().between(from, to);
    let Some(lanes) = acquisition::Lanes::build(capture, &window, scale.columns().min(track.width))
    else {
        return false;
    };
    // One row is kept back to say how many threads did not fit, rather
    // than letting them vanish off the bottom.
    let fits = usize::from(rows.height);
    let shown = if lanes.len() > fits {
        fits.saturating_sub(1)
    } else {
        lanes.len()
    };
    // A column is kept between a label and the track.
    let room = track.x.saturating_sub(rows.x).saturating_sub(1);
    for (row, lane) in lanes.lanes().take(shown).enumerate() {
        let y = rows.y + row as u16;
        buffer.set_string(
            rows.x,
            y,
            label(capture, lane.thread, room),
            Style::default(),
        );
        let states = capture.states().thread(lane.thread);
        for (x, column) in (track.x..).zip(columns(lane, states, lanes.scale())) {
            buffer[(x, y)]
                .set_symbol(column_glyph(column))
                .set_style(column_style(column));
        }
    }
    if shown < lanes.len() {
        buffer.set_string(
            rows.x,
            rows.y + shown as u16,
            format!("+{} more threads", lanes.len() - shown),
            Style::default().dim(),
        );
    }
    true
}

/// The glyph of a column where the thread was not polled, in the colour of
/// the state held across it.
pub const HELD: &str = "╌";

/// What one column of a lane shows.
#[derive(Debug, Clone, Copy)]
enum Column<'a> {
    /// The thread was polled in the column.
    Polled(&'a acquisition::Bucket),
    /// The thread was not polled in the column, but was before and after it:
    /// the state polled last before it, held until the next poll.
    Held(acquisition::RunState),
    /// Nothing to show: no poll in the column, and none before or none after.
    Blank,
}

/// Each column of `lane`, left to right: its bucket where the thread was
/// polled, and otherwise the state held across it, from `states`, the
/// thread's polled states.
fn columns<'a>(
    lane: &'a acquisition::Lane,
    states: Option<&'a acquisition::StateRow>,
    scale: acquisition::TimeScale,
) -> impl Iterator<Item = Column<'a>> {
    // NOTE: no poll falls in a run of empty columns, so one state is held
    // across the whole run. It is looked up once, at the run's first column.
    let mut run: Option<Option<acquisition::RunState>> = None;
    (0u16..)
        .zip(lane.buckets.iter())
        .map(move |(column, bucket)| {
            if !bucket.is_empty() {
                run = None;
                return Column::Polled(bucket);
            }
            let held = *run.get_or_insert_with(|| held(states?, scale.start_of(column)));
            held.map_or(Column::Blank, Column::Held)
        })
}

/// The state held at `at`: the one polled last before it, if the thread is
/// polled again at or after it.
fn held(states: &acquisition::StateRow, at: acquisition::Nanos) -> Option<acquisition::RunState> {
    let before = states.before(at)?;
    states.from(at).next()?;
    Some(before.state)
}

/// A column's glyph: how much of it was on a core where the thread was
/// polled, [`HELD`] where a state is held across it, and blank otherwise.
fn column_glyph(column: Column<'_>) -> &'static str {
    match column {
        Column::Polled(bucket) => glyph(bucket),
        Column::Held(_) => HELD,
        Column::Blank => " ",
    }
}

/// How much of a column was on a core, as a glyph: solid for all of it, light
/// shade for none of it, blank for no evidence at all.
pub fn glyph(bucket: &acquisition::Bucket) -> &'static str {
    match bucket.on_cpu() {
        None => " ",
        Some(f) if f >= 1.0 => "█",
        Some(f) if f >= 0.5 => "▓",
        Some(f) if f > 0.0 => "▒",
        Some(_) => "░",
    }
}

/// What the glyphs and colours of a lane mean, for the lanes' footer.
pub fn legend() -> ratatui::text::Line<'static> {
    use ratatui::style::Stylize;

    let mut spans = Vec::new();
    for (glyph, state, name) in [
        ("█", acquisition::RunState::Running, "running"),
        ("░", acquisition::RunState::Waiting, "waiting"),
        ("░", acquisition::RunState::Uninterruptible, "blocked"),
        ("▓", acquisition::RunState::Running, "mixed"),
    ] {
        if !spans.is_empty() {
            spans.push(ratatui::text::Span::raw("  "));
        }
        spans.push(ratatui::text::Span::styled(
            glyph,
            Style::default().fg(state_color(state)),
        ));
        spans.push(ratatui::text::Span::raw(format!(" {name}")).dim());
    }
    spans.push(ratatui::text::Span::raw("  "));
    spans.push(ratatui::text::Span::styled(
        HELD,
        held_style(acquisition::RunState::Running),
    ));
    spans.push(ratatui::text::Span::raw(" held").dim());
    ratatui::text::Line::from(spans).right_aligned()
}

/// What a column was mostly doing, as a colour.
pub fn state_color(state: acquisition::RunState) -> Color {
    match state {
        acquisition::RunState::Running => Color::Green,
        acquisition::RunState::Waiting => Color::Blue,
        acquisition::RunState::Uninterruptible => Color::Red,
        acquisition::RunState::Halted => Color::Magenta,
        acquisition::RunState::Unknown => Color::DarkGray,
    }
}

/// A column's style: its dominant state's colour where the thread was
/// polled, and the held state's, dimmed, where it was not.
fn column_style(column: Column<'_>) -> Style {
    match column {
        Column::Polled(bucket) => bucket_style(bucket),
        Column::Held(state) => held_style(state),
        Column::Blank => Style::default(),
    }
}

/// The style of a column across which `state` is held.
fn held_style(state: acquisition::RunState) -> Style {
    Style::default().fg(state_color(state)).dim()
}

fn bucket_style(bucket: &acquisition::Bucket) -> Style {
    bucket
        .dominant()
        .map_or_else(Style::default, |s| Style::default().fg(state_color(s)))
}

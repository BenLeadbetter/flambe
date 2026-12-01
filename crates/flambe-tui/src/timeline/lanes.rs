//! The thread lanes: each thread's polled run state across the capture, one
//! row per thread, and a footer with the legend to their colours.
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
        for (column, bucket) in lane.buckets.iter().enumerate() {
            buffer[(track.x + column as u16, y)]
                .set_symbol(glyph(bucket))
                .set_style(bucket_style(bucket));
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

fn bucket_style(bucket: &acquisition::Bucket) -> Style {
    bucket
        .dominant()
        .map_or_else(Style::default, |s| Style::default().fg(state_color(s)))
}

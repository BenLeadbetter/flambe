//! The thread lanes: each thread's polled run state across the capture, one
//! row per thread.
//!
//! The lanes are built at draw time
//! ([`Lanes::build`](flambe_aquisition::Lanes::build)), always over the whole
//! capture.

use flambe_aquisition::{Bucket, Capture, Lanes, RunState, ThreadId, Window};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

use super::MAX_LABEL;

/// Draw a lane per thread into `rows`: its label in the gutter, then its run
/// state across `track`'s columns. Returns `false`, drawing nothing, when
/// there is no room or nothing to draw.
pub fn draw(buffer: &mut Buffer, rows: Rect, track: Rect, capture: &Capture) -> bool {
    let Some(lanes) = Lanes::build(capture, &Window::all(), track.width) else {
        return false;
    };
    // NOTE: one row is kept back to say how many threads did not fit, rather
    // than letting them vanish off the bottom.
    let fits = usize::from(rows.height);
    let shown = if lanes.len() > fits {
        fits.saturating_sub(1)
    } else {
        lanes.len()
    };
    for (row, lane) in lanes.lanes().take(shown).enumerate() {
        let y = rows.y + row as u16;
        buffer.set_string(rows.x, y, label(capture, lane.thread), Style::default());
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

/// The thread's name if the capture has one, otherwise its id.
fn label(capture: &Capture, id: ThreadId) -> String {
    let name = capture
        .thread(id)
        .and_then(|t| t.name)
        .and_then(|sym| capture.string(sym))
        .map_or_else(|| format!("tid {id}"), str::to_string);
    name.chars().take(usize::from(MAX_LABEL)).collect()
}

/// How much of a column was on a core, as a glyph: solid for all of it, light
/// shade for none of it, blank for no evidence at all.
pub fn glyph(bucket: &Bucket) -> &'static str {
    match bucket.on_cpu() {
        None => " ",
        Some(f) if f >= 1.0 => "█",
        Some(f) if f >= 0.5 => "▓",
        Some(f) if f > 0.0 => "▒",
        Some(_) => "░",
    }
}

/// What a column was mostly doing, as a colour.
pub fn state_color(state: RunState) -> Color {
    match state {
        RunState::Running => Color::Green,
        RunState::Waiting => Color::Blue,
        RunState::Uninterruptible => Color::Red,
        RunState::Halted => Color::Magenta,
        RunState::Unknown => Color::DarkGray,
    }
}

fn bucket_style(bucket: &Bucket) -> Style {
    bucket
        .dominant()
        .map_or_else(Style::default, |s| Style::default().fg(state_color(s)))
}

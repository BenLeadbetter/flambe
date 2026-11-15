//! The time axis, under the flame graph: a row that spans the selected
//! call's columns, then what it is and when (or how much time a column is),
//! and the lanes' legend. Its bottom border closes the timeline against the
//! footer, and is the timeline's scrollbar.

use std::time::Duration;

use flambe_app::viewport::Resolved;
use flambe_aquisition::{Nanos, RunState, TimeScale};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use super::lanes::state_color;
use super::{Props, columns_of, label};

/// Rows the axis takes: the ruler, the info line and the bottom border.
pub const HEIGHT: u16 = 3;

/// Draw the axis into `area`, its ruler across `track`'s columns. Without a
/// scale there is nothing to point at, so only the border is drawn.
pub fn draw(
    frame: &mut Frame,
    area: Rect,
    track: Rect,
    props: &Props,
    scale: Option<TimeScale>,
    resolved: Option<Resolved>,
) {
    let block = Block::default().borders(Borders::BOTTOM);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let (Some(scale), Some(resolved), Some((origin, _))) = (scale, resolved, props.span()) else {
        return;
    };
    let [row, info] = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(inner);
    ruler(
        frame.buffer_mut(),
        Rect {
            y: row.y,
            height: 1,
            ..track
        },
        props,
        scale,
    );
    frame.render_widget(
        Paragraph::new(info_line(props, origin, resolved.per_column)),
        info,
    );
}

/// `<---->` under the selected call's columns, or `|` when it fits in one.
fn ruler(buffer: &mut Buffer, area: Rect, props: &Props, scale: TimeScale) {
    let Some((from, to)) = props
        .selected_call()
        .and_then(|(_, slot)| columns_of(scale, slot))
    else {
        return;
    };
    let mut put = |column: u16, symbol: &str| {
        if column < area.width {
            buffer[(area.x + column, area.y)].set_symbol(symbol);
        }
    };
    if from == to {
        put(from, "|");
    } else {
        (from + 1..to).for_each(|c| put(c, "-"));
        put(from, "<");
        put(to, ">");
    }
}

/// The selected call: its function, its thread, and when it ran in seconds
/// from `origin`, the start of the capture. Or, with none, how much time a
/// column is, and `[follow]` while the view follows the newest time. Then the
/// lanes' legend.
pub fn info_line(props: &Props, origin: Nanos, per_column: Duration) -> Line<'static> {
    // NOTE: calls are often microseconds long, so their times are said to the
    // microsecond and their length in whatever unit keeps it readable.
    let precise = |t: Nanos| format!("{:.6}s", t.saturating_sub(origin) as f64 / 1e9);
    let place = match props.selected_call() {
        Some((capture, slot)) => {
            // NOTE: a half-seen call's open end is the clock's extreme; it is
            // said as the capture's edge, which is as far as it was seen.
            let (first, last) = capture.span().unwrap_or((origin, origin));
            let (start, end) = (slot.start.max(first), slot.end.min(last));
            let thread = props
                .selected
                .map_or_else(String::new, |call| label(capture, call.thread));
            format!(
                "{} on {thread}: {}{} – {}{} ({})",
                capture.function_name(slot.func),
                if slot.open.left { "≤" } else { "" },
                precise(start),
                if slot.open.right { "≥" } else { "" },
                precise(end),
                duration(end.saturating_sub(start)),
            )
        }
        None => format!(
            "one column is {}{}",
            duration(per_column.as_nanos() as u64),
            if props.following() { "  [follow]" } else { "" }
        ),
    };
    // NOTE: a long description pushes the legend along rather than running
    // into it.
    let mut spans = vec![Span::raw(format!("{place:<42}  "))];
    for (glyph, state, name) in [
        ("█", RunState::Running, "running "),
        ("░", RunState::Waiting, "waiting "),
        ("░", RunState::Uninterruptible, "blocked "),
        ("▓", RunState::Running, "mixed"),
    ] {
        spans.push(Span::styled(glyph, Style::default().fg(state_color(state))));
        spans.push(Span::raw(format!(" {name} ")).dim());
    }
    Line::from(spans)
}

/// A length of time in the largest unit that leaves it at least one.
///
/// ```
/// use flambe_tui::timeline::axis::duration;
///
/// assert_eq!(duration(850), "850 ns");
/// assert_eq!(duration(4_300), "4.3 µs");
/// assert_eq!(duration(200_000_000), "200.0 ms");
/// assert_eq!(duration(2_500_000_000), "2.500 s");
/// ```
pub fn duration(nanos: u64) -> String {
    let n = nanos as f64;
    match nanos {
        0..1_000 => format!("{nanos} ns"),
        1_000..1_000_000 => format!("{:.1} µs", n / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} ms", n / 1e6),
        _ => format!("{:.3} s", n / 1e9),
    }
}

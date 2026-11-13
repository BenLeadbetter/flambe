//! The time axis, under the flame graph: a row that points up at the cursor
//! or spans the selection, then what they are in seconds and the lanes'
//! legend. Its bottom border closes the timeline against the footer.

use flambe_aquisition::{Nanos, RunState, TimeScale};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use super::Props;
use super::lanes::state_color;

/// Rows the axis takes: the ruler, the info line and the bottom border.
pub const HEIGHT: u16 = 3;

/// Draw the axis into `area`, its ruler across `track`'s columns. Without a
/// scale there is nothing to point at, so only the border is drawn.
pub fn draw(frame: &mut Frame, area: Rect, track: Rect, props: &Props, scale: Option<TimeScale>) {
    let block = Block::default().borders(Borders::BOTTOM);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let (Some(scale), Some((origin, _))) = (scale, props.span()) else {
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
    frame.render_widget(Paragraph::new(info_line(props, origin, scale)), info);
}

/// `<---->` under the selected columns, or `^` under the cursor when nothing
/// is selected.
fn ruler(buffer: &mut Buffer, area: Rect, props: &Props, scale: TimeScale) {
    let selected = props
        .window
        .range()
        .map(|(from, to)| (scale.column_of(from), scale.column_of(to)));
    let cursor = props.cursor.map(|at| scale.column_of(at));
    let mut put = |column: u16, symbol: &str| {
        if column < area.width {
            buffer[(area.x + column, area.y)].set_symbol(symbol);
        }
    };
    match (selected, cursor) {
        (Some((from, to)), _) if from == to => put(from, "|"),
        (Some((from, to)), _) => {
            (from + 1..to).for_each(|c| put(c, "-"));
            put(from, "<");
            put(to, ">");
        }
        (None, Some(column)) => put(column, "^"),
        (None, None) => {}
    }
}

/// What is selected, in seconds from `origin`, the start of the capture, then
/// the lanes' legend.
pub fn info_line(props: &Props, origin: Nanos, scale: TimeScale) -> Line<'static> {
    let at = |t: Nanos| seconds(t.saturating_sub(origin));
    let place = match (props.window.range(), props.cursor) {
        (Some((from, to)), _) => format!(
            "selected {} – {} ({})",
            at(from),
            at(to),
            seconds(to - from + 1)
        ),
        (None, Some(cursor)) => format!(
            "cursor at {}   one column is {}",
            at(cursor),
            seconds(scale.end_of(0) - scale.start_of(0) + 1)
        ),
        (None, None) if props.phase.is_recording() => String::new(),
        (None, None) => "whole capture".to_string(),
    };
    let mut spans = vec![Span::raw(format!("{place:<44}"))];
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

fn seconds(nanos: u64) -> String {
    format!("{:.3}s", nanos as f64 / 1e9)
}

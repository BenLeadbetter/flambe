//! The time axis, under the flame graph: a row that spans the selected
//! call's columns, then the timeline's title and how much time a column is.
//! What the selected call is and when it ran is the inspector's to say. Its
//! bottom border closes the timeline against the footer, and is the
//! timeline's scrollbar.

use std::time::Duration;

use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use flambe_acquisition as acquisition;
use flambe_app as app;

use crate::timeline::{FOCUS, Props, columns_of};

/// The timeline's title, with the key that focuses it, as each tab's title
/// in the tab bar has.
pub const TITLE: &str = "[T] Timeline";

/// Rows the axis takes: the ruler, the info line and the bottom border.
pub const HEIGHT: u16 = 3;

/// Draw the axis into `area`, its ruler across `track`'s columns. Without a
/// scale there is nothing to point at, so only the title and the border are
/// drawn.
pub fn draw(
    frame: &mut ratatui::Frame,
    area: Rect,
    track: Rect,
    props: &Props,
    scale: Option<acquisition::TimeScale>,
    resolved: Option<app::viewport::Resolved>,
) {
    let block = ratatui::widgets::Block::default().borders(ratatui::widgets::Borders::BOTTOM);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let [row, info] = ratatui::layout::Layout::vertical([
        ratatui::layout::Constraint::Length(1),
        ratatui::layout::Constraint::Length(1),
    ])
    .areas(inner);
    let (Some(scale), Some(resolved)) = (scale, resolved) else {
        frame.render_widget(
            ratatui::widgets::Paragraph::new(info_line(props, None)),
            info,
        );
        return;
    };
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
        ratatui::widgets::Paragraph::new(info_line(props, Some(resolved.per_column))),
        info,
    );
}

/// `<---->` under the selected call's columns, or `|` when it fits in one.
fn ruler(
    buffer: &mut ratatui::buffer::Buffer,
    area: Rect,
    props: &Props,
    scale: acquisition::TimeScale,
) {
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

/// The timeline's title, then how much time a column is, and `[follow]`
/// while the view follows the newest time.
pub fn info_line(props: &Props, per_column: Option<Duration>) -> ratatui::text::Line<'static> {
    let mut line = ratatui::text::Line::from(ratatui::text::Span::styled(
        TITLE,
        title_style(props.focused),
    ));
    if let Some(per_column) = per_column {
        line.push_span(format!(
            "  one column is {}{}",
            duration(per_column.as_nanos() as u64),
            if props.following() { "  [follow]" } else { "" }
        ));
    }
    line
}

/// The title: bold, and in the focus colour while the timeline has the keys,
/// as the shown tab's title is.
fn title_style(focused: bool) -> Style {
    let style = Style::default().add_modifier(Modifier::BOLD);
    if focused { style.fg(FOCUS) } else { style }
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

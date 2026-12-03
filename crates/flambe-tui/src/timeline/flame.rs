//! The flame chart: the capture's instrumented calls, where they ran, on the
//! lanes' time scale.
//!
//! One band per thread that made calls, labelled in the gutter as its lane
//! is, and a row per depth of nesting (docs/design.md, Q19). Only
//! instrumented calls are drawn. A blank cell under a call is time it spent in
//! code nobody instrumented, not the call's own work, and the title says so.
//!
//! - A call `[name]`, on a colour of its own function's.
//! - Cut by the capture: `‹` where it began before, `›` where it had not
//!   returned (docs/design.md, Q18).
//! - [`DENSE`]: calls too short to cross a column. Zoom is the way in.

use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::Line;

use flambe_acquisition as acquisition;

use crate::timeline::{Placed, Props, label};

pub const TITLE: &str = "Flame chart (instrumented) · blank under a call = not instrumented";

/// A column holding calls that start and end inside it.
pub const DENSE: &str = "┇";

/// Function colours: warm, and distinct enough side by side.
const PALETTE: [u8; 8] = [208, 172, 214, 166, 178, 202, 136, 220];

/// The background a function's calls are drawn on, the same everywhere.
///
/// NOTE: by the function's name, not its id (issue #42). A generic function
/// can be compiled into a binary more than once, and its copies are distinct
/// functions with distinct ids but the same name: by name, the chart shows
/// them as the one function they read as. And an id is the capture's own, so
/// a colour by id could change from one capture to the next.
pub fn color_of(capture: &acquisition::Capture, func: acquisition::FuncId) -> Color {
    let index = fnv1a(capture.function_name(func).as_bytes()) as usize % PALETTE.len();
    Color::Indexed(PALETTE[index])
}

/// The 64-bit FNV-1a hash of `bytes`: fixed for good, unlike `std`'s hasher,
/// so a function keeps its colour from one build of Flambé to the next.
fn fnv1a(bytes: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    bytes.iter().fold(OFFSET, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(PRIME)
    })
}

/// Draw the flame chart into `area`, its calls across `track`'s columns on
/// `scale` and its labels in the gutter to the left of them. Returns where its
/// bands went, top to bottom.
pub fn draw(
    frame: &mut ratatui::Frame,
    area: Rect,
    track: Rect,
    props: &Props,
    scale: Option<acquisition::TimeScale>,
) -> Vec<Placed> {
    use ratatui::style::Stylize;

    let chart = match (&props.capture, scale) {
        (Some(capture), Some(scale)) if props.attached() && !capture.calls().is_empty() => Some((
            capture,
            acquisition::FlameChart::build(capture, &acquisition::Window::all(), scale),
        )),
        _ => None,
    };
    let Some((capture, chart)) = chart else {
        frame.render_widget(ratatui::widgets::Paragraph::new(empty(props)), area);
        return Vec::new();
    };
    if area.height == 0 {
        return Vec::new();
    }
    frame.render_widget(
        ratatui::widgets::Paragraph::new(Line::from(TITLE).bold()),
        area,
    );
    let rows = Rect {
        y: area.y + 1,
        height: area.height - 1,
        ..area
    };
    let track = Rect {
        y: rows.y,
        height: rows.height,
        ..track
    };
    bands(frame.buffer_mut(), rows, track, capture, &chart)
}

/// What the slot says when there is no chart to draw.
fn empty(props: &Props) -> Vec<Line<'static>> {
    use ratatui::style::Stylize;

    let mut lines = vec![Line::from(TITLE).bold()];
    if !props.attached() {
        lines.push(Line::from("Not attached.").dim());
    } else if props.instrumented + props.pending == 0 {
        lines.push(Line::from("Nothing instrumented, so nothing to draw."));
        lines.push(Line::from("Choose functions in Symbols: [/] filter, [i] instrument.").dim());
    } else {
        let functions = |n: usize| if n == 1 { "function" } else { "functions" };
        let mut said = format!(
            "{} {} instrumented",
            props.instrumented,
            functions(props.instrumented)
        );
        if props.pending > 0 {
            said.push_str(&format!(", {} changing", props.pending));
        }
        lines.push(Line::from(said));
        lines.push(match &props.capture {
            Some(_) => Line::from("No calls in this capture.").dim(),
            None => Line::from("Press space to record.").dim(),
        });
    }
    lines
}

/// Draw the bands top-down into `area`.
///
/// When they do not all fit, a band that is not the last keeps a row back for
/// the next, and the last row says how many threads did not fit. A band cut
/// short says in its gutter how many depths are hidden: `+k deeper` on its
/// last row, or `+k` after its label when it has only the one.
fn bands(
    buffer: &mut ratatui::buffer::Buffer,
    area: Rect,
    track: Rect,
    capture: &acquisition::Capture,
    chart: &acquisition::FlameChart,
) -> Vec<Placed> {
    // A column is kept between a label and the track.
    let width = track.x.saturating_sub(area.x).saturating_sub(1);
    let total = chart.len();
    let mut y = area.y;
    let mut placed = Vec::new();
    for (index, band) in chart.bands().enumerate() {
        let remaining = area.bottom() - y;
        let more = index + 1 < total;
        if remaining == 0 {
            break;
        }
        if remaining == 1 && more {
            buffer.set_string(
                area.x,
                y,
                format!("+{} more threads", total - index),
                Style::default().dim(),
            );
            break;
        }
        let depth = band.rows.len() as u16;
        let room = if more { remaining - 1 } else { remaining };
        let shown = depth.min(room);
        let hidden = depth - shown;

        for (d, row) in band.rows.iter().take(usize::from(shown)).enumerate() {
            let at = y + d as u16;
            let last = d as u16 + 1 == shown;
            let cut = (hidden > 0 && last).then_some(hidden);
            let text = gutter_text(capture, band.thread, width, d, cut);
            let style = if d == 0 {
                Style::default()
            } else {
                Style::default().dim()
            };
            buffer.set_string(area.x, at, text, style);
            spans(buffer, track, at, capture, &row.spans);
        }
        placed.push(Placed {
            thread: band.thread,
            y,
            shown,
        });
        y += shown;
    }
    placed
}

/// Draw one row's spans: the dense runs first, then the calls over them.
fn spans(
    buffer: &mut ratatui::buffer::Buffer,
    track: Rect,
    y: u16,
    capture: &acquisition::Capture,
    spans: &rpds::VectorSync<acquisition::Span>,
) {
    let x = |column: u16| track.x + column;
    let fits = |column: u16| column < track.width;
    for span in spans {
        if let acquisition::Span::Dense { from, to, .. } = *span {
            for column in (from..=to).filter(|&c| fits(c)) {
                buffer[(x(column), y)].set_symbol(DENSE).set_style(
                    Style::default()
                        .fg(Color::Gray)
                        .add_modifier(ratatui::style::Modifier::DIM),
                );
            }
        }
    }
    for span in spans {
        let acquisition::Span::Call {
            func,
            from,
            to,
            open,
            clipped,
        } = *span
        else {
            continue;
        };
        let glyphs = call_glyphs(capture, func, usize::from(to - from) + 1, open, clipped);
        let style = Style::default()
            .fg(Color::Black)
            .bg(color_of(capture, func));
        for (column, glyph) in (from..=to).zip(glyphs).filter(|&(c, _)| fits(c)) {
            buffer[(x(column), y)]
                .set_symbol(glyph.encode_utf8(&mut [0; 4]))
                .set_style(style);
        }
    }
}

/// What the gutter says beside row `d` of `thread`'s band: the thread's label
/// on its first row, and on the last row shown, how many depths are `hidden`
/// below it.
fn gutter_text(
    capture: &acquisition::Capture,
    thread: acquisition::ThreadId,
    width: u16,
    d: usize,
    hidden: Option<u16>,
) -> String {
    match (d, hidden) {
        (0, None) => label(capture, thread, width),
        // A band cut to a single row shares it with its label, so the note is
        // short enough to leave a `tid N` whole.
        (0, Some(hidden)) => {
            let note = format!(" +{hidden}");
            let left = width.saturating_sub(note.len() as u16);
            format!("{}{note}", label(capture, thread, left))
        }
        (_, Some(hidden)) => format!("+{hidden} deeper"),
        (_, None) => String::new(),
    }
}

/// The glyphs of a call `width` columns wide: its name between brackets, or
/// the brackets alone when it is too narrow for a name.
///
/// An end the capture did not see is `‹` or `›`. An end the view cuts off has
/// no bracket: the name runs to the edge, as the call runs on past it.
fn call_glyphs(
    capture: &acquisition::Capture,
    func: acquisition::FuncId,
    width: usize,
    open: acquisition::Open,
    clipped: acquisition::Open,
) -> Vec<char> {
    let end = |open: bool, clipped: bool, glyph| match (open, clipped) {
        (true, _) => Some(if glyph == '[' { '‹' } else { '›' }),
        (false, true) => None,
        (false, false) => Some(glyph),
    };
    let (left, right) = (
        end(open.left, clipped.left, '['),
        end(open.right, clipped.right, ']'),
    );
    match (width, left, right) {
        (1, Some('‹'), _) => vec!['‹'],
        (1, _, Some('›')) => vec!['›'],
        (1, _, _) => vec![' '],
        _ => {
            let inside = width - usize::from(left.is_some()) - usize::from(right.is_some());
            let name = capture
                .function_name(func)
                .chars()
                .chain(std::iter::repeat(' '));
            left.into_iter()
                .chain(name.take(inside))
                .chain(right)
                .collect()
        }
    }
}

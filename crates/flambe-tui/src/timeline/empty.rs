//! The timeline with nothing to draw: Flambé's logo, centred under the lanes'
//! title in [`LOGO_COLOR`], over one line saying what to do next.
//!
//! It takes the place of the lanes and the flame chart, footers and all, until
//! a capture has something in it. When the logo does not fit, the line is
//! drawn alone.

use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

use flambe_app as app;

use app::Phase;

use crate::timeline::Props;

pub const LOGO: &str = include_str!("../../../../logo");
pub const LOGO_COLOR: Color = Color::DarkGray;
const SPACING: u16 = 1;

/// Draw the logo and the hint centred in `area`.
pub fn draw(frame: &mut ratatui::Frame, area: Rect, props: &Props) {
    let (width, height) = logo_size();
    let whole = height + SPACING + 1;
    let fits = width <= area.width && whole <= area.height;
    let shown = if fits { whole } else { 1 };
    let top = area.y + area.height.saturating_sub(shown) / 2;
    if fits {
        draw_logo(frame.buffer_mut(), area, top, width);
    }
    let hint = Rect {
        y: (top + shown - 1).min(area.bottom().saturating_sub(1)),
        height: area.height.min(1),
        ..area
    };
    frame.render_widget(ratatui::text::Line::from(hint_text(props)).centered(), hint);
}

/// The logo's widest line, and how many lines it has.
fn logo_size() -> (u16, u16) {
    let width = LOGO.lines().map(|l| l.chars().count()).max().unwrap_or(0);
    (width as u16, LOGO.lines().count() as u16)
}

/// Draw the logo from row `top`, its block of lines centred across `area`.
///
/// NOTE: the lines are placed as a block, not each centred on its own, so the
/// letters stay lined up.
fn draw_logo(buffer: &mut ratatui::buffer::Buffer, area: Rect, top: u16, width: u16) {
    let x = area.x + (area.width - width) / 2;
    let style = Style::default().fg(LOGO_COLOR);
    for (y, line) in (top..).zip(LOGO.lines()) {
        buffer.set_string(x, y, line, style);
    }
}

/// What to do next: choose functions when there are none to record, or else
/// what the lanes are waiting for.
fn hint_text(props: &Props) -> String {
    match props.phase {
        Phase::Idle if props.instrumented + props.pending == 0 => {
            "Nothing instrumented. Choose functions in Symbols: [/] filter, [i] instrument."
                .to_string()
        }
        _ => waiting(props),
    }
}

/// Why there are no lanes to draw.
fn waiting(props: &Props) -> String {
    match (&props.capture, props.phase) {
        (_, Phase::Detached) => "Not attached.".to_string(),
        (_, Phase::Launching) => "Launching…".to_string(),
        (None, Phase::Exited { .. }) => "The program exited.".to_string(),
        (Some(c), Phase::Exited { .. }) => {
            format!("Capture {} is empty. Press space to run it again.", c.id())
        }
        (None, Phase::Idle) => "Press space to record.".to_string(),
        (Some(c), Phase::Recording { .. }) => format!("Recording capture {}…", c.id()),
        (Some(c), _) => format!(
            "Capture {} is empty. Press space to record another.",
            c.id()
        ),
        (None, _) => String::new(),
    }
}

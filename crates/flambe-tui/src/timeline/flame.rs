//! Where the flame graph of instrumented calls will be (M3 slice 4). Until
//! then, how much is instrumented and how many calls the capture holds, so
//! that pressing `i` visibly does something.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use super::Props;

/// Draw the flame graph's slot into `area`.
pub fn draw(frame: &mut Frame, area: Rect, props: &Props) {
    let mut lines = vec![Line::from("Flame graph (instrumented)").bold()];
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
            Some(c) => Line::from(format!(
                "{} calls in this capture",
                c.counts().function_enters
            )),
            None => Line::from("Press space to record.").dim(),
        });
        lines.push(Line::from("The flame graph arrives in M3 slice 4.").dim());
    }
    frame.render_widget(Paragraph::new(lines), area);
}

//! The inspector, above the symbol browser: what the selected call is, when
//! it ran, and the thread it ran on, with room for the whole of a long
//! function or thread name that the timeline cuts short.
//!
//! It takes no keys and never has the focus: it follows the selection the
//! timeline makes.

use std::sync::Arc;

use ratatui::text::Line;

use crate::{
    component::{Component, NoAction},
    timeline::axis::duration,
};

pub struct Inspector;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Props {
    pub capture: Option<Arc<flambe_aquisition::Capture>>,
    /// The selected call.
    pub selected: Option<flambe_aquisition::CallRef>,
}

impl Props {
    /// The selected call, with the capture it is in.
    pub fn selected_call(
        &self,
    ) -> Option<(
        &flambe_aquisition::Capture,
        flambe_aquisition::CallRef,
        flambe_aquisition::Slot,
    )> {
        let capture = self.capture.as_deref()?;
        let call = self.selected?;
        Some((capture, call, *capture.calls().call(call)?))
    }
}

impl Component for Inspector {
    type Props = Props;
    type Action = NoAction;
    type View = ();
    type Key = ();

    fn props(model: &flambe_app::Model) -> Props {
        Props {
            capture: model.capture.clone(),
            selected: model.selected,
        }
    }

    fn key(_: &Props) {}

    fn on_key(_: &Props, _: &(), _: crossterm::event::KeyEvent) -> Option<NoAction> {
        None
    }

    fn render(props: &Props, _: &mut (), frame: &mut ratatui::Frame, area: ratatui::layout::Rect) {
        let block = ratatui::widgets::Block::default()
            .borders(ratatui::widgets::Borders::ALL)
            .title(" Inspector ");
        let paragraph = ratatui::widgets::Paragraph::new(lines(props))
            .block(block)
            .wrap(ratatui::widgets::Wrap { trim: false });
        frame.render_widget(paragraph, area);
    }
}

/// What the inspector says: the call, then its thread, or that there is no
/// call selected.
pub fn lines(props: &Props) -> Vec<Line<'static>> {
    use ratatui::style::Stylize;

    let Some((capture, call, slot)) = props.selected_call() else {
        return vec![Line::from("No call selected.").dim()];
    };
    let (start, end) = when(capture, slot);
    let thread = capture.thread(call.thread);
    let name = thread
        .and_then(|t| t.name)
        .and_then(|sym| capture.string(sym));
    let mut lines = vec![
        Line::from("Call").bold(),
        Line::from(capture.function_name(slot.func).to_string()),
        Line::from(format!("{start} – {end}")),
        Line::from(duration(span(capture, slot))).dim(),
        Line::from(""),
        Line::from("Thread").bold(),
    ];
    if let Some(name) = name {
        lines.push(Line::from(name.to_string()));
    }
    let mut id = format!("tid {}", call.thread);
    if thread.is_some_and(|t| t.is_agent) {
        id.push_str(" · agent thread");
    }
    lines.push(Line::from(id).dim());
    lines
}

/// When a call began and ended, in seconds from the start of the capture to
/// the microsecond. A half-seen call's open end is the capture's edge, as far
/// as it was seen: `≤` where it began before the capture, `≥` where it had
/// not returned.
pub fn when(
    capture: &flambe_aquisition::Capture,
    slot: flambe_aquisition::Slot,
) -> (String, String) {
    let (first, _) = capture.span().unwrap_or_default();
    let (start, end) = seen(capture, slot);
    // Calls are often microseconds long, so their times are said to the
    // microsecond.
    let precise =
        |t: flambe_aquisition::Nanos| format!("{:.6}s", t.saturating_sub(first) as f64 / 1e9);
    (
        format!(
            "{}{}",
            if slot.open.left { "≤" } else { "" },
            precise(start)
        ),
        format!("{}{}", if slot.open.right { "≥" } else { "" }, precise(end)),
    )
}

/// How long a call ran, as far as it was seen.
fn span(
    capture: &flambe_aquisition::Capture,
    slot: flambe_aquisition::Slot,
) -> flambe_aquisition::Nanos {
    let (start, end) = seen(capture, slot);
    end.saturating_sub(start)
}

/// A call's start and end, clamped to the capture: a half-seen call's open
/// end is the clock's extreme.
fn seen(
    capture: &flambe_aquisition::Capture,
    slot: flambe_aquisition::Slot,
) -> (flambe_aquisition::Nanos, flambe_aquisition::Nanos) {
    let (first, last) = capture.span().unwrap_or((slot.start, slot.end));
    (slot.start.max(first), slot.end.min(last))
}

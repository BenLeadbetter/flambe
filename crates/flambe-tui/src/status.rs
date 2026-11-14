//! The status line, in the footer above the key bar: the process, whether it
//! is recording, and what the capture holds.

use std::sync::Arc;

use crossterm::event::KeyEvent;
use flambe_app::{Model, Phase, Target};
use flambe_aquisition::Capture;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::component::{Component, NoAction};

pub struct StatusLine;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Props {
    pub phase: Phase,
    pub target: Option<Target>,
    pub capture: Option<Arc<Capture>>,
}

impl Component for StatusLine {
    type Props = Props;
    type Action = NoAction;
    type View = ();
    type Key = ();

    fn props(model: &Model) -> Props {
        Props {
            phase: model.phase,
            target: model.target.clone(),
            capture: model.capture.clone(),
        }
    }

    fn key(_: &Self::Props) {}

    fn on_key(_: &Props, _: &(), _: KeyEvent) -> Option<NoAction> {
        None
    }

    fn render(props: &Props, _: &mut (), frame: &mut Frame, area: Rect) {
        frame.render_widget(Paragraph::new(line(props)), area);
    }
}

/// The status, then the dropped-events warning if there is one.
pub fn line(props: &Props) -> Line<'static> {
    let process = match (&props.target, props.phase) {
        (Some(t), _) => format!("Process: {} ({})", t.pid, t.backend.name),
        (None, Phase::Attaching { pid }) => format!("Process: attaching to {pid}…"),
        (None, _) => "Process: none".to_string(),
    };
    let recording = match props.phase {
        Phase::Recording { .. } => Span::styled(
            "Recording: ON",
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        ),
        Phase::Starting => Span::raw("Recording: starting…"),
        Phase::Freezing => Span::raw("Recording: freezing…"),
        Phase::Detaching => Span::raw("Detaching…"),
        _ => Span::raw("Recording: OFF"),
    };

    let mut spans = vec![Span::raw(process), Span::raw("   "), recording];
    if let Some(capture) = &props.capture {
        let threads = capture.threads().filter(|t| !t.is_agent).count();
        // NOTE: calls rather than `capture.len()`. Most events are polled
        // thread states, which the lanes show; a count of them means nothing.
        let counts = capture.counts();
        spans.push(Span::raw(format!(
            "   {} capture   {} threads   {} calls",
            seconds(capture.duration()),
            threads,
            counts.function_enters,
        )));
        if capture.dropped() > 0 {
            spans.push(Span::styled(
                format!(
                    "   {} events dropped: this capture is incomplete",
                    capture.dropped()
                ),
                Style::default().fg(Color::Yellow),
            ));
        }
    }
    Line::from(spans)
}

fn seconds(nanos: u64) -> String {
    format!("{:.2}s", nanos as f64 / 1e9)
}

//! The status header: the process, whether it is recording, and what the
//! capture holds.

use std::sync::Arc;

use crossterm::event::KeyEvent;
use flambe_app::{Model, Phase, Target};
use flambe_aquisition::Capture;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::component::{Component, NoAction};

pub struct Header;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Props {
    pub phase: Phase,
    pub target: Option<Target>,
    pub capture: Option<Arc<Capture>>,
}

impl Component for Header {
    type Props = Props;
    type Action = NoAction;
    type View = ();

    fn props(model: &Model) -> Props {
        Props {
            phase: model.phase,
            target: model.target.clone(),
            capture: model.capture.clone(),
        }
    }

    fn on_key(_: &Props, _: &(), _: KeyEvent) -> Option<NoAction> {
        None
    }

    fn render(props: &Props, _: &mut (), frame: &mut Frame, area: Rect) {
        frame.render_widget(
            Paragraph::new(lines(props)).block(Block::default().borders(Borders::ALL)),
            area,
        );
    }
}

/// The header's two lines, in PLAN.md §5's shape: the status, then the
/// dropped-events warning.
pub fn lines(props: &Props) -> Vec<Line<'static>> {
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

    let mut first = vec![Span::raw(process), Span::raw("   "), recording];
    let mut second = Vec::new();
    if let Some(capture) = &props.capture {
        let threads = capture.threads().filter(|t| !t.is_agent).count();
        // NOTE: calls rather than `capture.len()`. Most events are polled
        // thread states, which the lanes show; a count of them means nothing.
        let counts = capture.counts();
        first.push(Span::raw(format!(
            "   {} capture   {} threads   {} calls",
            seconds(capture.duration()),
            threads,
            counts.function_enters,
        )));
        if capture.dropped() > 0 {
            second.push(Span::styled(
                format!(
                    "{} events dropped: the target outran the drain, so this capture is incomplete",
                    capture.dropped()
                ),
                Style::default().fg(Color::Yellow),
            ));
        }
    }
    vec![Line::from(first), Line::from(second)]
}

fn seconds(nanos: u64) -> String {
    format!("{:.2}s", nanos as f64 / 1e9)
}

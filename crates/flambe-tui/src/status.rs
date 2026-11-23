//! The status line, in the footer above the key bar: the process, whether it
//! is recording, and what the capture holds.

use std::sync::Arc;

use ratatui::text::Span;

use flambe_acquisition as acquisition;
use flambe_app as app;

use crate::component::{Component, NoAction};

pub struct StatusLine;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Props {
    pub phase: app::Phase,
    pub target: Option<app::Target>,
    pub capture: Option<Arc<acquisition::Capture>>,
}

impl Component for StatusLine {
    type Props = Props;
    type Action = NoAction;
    type View = ();
    type Key = ();

    fn props(model: &app::Model) -> Props {
        Props {
            phase: model.phase,
            target: model.target.clone(),
            capture: model.capture.clone(),
        }
    }

    fn key(_: &Self::Props) {}

    fn on_key(_: &Props, _: &(), _: crossterm::event::KeyEvent) -> Option<NoAction> {
        None
    }

    fn render(props: &Props, _: &mut (), frame: &mut ratatui::Frame, area: ratatui::layout::Rect) {
        frame.render_widget(ratatui::widgets::Paragraph::new(line(props)), area);
    }
}

/// The status, then the dropped-events warning if there is one.
pub fn line(props: &Props) -> ratatui::text::Line<'static> {
    let process = match (&props.target, props.phase) {
        (Some(t), _) if t.kind == app::TargetKind::Launched => {
            format!("Process: {} ({}, launched)", t.pid, t.backend.name)
        }
        (Some(t), _) => format!("Process: {} ({})", t.pid, t.backend.name),
        (None, app::Phase::Attaching { pid }) => format!("Process: attaching to {pid}…"),
        (None, app::Phase::Launching) => "Process: launching…".to_string(),
        (None, app::Phase::Exited { pid }) => format!("Process: {pid} exited"),
        (None, _) => "Process: none".to_string(),
    };
    let recording = match props.phase {
        app::Phase::Recording { .. } => Span::styled(
            "Recording: ON",
            ratatui::style::Style::default()
                .fg(ratatui::style::Color::Red)
                .add_modifier(ratatui::style::Modifier::BOLD),
        ),
        app::Phase::Starting => Span::raw("Recording: starting…"),
        app::Phase::Freezing => Span::raw("Recording: freezing…"),
        app::Phase::Detaching => Span::raw("Detaching…"),
        app::Phase::Killing => Span::raw("Killing…"),
        _ => Span::raw("Recording: OFF"),
    };

    let mut spans = vec![Span::raw(process), Span::raw("   "), recording];
    if let Some(capture) = &props.capture {
        let threads = capture.threads().filter(|t| !t.is_agent).count();
        // Calls rather than `capture.len()`. Most events are polled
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
                ratatui::style::Style::default().fg(ratatui::style::Color::Yellow),
            ));
        }
    }
    ratatui::text::Line::from(spans)
}

fn seconds(nanos: u64) -> String {
    format!("{:.2}s", nanos as f64 / 1e9)
}

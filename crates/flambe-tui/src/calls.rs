//! Where the flame graph of instrumented calls will be (M3 slice 4). Until
//! then, how much is instrumented and how many calls the capture holds, so
//! that pressing `i` visibly does something.

use crossterm::event::KeyEvent;
use flambe_app::{Model, Phase, Probe};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::component::{Component, NoAction};

pub struct InstrumentedCalls;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Props {
    pub attached: bool,
    /// Functions on the live target.
    pub instrumented: usize,
    /// Functions on their way in or out.
    pub pending: usize,
    /// Calls entered in the capture on screen.
    pub calls: Option<u64>,
}

impl Component for InstrumentedCalls {
    type Props = Props;
    type Action = NoAction;
    type View = ();

    fn props(model: &Model) -> Props {
        let instrumented = model
            .instrumented
            .values()
            .filter(|p| matches!(p, Probe::On(_)))
            .count();
        Props {
            attached: !matches!(model.phase, Phase::Detached | Phase::Attaching { .. }),
            instrumented,
            pending: model.instrumented.size() - instrumented,
            calls: model.capture.as_ref().map(|c| c.counts().function_enters),
        }
    }

    fn on_key(_: &Props, _: &(), _: KeyEvent) -> Option<NoAction> {
        None
    }

    fn render(props: &Props, _: &mut (), frame: &mut Frame, area: Rect) {
        let block = Block::default()
            .borders(Borders::ALL)
            .title(" Flame graph (instrumented) ");
        let mut lines = Vec::new();
        if !props.attached {
            lines.push(Line::from("Not attached.").dim());
        } else if props.instrumented + props.pending == 0 {
            lines.push(Line::from("Nothing instrumented, so nothing to draw."));
            lines
                .push(Line::from("Choose functions in Symbols: [/] filter, [i] instrument.").dim());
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
            lines.push(match props.calls {
                Some(calls) => Line::from(format!("{calls} calls in this capture")),
                None => Line::from("Press space to record.").dim(),
            });
            lines.push(Line::from("The flame graph arrives in M3 slice 4.").dim());
        }
        frame.render_widget(Paragraph::new(lines).block(block), area);
    }
}

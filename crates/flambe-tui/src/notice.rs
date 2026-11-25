//! The notice line: the last thing worth telling the user that is not part of
//! the capture.

use flambe_app as app;

use crate::component::{Component, NoAction};

pub struct NoticeLine;

impl Component for NoticeLine {
    type Props = Option<app::Notice>;
    type Action = NoAction;
    type View = ();
    type Key = ();

    fn props(model: &app::Model) -> Option<app::Notice> {
        model.notice.clone()
    }

    fn key(_: &Self::Props) {}

    fn on_key(_: &Option<app::Notice>, _: &(), _: crossterm::event::KeyEvent) -> Option<NoAction> {
        None
    }

    fn render(
        props: &Option<app::Notice>,
        _: &mut (),
        frame: &mut ratatui::Frame,
        area: ratatui::layout::Rect,
    ) {
        let Some(notice) = props else {
            return;
        };
        let style = match notice.severity {
            app::Severity::Info => {
                ratatui::style::Style::default().add_modifier(ratatui::style::Modifier::DIM)
            }
            app::Severity::Warning => {
                ratatui::style::Style::default().fg(ratatui::style::Color::Yellow)
            }
            app::Severity::Error => ratatui::style::Style::default().fg(ratatui::style::Color::Red),
        };
        frame.render_widget(
            ratatui::widgets::Paragraph::new(ratatui::text::Span::styled(
                notice.message.to_string(),
                style,
            )),
            area,
        );
    }
}

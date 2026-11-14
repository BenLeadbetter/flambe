//! The notice line: the last thing worth telling the user that is not part of
//! the capture.

use crossterm::event::KeyEvent;
use flambe_app::{Model, Notice, Severity};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::Span;
use ratatui::widgets::Paragraph;

use crate::component::{Component, NoAction};

pub struct NoticeLine;

impl Component for NoticeLine {
    type Props = Option<Notice>;
    type Action = NoAction;
    type View = ();
    type Key = ();

    fn props(model: &Model) -> Option<Notice> {
        model.notice.clone()
    }

    fn key(_: &Self::Props) {}

    fn on_key(_: &Option<Notice>, _: &(), _: KeyEvent) -> Option<NoAction> {
        None
    }

    fn render(props: &Option<Notice>, _: &mut (), frame: &mut Frame, area: Rect) {
        let Some(notice) = props else {
            return;
        };
        let style = match notice.severity {
            Severity::Warning => Style::default().fg(Color::Yellow),
            Severity::Error => Style::default().fg(Color::Red),
        };
        frame.render_widget(
            Paragraph::new(Span::styled(notice.message.to_string(), style)),
            area,
        );
    }
}

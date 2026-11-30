//! The tab bar, the top row of the tab area: every tab, the key that shows
//! it, and which one is shown, so the tabs that are not shown can still be
//! found.

use ratatui::style::{Modifier, Style};

use flambe_app as app;

use crate::{
    component::{Component, NoAction},
    timeline::FOCUS,
};

pub struct TabBar;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Props {
    pub shown: app::Tab,
    /// Whether the tab shown has the keys, rather than the timeline.
    pub focused: bool,
}

/// The tabs in the order the bar lists them, which is the order of the loop:
/// launch a program, choose functions, follow their callers. Each title has
/// the key that shows its tab, as the key bar writes it.
pub const TITLES: [(app::Tab, &str); 3] = [
    (app::Tab::Launch, "[P] Launch"),
    (app::Tab::Symbols, "[B] Symbols"),
    (app::Tab::CallStack, "[C] Call stack"),
];

impl Component for TabBar {
    type Props = Props;
    type Action = NoAction;
    type View = ();
    type Key = ();

    fn key(_: &Self::Props) {}

    /// NOTE: the keys a title names are the key bar's, which takes them
    /// whichever pane has the focus.
    fn on_key(_: &Props, _: &(), _: crossterm::event::KeyEvent) -> Option<NoAction> {
        None
    }

    fn render(props: &Props, _: &mut (), frame: &mut ratatui::Frame, area: ratatui::layout::Rect) {
        let shown = TITLES.iter().position(|&(tab, _)| tab == props.shown);
        let tabs = ratatui::widgets::Tabs::new(TITLES.map(|(_, title)| title))
            .select(shown)
            .style(Style::default().add_modifier(Modifier::DIM))
            .highlight_style(highlight(props.focused));
        frame.render_widget(tabs, area);
    }
}

/// The shown tab's title: bold, and in the focus colour while it has the
/// keys, as its border is.
fn highlight(focused: bool) -> Style {
    let style = Style::default()
        .add_modifier(Modifier::BOLD)
        .remove_modifier(Modifier::DIM);
    if focused { style.fg(FOCUS) } else { style }
}

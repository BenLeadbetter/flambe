//! The tab bar, from its props alone.

mod support;

use crossterm::event::{KeyCode, KeyModifiers};
use ratatui::style::Modifier;

use flambe_app as app;
use flambe_tui as tui;

use tui::Component;
use tui::tabbar::{Props, TabBar};
use tui::timeline::FOCUS;

use support::harness::Harness;
use support::{buffer, press, row};

fn drawn(props: &Props) -> ratatui::buffer::Buffer {
    buffer(56, 1, |f, area| TabBar::render(props, &mut (), f, area))
}

/// The style of the first cell of `title` in the bar.
fn style_of(buffer: &ratatui::buffer::Buffer, title: &str) -> ratatui::style::Style {
    // NOTE: the bar's dividers are wider than a byte, so a title's column is
    // the characters before it.
    let bar = row(buffer, 0);
    let x = bar[..bar.find(title).expect(title)].chars().count();
    buffer[(x as u16, 0)].style()
}

#[test]
fn it_lists_every_tab_in_the_order_of_the_loop_with_its_key() {
    let bar = row(&drawn(&Props::default()), 0);
    let at = |title| bar.find(title).unwrap_or_else(|| panic!("{title}: {bar}"));
    assert!(at("[P] Launch") < at("[B] Symbols"), "{bar}");
    assert!(at("[B] Symbols") < at("[C] Call stack"), "{bar}");
}

#[test]
fn the_tab_shown_is_bold_and_the_others_dim() {
    for (shown, title) in tui::tabbar::TITLES {
        let bar = drawn(&Props {
            shown,
            focused: false,
        });
        let style = style_of(&bar, title);
        assert!(style.add_modifier.contains(Modifier::BOLD), "{title}");
        assert!(!style.add_modifier.contains(Modifier::DIM), "{title}");
        assert_ne!(style.fg, Some(FOCUS), "{title} has not got the keys");
        for (other, other_title) in tui::tabbar::TITLES {
            if other != shown {
                let style = style_of(&bar, other_title);
                assert!(style.add_modifier.contains(Modifier::DIM), "{other_title}");
                assert!(
                    !style.add_modifier.contains(Modifier::BOLD),
                    "{other_title}"
                );
            }
        }
    }
}

#[test]
fn the_tab_shown_is_in_the_focus_colour_while_it_has_the_keys() {
    let bar = drawn(&Props {
        shown: app::Tab::CallStack,
        focused: true,
    });
    assert_eq!(style_of(&bar, "[C] Call stack").fg, Some(FOCUS));
    assert_ne!(style_of(&bar, "[B] Symbols").fg, Some(FOCUS));
}

#[test]
fn it_takes_no_keys_not_even_the_ones_it_names() {
    for code in [KeyCode::Char('P'), KeyCode::Char('B'), KeyCode::Char('C')] {
        assert!(TabBar::on_key(&Props::default(), &(), press(code, KeyModifiers::SHIFT)).is_none());
    }
}

#[test]
fn mounted_it_follows_its_props_and_sends_nothing() {
    let ui = Harness::<TabBar>::new(Props {
        shown: app::Tab::Launch,
        focused: true,
    });
    assert_eq!(style_of(&ui.draw(56, 1), "[P] Launch").fg, Some(FOCUS));

    ui.set(Props {
        shown: app::Tab::Symbols,
        focused: true,
    });
    let bar = ui.draw(56, 1);
    assert_eq!(style_of(&bar, "[B] Symbols").fg, Some(FOCUS));
    assert_ne!(style_of(&bar, "[P] Launch").fg, Some(FOCUS));
    assert!(!ui.press(KeyCode::Char('C')));
    assert!(ui.sent().is_empty());
}

//! The notice line, from its props alone.

mod support;

use flambe_tui::Component;
use flambe_tui::notice::NoticeLine;

use support::{buffer, row};

#[test]
fn a_notice_is_drawn_in_its_severity_colour() {
    let error = buffer(60, 1, |f, area| {
        NoticeLine::render(
            &Some(flambe_app::Notice::error("could not attach")),
            &mut (),
            f,
            area,
        )
    });
    assert!(row(&error, 0).starts_with("could not attach"));
    assert_eq!(error[(0, 0)].fg, ratatui::style::Color::Red);

    let warning = buffer(60, 1, |f, area| {
        NoticeLine::render(
            &Some(flambe_app::Notice::warning("careful")),
            &mut (),
            f,
            area,
        )
    });
    assert_eq!(warning[(0, 0)].fg, ratatui::style::Color::Yellow);
}

#[test]
fn no_notice_draws_nothing() {
    let blank = buffer(20, 1, |f, area| NoticeLine::render(&None, &mut (), f, area));
    assert_eq!(row(&blank, 0).trim(), "");
}

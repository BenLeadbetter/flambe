//! The notice line, from its props alone.

mod support;

use flambe_core as core;
use flambe_tui as tui;

use tui::Component;
use tui::notice::NoticeLine;

use support::{buffer, row};

#[test]
fn a_notice_is_drawn_in_its_severity_colour() {
    let error = buffer(60, 1, |f, area| {
        NoticeLine::render(
            &Some(core::Notice::error("could not attach")),
            &mut (),
            f,
            area,
        )
    });
    assert!(row(&error, 0).starts_with("could not attach"));
    assert_eq!(error[(0, 0)].fg, ratatui::style::Color::Red);

    let warning = buffer(60, 1, |f, area| {
        NoticeLine::render(&Some(core::Notice::warning("careful")), &mut (), f, area)
    });
    assert_eq!(warning[(0, 0)].fg, ratatui::style::Color::Yellow);

    let info = buffer(60, 1, |f, area| {
        NoticeLine::render(&Some(core::Notice::info("Copied x")), &mut (), f, area)
    });
    assert!(row(&info, 0).starts_with("Copied x"));
    assert!(
        info[(0, 0)]
            .modifier
            .contains(ratatui::style::Modifier::DIM)
    );
}

#[test]
fn no_notice_draws_nothing() {
    let blank = buffer(20, 1, |f, area| NoticeLine::render(&None, &mut (), f, area));
    assert_eq!(row(&blank, 0).trim(), "");
}

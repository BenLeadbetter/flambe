//! The notice line, from its props alone.

mod support;

use flambe_app as app;
use flambe_tui as tui;

use tui::Component;
use tui::notice::NoticeLine;

use support::{buffer, row};

#[test]
fn a_notice_is_drawn_in_its_severity_colour() {
    let error = buffer(60, 1, |f, area| {
        NoticeLine::render(
            &Some(app::Notice::error("could not attach")),
            &mut (),
            f,
            area,
        )
    });
    assert!(row(&error, 0).starts_with("could not attach"));
    assert_eq!(error[(0, 0)].fg, ratatui::style::Color::Red);

    let warning = buffer(60, 1, |f, area| {
        NoticeLine::render(&Some(app::Notice::warning("careful")), &mut (), f, area)
    });
    assert_eq!(warning[(0, 0)].fg, ratatui::style::Color::Yellow);

    let info = buffer(60, 1, |f, area| {
        NoticeLine::render(&Some(app::Notice::info("Copied x")), &mut (), f, area)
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

#[test]
fn its_props_are_the_notice_alone() {
    let (recording, polled) = support::recording_and_polled();
    assert_eq!(
        support::props_changes(tui::select::notice, recording.clone(), [polled.clone()]),
        0
    );
    let noticed = app::Model::new(app::ModelInner {
        notice: Some(app::Notice::warning("careful")),
        ..app::ModelInner::clone(&polled)
    });
    assert_eq!(
        support::props_changes(tui::select::notice, recording, [noticed]),
        1
    );
}

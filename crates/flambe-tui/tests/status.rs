//! The status line, from its props alone.

mod support;

use flambe_acquisition as acquisition;
use flambe_app as app;
use flambe_tui as tui;

use tui::Component;
use tui::component::render_model;
use tui::status::{Props, StatusLine};

use support::{buffer, recorded, text};

/// Recording a capture of three thread states, with five events dropped.
fn recording() -> app::Model {
    let script = (0..3)
        .map(|i| acquisition::testing::Scripted::ThreadState {
            thread: 259,
            timestamp: 1_000_000_000 + i * 500_000_000,
            state: acquisition::RunState::Running,
        })
        .collect();
    recorded(script, 5, false)
}

fn screen(props: &Props) -> String {
    text(&buffer(120, 1, |f, area| {
        StatusLine::render(props, &mut (), f, area)
    }))
}

#[test]
fn the_status_says_what_is_being_recorded() {
    let text = screen(&StatusLine::props(&recording()));
    assert!(text.contains("Process: 4242 (fake)"), "{text}");
    assert!(text.contains("Recording: ON"), "{text}");
    assert!(text.contains("1.00s capture"), "{text}");
    assert!(text.contains("1 threads"), "{text}");
    assert!(!text.contains("samples"), "nothing is sampled: {text}");
    assert!(text.contains("0 calls"), "{text}");
    assert!(text.contains("5 events dropped"), "{text}");
}

#[test]
fn the_status_says_what_phase_it_is_in() {
    let says = |phase| {
        screen(&Props {
            phase,
            ..Props::default()
        })
    };
    assert!(says(app::Phase::Detached).contains("Process: none"));
    assert!(says(app::Phase::Detached).contains("Recording: OFF"));
    assert!(says(app::Phase::Attaching { pid: 7 }).contains("attaching to 7"));
    assert!(says(app::Phase::Starting).contains("Recording: starting"));
    assert!(says(app::Phase::Freezing).contains("Recording: freezing"));
    assert!(says(app::Phase::Detaching).contains("Detaching"));
}

#[test]
fn a_status_drawn_from_a_model_is_the_status_of_its_props() {
    let model = recording();
    let from_model = text(&buffer(120, 1, |f, area| {
        render_model::<StatusLine>(&model, f, area)
    }));
    assert_eq!(from_model, screen(&StatusLine::props(&model)));
}

#[test]
fn the_status_says_a_program_was_launched_and_has_exited() {
    let says = |phase| {
        screen(&Props {
            phase,
            ..Props::default()
        })
    };
    assert!(says(app::Phase::Launching).contains("Process: launching"));
    assert!(says(app::Phase::Exited { pid: 7 }).contains("Process: 7 exited"));
    assert!(says(app::Phase::Killing).contains("Killing"));

    let mut launched = StatusLine::props(&recording());
    if let Some(target) = &mut launched.target {
        target.kind = app::TargetKind::Launched;
    }
    assert!(screen(&launched).contains("Process: 4242 (fake, launched)"));
}

//! The header component, from its props alone.

mod support;

use flambe_app::{Model, Phase};
use flambe_aquisition::RunState;
use flambe_aquisition::testing::Scripted;
use flambe_tui::Component;
use flambe_tui::component::render_model;
use flambe_tui::header::{Header, Props};

use support::{buffer, recorded, text};

/// Recording a capture of three thread states, with five events dropped.
fn recording() -> Model {
    let script = (0..3)
        .map(|i| Scripted::ThreadState {
            thread: 259,
            timestamp: 1_000_000_000 + i * 500_000_000,
            state: RunState::Running,
        })
        .collect();
    recorded(script, 5, false)
}

fn screen(props: &Props) -> String {
    text(&buffer(100, 4, |f, area| {
        Header::render(props, &mut (), f, area)
    }))
}

#[test]
fn the_header_says_what_is_being_recorded() {
    let text = screen(&Header::props(&recording()));
    assert!(text.contains("Process: 4242 (fake)"), "{text}");
    assert!(text.contains("Recording: ON"), "{text}");
    assert!(text.contains("1.00s capture"), "{text}");
    assert!(text.contains("1 threads"), "{text}");
    assert!(!text.contains("samples"), "nothing is sampled: {text}");
    assert!(text.contains("0 calls"), "{text}");
    assert!(text.contains("5 events dropped"), "{text}");
}

#[test]
fn the_header_says_what_phase_it_is_in() {
    let says = |phase| {
        screen(&Props {
            phase,
            ..Props::default()
        })
    };
    assert!(says(Phase::Detached).contains("Process: none"));
    assert!(says(Phase::Detached).contains("Recording: OFF"));
    assert!(says(Phase::Attaching { pid: 7 }).contains("attaching to 7"));
    assert!(says(Phase::Starting).contains("Recording: starting"));
    assert!(says(Phase::Freezing).contains("Recording: freezing"));
    assert!(says(Phase::Detaching).contains("Detaching"));
}

#[test]
fn a_header_drawn_from_a_model_is_the_header_of_its_props() {
    let model = recording();
    let from_model = text(&buffer(100, 4, |f, area| {
        render_model::<Header>(&model, f, area)
    }));
    assert_eq!(from_model, screen(&Header::props(&model)));
}

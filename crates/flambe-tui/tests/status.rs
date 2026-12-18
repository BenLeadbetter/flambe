//! The status line, from its props alone.

mod support;

use flambe_core as core;
use flambe_tui as tui;

use tui::Component;
use tui::State;
use tui::status::{Props, StatusLine};

use support::{buffer, recorded, text};

/// Recording a capture of three thread states, with five events dropped.
fn recording() -> State {
    let script = (0..3)
        .map(|i| core::testing::Scripted::ThreadState {
            thread: 259,
            timestamp: 1_000_000_000 + i * 500_000_000,
            state: core::RunState::Running,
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
    let text = screen(&support::props::status(&recording()));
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
    assert!(says(core::Phase::Detached).contains("Process: none"));
    assert!(says(core::Phase::Detached).contains("Recording: OFF"));
    assert!(says(core::Phase::Attaching { pid: 7 }).contains("attaching to 7"));
    assert!(says(core::Phase::Starting).contains("Recording: starting"));
    assert!(says(core::Phase::Freezing).contains("Recording: freezing"));
    assert!(says(core::Phase::Detaching).contains("Detaching"));
}

#[test]
fn the_status_says_a_program_was_launched_and_has_exited() {
    let says = |phase| {
        screen(&Props {
            phase,
            ..Props::default()
        })
    };
    assert!(says(core::Phase::Launching).contains("Process: launching"));
    assert!(says(core::Phase::Exited { pid: 7 }).contains("Process: 7 exited"));
    assert!(says(core::Phase::Killing).contains("Killing"));

    let mut launched = support::props::status(&recording());
    if let Some(target) = &mut launched.target {
        target.kind = core::TargetKind::Launched;
    }
    assert!(screen(&launched).contains("Process: 4242 (fake, launched)"));
}

//! The inspector, from its props alone and drawn into ratatui's
//! `TestBackend`: the selected call, when it ran, and its thread.

mod support;

use crossterm::event::KeyCode;

use flambe_acquisition as acquisition;
use flambe_app as app;
use flambe_tui as tui;

use acquisition::testing::Scripted;
use tui::Component;
use tui::inspector::{Inspector, Props};

use support::harness::Harness;
use support::{apply, buffer, press, recorded_with, row, text};

const MS: u64 = 1_000_000;

/// A thread name longer than the timeline's gutter shows.
const NAME: &str = "com.example.render-pipeline.worker";

/// Frozen, with 0x20 and 0x40 instrumented. Thread 259, named [`NAME`],
/// calls 0x20 from 100 to 600 ms, which calls 0x40 from 200 to 400 ms.
/// Thread 515, unnamed, returns from 0x40 at 300 ms without having entered it
/// in the capture.
fn called() -> app::Model {
    let script = vec![
        Scripted::ThreadName {
            thread: 259,
            name: NAME.into(),
        },
        Scripted::ThreadState {
            thread: 259,
            timestamp: 0,
            state: acquisition::RunState::Running,
        },
        Scripted::Enter(0, 259, 100 * MS),
        Scripted::Enter(1, 259, 200 * MS),
        Scripted::Exit(1, 259, 400 * MS),
        Scripted::Exit(0, 259, 600 * MS),
        Scripted::Exit(1, 515, 300 * MS),
        Scripted::ThreadState {
            thread: 259,
            timestamp: 999 * MS,
            state: acquisition::RunState::Running,
        },
    ];
    recorded_with(&[0x20, 0x40], script, 0, true)
}

fn call(thread: u32, depth: usize, index: usize) -> acquisition::CallRef {
    acquisition::CallRef {
        thread: acquisition::ThreadId(thread),
        depth,
        index,
    }
}

fn selecting(call: acquisition::CallRef) -> app::Model {
    apply(
        called(),
        [app::Action::SelectCall {
            call: Some(call),
            viewport: None,
        }],
    )
}

fn screen(props: &Props, width: u16, height: u16) -> String {
    text(&buffer(width, height, |f, area| {
        Inspector::render(props, &mut (), f, area)
    }))
}

#[test]
fn props_are_the_capture_and_the_selection() {
    let model = selecting(call(259, 1, 0));
    let props = tui::select::read(tui::select::inspector, &model);
    assert_eq!(props.selected, Some(call(259, 1, 0)));
    assert!(props.capture.is_some());
    assert_eq!(
        tui::select::read(tui::select::inspector, &app::Model::default()),
        Props::default()
    );
}

#[test]
fn with_no_call_selected_it_says_so() {
    let drawn = screen(&tui::select::read(tui::select::inspector, &called()), 40, 6);
    assert!(drawn.starts_with("┌ Inspector "), "{drawn}");
    assert!(drawn.contains("No call selected."), "{drawn}");
    assert!(
        screen(&Props::default(), 40, 6).contains("No call selected."),
        "nor with no capture"
    );
}

#[test]
fn a_call_says_what_it_is_when_it_ran_and_its_thread_by_name_and_id() {
    let drawn = buffer(50, 12, |f, area| {
        Inspector::render(
            &tui::select::read(tui::select::inspector, &selecting(call(259, 1, 0))),
            &mut (),
            f,
            area,
        )
    });
    let all = text(&drawn);
    let lines: Vec<String> = (1..11).map(|y| row(&drawn, y)).collect();
    let inside = |line: &str| {
        line.trim_start_matches('│')
            .trim_end()
            .trim_end_matches('│')
            .trim_end()
            .to_string()
    };
    let lines: Vec<String> = lines.iter().map(|l| inside(l)).collect();
    assert_eq!(
        lines[..8],
        [
            "Call",
            "fake+0x40",
            "0.200000s – 0.400000s",
            "200.0 ms",
            "",
            "Thread",
            NAME,
            "tid 259",
        ],
        "{all}"
    );
    assert!(
        drawn[(1, 1)]
            .modifier
            .contains(ratatui::style::Modifier::BOLD),
        "headings are bold"
    );
    assert!(
        drawn[(1, 4)]
            .modifier
            .contains(ratatui::style::Modifier::DIM),
        "the length is dim"
    );
}

#[test]
fn a_long_name_wraps_rather_than_being_cut() {
    let drawn = screen(
        &tui::select::read(tui::select::inspector, &selecting(call(259, 0, 0))),
        20,
        14,
    );
    let joined: String = drawn
        .lines()
        .map(|l| {
            l.trim_start_matches('│')
                .trim_end()
                .trim_end_matches('│')
                .trim_end()
        })
        .collect();
    assert!(joined.contains(NAME), "{drawn}");
}

#[test]
fn an_unnamed_thread_is_its_id_and_a_half_seen_call_runs_to_the_capture_edge() {
    let drawn = screen(
        &tui::select::read(tui::select::inspector, &selecting(call(515, 0, 0))),
        50,
        12,
    );
    assert!(drawn.contains("≤0.000000s – 0.300000s"), "{drawn}");
    assert!(drawn.contains("300.0 ms"), "{drawn}");
    let after_thread: Vec<&str> = drawn
        .lines()
        .skip_while(|l| !l.contains("Thread"))
        .skip(1)
        .collect();
    assert!(after_thread[0].contains("tid 515"), "{drawn}");
}

#[test]
fn it_takes_no_keys() {
    let model = apply(
        selecting(call(259, 1, 0)),
        [app::Action::Focus(app::Pane::Timeline)],
    );
    let props = tui::select::read(tui::select::inspector, &model);
    for code in [
        KeyCode::Char('j'),
        KeyCode::Enter,
        KeyCode::Esc,
        KeyCode::Char(' '),
    ] {
        assert_eq!(
            Inspector::on_key(
                &props,
                &(),
                press(code, crossterm::event::KeyModifiers::NONE)
            ),
            None
        );
    }
}

#[test]
fn mounted_it_follows_the_selection_as_the_model_changes() {
    let ui = Harness::<Inspector>::new(called(), tui::select::inspector);
    assert!(text(&ui.draw(50, 12)).contains("No call selected."));

    ui.apply([app::Action::SelectCall {
        call: Some(call(259, 0, 0)),
        viewport: None,
    }]);
    let drawn = text(&ui.draw(50, 12));
    assert!(drawn.contains("fake+0x20"), "{drawn}");
    assert!(drawn.contains(NAME), "{drawn}");

    ui.apply([app::Action::SelectCall {
        call: None,
        viewport: None,
    }]);
    assert!(text(&ui.draw(50, 12)).contains("No call selected."));
    assert!(ui.sent().is_empty(), "it asks for nothing");
}

#[test]
fn its_props_follow_the_capture_and_the_selection_only() {
    let model = called();
    let elsewhere = app::Model::new(app::ModelInner {
        notice: Some(app::Notice::warning("careful")),
        focus: app::Pane::Browser,
        ..app::ModelInner::clone(&model)
    });
    assert_eq!(
        support::props_changes(tui::select::inspector, model.clone(), [elsewhere]),
        0
    );
    let selected = selecting(call(259, 1, 0));
    assert_eq!(
        support::props_changes(tui::select::inspector, model, [selected]),
        1
    );
}

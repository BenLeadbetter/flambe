//! The launch panel: its props, its keys, its draw, and mounted on a store.

mod support;

use std::sync::Arc;

use crossterm::event::{KeyCode, KeyModifiers};
use ratatui::style::Modifier;

use flambe_acquisition as acquisition;
use flambe_app as app;
use flambe_tui as tui;

use app::launch::LaunchField;
use app::{Action, Intent};
use tui::Component;
use tui::launch::{LaunchAction, LaunchPanel, Props, Run};

use support::harness::Harness;
use support::{buffer, press, row, text};

fn config() -> acquisition::LaunchSpec {
    app::launch::spec("/bin/demo", &["two words", "-v"], None, &["LANG=C"]).unwrap()
}

/// The panel with the keys, `/bin/demo` set to launch, `field` selected.
fn props(field: LaunchField, draft: Option<&str>) -> Props {
    Props {
        launch: config(),
        field,
        draft: draft.map(Arc::from),
        focused: true,
        run: Run::Ready,
    }
}

fn key(props: &Props, code: KeyCode) -> Option<LaunchAction> {
    LaunchPanel::on_key(props, &(), press(code, KeyModifiers::NONE))
}

fn draw(props: &Props, width: u16, height: u16) -> ratatui::buffer::Buffer {
    buffer(width, height, |f, area| {
        LaunchPanel::render(props, &mut (), f, area)
    })
}

#[test]
fn props_are_the_launch_config_and_where_its_program_is() {
    let model = app::Model::new(app::ModelInner {
        launch: config(),
        focus: app::Pane::Launch,
        ..app::ModelInner::default()
    });
    let props = tui::select::read(tui::select::launch, &model);
    assert_eq!(props.launch, config());
    assert_eq!(props.field, LaunchField::Program);
    assert!(props.focused);
    assert_eq!(props.run, Run::Ready);

    assert_eq!(
        tui::select::read(tui::select::launch, &app::Model::default()).run,
        Run::NoProgram
    );
    let exited = app::Model::new(app::ModelInner {
        phase: app::Phase::Exited { pid: 7 },
        ..app::ModelInner::clone(&model)
    });
    assert_eq!(
        tui::select::read(tui::select::launch, &exited).run,
        Run::Exited
    );
    let launching = app::Model::new(app::ModelInner {
        phase: app::Phase::Launching,
        ..app::ModelInner::clone(&model)
    });
    assert_eq!(
        tui::select::read(tui::select::launch, &launching).run,
        Run::Launching
    );
}

#[test]
fn jk_select_a_field_going_round_and_enter_edits_it() {
    let at = props(LaunchField::Program, None);
    assert_eq!(
        key(&at, KeyCode::Char('j')),
        Some(LaunchAction::Select(LaunchField::Args))
    );
    assert_eq!(
        key(&at, KeyCode::Down),
        Some(LaunchAction::Select(LaunchField::Args))
    );
    assert_eq!(
        key(&at, KeyCode::Char('k')),
        Some(LaunchAction::Select(LaunchField::Env))
    );
    assert_eq!(
        key(&at, KeyCode::Up),
        Some(LaunchAction::Select(LaunchField::Env))
    );
    assert_eq!(
        key(&at, KeyCode::Enter),
        Some(LaunchAction::Edit(LaunchField::Program))
    );
    assert_eq!(
        key(&at, KeyCode::Char('e')),
        Some(LaunchAction::Edit(LaunchField::Program))
    );
    assert_eq!(key(&at, KeyCode::Char('q')), None, "quit is the key bar's");
    assert_eq!(key(&at, KeyCode::Char('R')), None, "run is the key bar's");

    let unfocused = Props {
        focused: false,
        ..at
    };
    assert_eq!(key(&unfocused, KeyCode::Char('j')), None);
    assert_eq!(key(&unfocused, KeyCode::Enter), None);
}

#[test]
fn while_editing_every_plain_key_is_text() {
    let editing = props(LaunchField::Args, Some("-v"));
    assert_eq!(
        key(&editing, KeyCode::Char('q')),
        Some(LaunchAction::Draft("-vq".into()))
    );
    assert_eq!(
        key(&editing, KeyCode::Char(' ')),
        Some(LaunchAction::Draft("-v ".into()))
    );
    assert_eq!(
        key(&editing, KeyCode::Backspace),
        Some(LaunchAction::Draft("-".into()))
    );
    assert_eq!(
        key(&editing, KeyCode::Enter),
        Some(LaunchAction::Finish { keep: true })
    );
    assert_eq!(
        key(&editing, KeyCode::Esc),
        Some(LaunchAction::Finish { keep: false })
    );
    let control_c = LaunchPanel::on_key(
        &editing,
        &(),
        press(KeyCode::Char('c'), KeyModifiers::CONTROL),
    );
    assert_eq!(control_c, None, "ctrl-c still quits");

    let empty = props(LaunchField::Args, Some(""));
    assert_eq!(key(&empty, KeyCode::Backspace), None, "nothing to delete");
}

#[test]
fn it_draws_each_field_with_lists_quoted_and_the_selection_reversed() {
    let drawn = draw(&props(LaunchField::Args, None), 60, 9);
    let screen = text(&drawn);
    assert!(screen.contains("Launch"), "{screen}");
    assert!(row(&drawn, 1).contains("program /bin/demo"), "{screen}");
    assert!(
        row(&drawn, 2).contains("args    'two words' -v"),
        "{screen}"
    );
    assert!(row(&drawn, 3).contains("cwd     Flambé's own"), "{screen}");
    assert!(row(&drawn, 4).contains("env     LANG=C"), "{screen}");
    assert!(screen.contains("Space runs it"), "{screen}");
    assert!(drawn[(10, 2)].modifier.contains(Modifier::REVERSED));
    assert!(!drawn[(10, 1)].modifier.contains(Modifier::REVERSED));
}

#[test]
fn the_field_being_typed_into_shows_its_draft_and_a_cursor() {
    let drawn = draw(&props(LaunchField::Cwd, Some("/tmp")), 60, 9);
    assert!(row(&drawn, 3).contains("cwd     /tmp"), "{}", text(&drawn));
    let line = row(&drawn, 3);
    let at = line.find("/tmp").unwrap() + "/tmp".len();
    let cursor = line[..at].chars().count();
    assert!(
        drawn[(cursor as u16, 3)]
            .modifier
            .contains(Modifier::REVERSED)
    );
}

#[test]
fn the_hint_says_what_can_be_done() {
    let says = |run| {
        text(&draw(
            &Props {
                run,
                ..props(LaunchField::Program, None)
            },
            70,
            9,
        ))
    };
    assert!(says(Run::NoProgram).contains("Choose a program"));
    assert!(says(Run::Running).contains("X kills it"));
    assert!(says(Run::Exited).contains("Space runs it again"));
    assert!(says(Run::Attached).contains("detach to launch"));
}

#[test]
fn its_actions_are_the_launch_panel_intents() {
    assert_eq!(
        Intent::from(LaunchAction::Select(LaunchField::Env)),
        Intent::SelectLaunchField {
            field: LaunchField::Env
        }
    );
    assert_eq!(
        Intent::from(LaunchAction::Edit(LaunchField::Cwd)),
        Intent::EditLaunch {
            field: LaunchField::Cwd
        }
    );
    assert_eq!(
        Intent::from(LaunchAction::Draft("x".into())),
        Intent::SetLaunchDraft { text: "x".into() }
    );
    assert_eq!(
        Intent::from(LaunchAction::Finish { keep: false }),
        Intent::FinishLaunchEdit { keep: false }
    );
    assert_eq!(
        Intent::from(LaunchAction::Copy("x".into())),
        Intent::Copy { text: "x".into() }
    );
}

#[test]
fn y_copies_the_selected_field_as_it_is_shown() {
    assert_eq!(
        key(&props(LaunchField::Program, None), KeyCode::Char('y')),
        Some(LaunchAction::Copy("/bin/demo".into()))
    );
    assert_eq!(
        key(&props(LaunchField::Args, None), KeyCode::Char('y')),
        Some(LaunchAction::Copy("'two words' -v".into())),
        "quoted, so it pastes back as the same arguments"
    );
    assert_eq!(
        key(&props(LaunchField::Cwd, None), KeyCode::Char('y')),
        None,
        "an empty field copies nothing"
    );
    assert_eq!(
        key(
            &props(LaunchField::Program, Some("/bin")),
            KeyCode::Char('y')
        ),
        Some(LaunchAction::Draft("/biny".into())),
        "while editing, y is text"
    );
    let unfocused = Props {
        focused: false,
        ..props(LaunchField::Program, None)
    };
    assert_eq!(key(&unfocused, KeyCode::Char('y')), None);
}

#[test]
fn a_paste_goes_on_the_end_of_the_draft_as_one_line() {
    let editing = props(LaunchField::Args, Some("-v "));
    assert_eq!(
        LaunchPanel::on_paste(&editing, &(), "--calls\n3\n"),
        Some(LaunchAction::Draft("-v --calls 3".into()))
    );
    assert_eq!(LaunchPanel::on_paste(&editing, &(), "\n"), None);
    assert_eq!(
        LaunchPanel::on_paste(&props(LaunchField::Args, None), &(), "x"),
        None,
        "only while a field is being typed into"
    );
}

#[test]
fn mounted_a_pasted_path_is_kept_through_the_store() {
    let ui = Harness::<LaunchPanel>::new(
        app::Model::new(app::ModelInner {
            focus: app::Pane::Launch,
            tab: app::Tab::Launch,
            ..app::ModelInner::default()
        }),
        tui::select::launch,
    );
    assert!(!ui.paste("/bin/ls"), "not editing yet");
    assert!(ui.press(KeyCode::Enter));
    ui.settle();
    assert!(ui.paste("/bin/ls\n"));
    assert_eq!(ui.settle(), [Action::SetLaunchDraft("/bin/ls".into())]);
    assert!(ui.press(KeyCode::Enter));
    ui.settle();
    assert_eq!(&*ui.model().launch.program, "/bin/ls");

    assert!(ui.press(KeyCode::Char('y')));
    assert_eq!(ui.sent(), [Action::Copy("/bin/ls".into())]);
}

#[test]
fn mounted_a_field_is_edited_and_kept_through_the_store() {
    let ui = Harness::<LaunchPanel>::new(
        app::Model::new(app::ModelInner {
            launch: config(),
            focus: app::Pane::Launch,
            tab: app::Tab::Launch,
            ..app::ModelInner::default()
        }),
        tui::select::launch,
    );
    ui.draw(60, 9);

    assert!(ui.press(KeyCode::Char('j')));
    assert_eq!(ui.settle(), [Action::SelectLaunchField(LaunchField::Args)]);
    assert!(ui.press(KeyCode::Enter));
    assert_eq!(ui.settle(), [Action::EditLaunch(LaunchField::Args)]);
    assert_eq!(ui.props().draft.as_deref(), Some("'two words' -v"));

    for _ in 0.."'two words' -v".len() {
        assert!(ui.press(KeyCode::Backspace));
        ui.settle();
    }
    for c in "--calls 3".chars() {
        assert!(ui.press(KeyCode::Char(c)));
        ui.settle();
    }
    assert!(ui.press(KeyCode::Enter));
    assert_eq!(ui.settle(), [Action::FinishLaunchEdit { keep: true }]);
    let args: Vec<String> = ui
        .model()
        .launch
        .args
        .iter()
        .map(|a| a.to_string())
        .collect();
    assert_eq!(args, ["--calls", "3"]);
    assert_eq!(ui.props().draft, None);
}

#[test]
fn a_field_too_long_for_the_panel_shows_its_end() {
    let long = Props {
        launch: app::launch::spec(
            "/a/very/long/path/to/somewhere/deep/demo-target",
            &[] as &[&str],
            None,
            &[] as &[&str],
        )
        .unwrap(),
        ..props(LaunchField::Args, None)
    };
    let drawn = draw(&long, 30, 9);
    let line = row(&drawn, 1);
    assert!(line.contains("…"), "{}", text(&drawn));
    assert!(line.contains("demo-target"), "{}", text(&drawn));
    assert!(
        !row(&drawn, 2).contains("demo-target"),
        "no wrap: {}",
        text(&drawn)
    );
}

#[test]
fn its_props_follow_the_launch_config_and_where_its_program_is_only() {
    let (recording, polled) = support::recording_and_polled();
    assert_eq!(
        support::props_changes(tui::select::launch, recording.clone(), [polled.clone()]),
        0
    );
    let configured = app::Model::new(app::ModelInner {
        launch: config(),
        ..app::ModelInner::clone(&polled)
    });
    assert_eq!(
        support::props_changes(tui::select::launch, recording, [configured]),
        1
    );
}

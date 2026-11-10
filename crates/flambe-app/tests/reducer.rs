//! The pure reducer, with no runtime, no store and no thread.
//!
//! [`reduce`] returns the effect it wants as a plain [`Command`], so every
//! transition here is an exact assertion on two values: the new model and the
//! command.

mod support;

use std::sync::Arc;

use flambe_app::{Action, Command, Model, Op, Phase, Severity, reduce};
use flambe_aquisition::Window;

/// Apply actions in turn, collecting the commands they asked for.
fn run(model: Model, actions: impl IntoIterator<Item = Action>) -> (Model, Vec<Command>) {
    let mut commands = Vec::new();
    let model = actions.into_iter().fold(model, |model, action| {
        let (model, command) = reduce(model, action);
        commands.extend(command);
        model
    });
    (model, commands)
}

fn idle() -> Model {
    let session = support::session();
    let (model, _) = run(
        Model::default(),
        [
            Action::Attach(session.pid()),
            Action::Attached(support::target(&session)),
        ],
    );
    assert_eq!(model.phase, Phase::Idle);
    model
}

#[test]
fn toggling_while_detached_says_why_and_asks_for_nothing() {
    let (model, command) = reduce(Model::default(), Action::ToggleRecording);
    assert_eq!(model.phase, Phase::Detached);
    assert_eq!(command, None);
    assert_eq!(model.notice.map(|n| n.severity), Some(Severity::Warning));
}

#[test]
fn a_record_freeze_cycle_issues_each_command_once() {
    let (session, snapshot) = support::recording();
    let id = snapshot.id();
    let (model, commands) = run(
        Model::default(),
        [
            Action::Attach(4242),
            Action::Attached(support::target(&session)),
            Action::ToggleRecording,
            Action::RecordingStarted(id),
            Action::CaptureAdvanced(snapshot.clone()),
            Action::ToggleRecording,
        ],
    );
    assert_eq!(
        commands,
        [
            Command::Attach(4242),
            Command::Start,
            Command::Poll,
            Command::Freeze
        ]
    );
    assert_eq!(model.phase, Phase::Freezing);
    assert_eq!(model.capture, Some(snapshot));
}

#[test]
fn a_second_space_while_starting_does_not_race_the_first() {
    let (model, commands) = run(idle(), [Action::ToggleRecording, Action::ToggleRecording]);
    assert_eq!(model.phase, Phase::Starting);
    assert_eq!(commands, [Command::Start]);
}

#[test]
fn a_snapshot_landing_after_the_freeze_does_not_replace_the_frozen_capture() {
    let (mut session, snapshot) = support::recording();
    let frozen = session.freeze().expect("freeze");
    let (model, _) = run(
        idle(),
        [
            Action::ToggleRecording,
            Action::RecordingStarted(snapshot.id()),
            Action::ToggleRecording,
            Action::CaptureFrozen(frozen.clone()),
            // The poll that was in flight when the user pressed space.
            Action::CaptureAdvanced(snapshot),
        ],
    );
    assert_eq!(model.phase, Phase::Idle);
    assert!(Arc::ptr_eq(model.capture.as_ref().unwrap(), &frozen));
}

#[test]
fn a_snapshot_of_another_capture_or_an_older_generation_is_ignored() {
    let (mut session, first) = support::recording();
    let newer = session.poll().expect("poll");
    assert!(newer.generation() > first.generation());
    session.freeze().expect("freeze");
    session.start_capture().expect("second start");
    let other = session.poll().expect("poll");
    assert_ne!(other.id(), first.id());

    let (model, _) = run(
        idle(),
        [
            Action::ToggleRecording,
            Action::RecordingStarted(first.id()),
            Action::CaptureAdvanced(newer.clone()),
            Action::CaptureAdvanced(first),
            Action::CaptureAdvanced(other),
        ],
    );
    assert!(Arc::ptr_eq(model.capture.as_ref().unwrap(), &newer));
}

#[test]
fn a_new_recording_forgets_the_old_window() {
    let (_session, snapshot) = support::recording();
    let (model, _) = run(
        idle(),
        [
            Action::SetWindow(Window::all().between(10, 20)),
            Action::ToggleRecording,
            Action::RecordingStarted(snapshot.id()),
        ],
    );
    assert_eq!(model.window, Window::all());
}

#[test]
fn each_failure_falls_back_to_a_phase_that_is_true() {
    let failed = |op| Action::AcquisitionFailed {
        op,
        message: "nope".into(),
    };

    let (model, commands) = run(Model::default(), [Action::Attach(1), failed(Op::Attach)]);
    assert_eq!(
        (model.phase, model.target.is_none()),
        (Phase::Detached, true)
    );
    assert_eq!(commands, [Command::Attach(1)]);
    assert_eq!(model.notice.map(|n| n.severity), Some(Severity::Error));

    let (model, _) = run(idle(), [Action::ToggleRecording, failed(Op::Start)]);
    assert_eq!(model.phase, Phase::Idle);

    let (_session, snapshot) = support::recording();
    let recording = || {
        run(
            idle(),
            [
                Action::ToggleRecording,
                Action::RecordingStarted(snapshot.id()),
            ],
        )
        .0
    };

    let (model, _) = run(recording(), [Action::ToggleRecording, failed(Op::Freeze)]);
    assert_eq!(model.phase, Phase::Idle);

    // A failed drain ends the poll loop, so freeze what there is rather than
    // claim to still be recording.
    let (model, commands) = run(recording(), [failed(Op::Poll)]);
    assert_eq!(model.phase, Phase::Freezing);
    assert_eq!(commands, [Command::Freeze]);
}

#[test]
fn quitting_detaches_before_it_finishes() {
    let (model, commands) = run(idle(), [Action::Quit]);
    assert_eq!(model.phase, Phase::Detaching);
    assert_eq!(commands, [Command::Detach]);
    assert!(!model.finished());

    let (model, _) = run(model, [Action::Detached]);
    assert!(model.finished());
}

#[test]
fn quitting_while_attaching_lets_go_as_soon_as_the_attach_lands() {
    let session = support::session();
    let (model, commands) = run(
        Model::default(),
        [
            Action::Attach(4242),
            Action::Quit,
            Action::Attached(support::target(&session)),
        ],
    );
    assert_eq!(commands, [Command::Attach(4242), Command::Detach]);
    assert_eq!(model.phase, Phase::Detaching);
}

#[test]
fn quitting_while_detached_is_immediate() {
    let (model, commands) = run(Model::default(), [Action::Quit]);
    assert!(commands.is_empty());
    assert!(model.finished());
}

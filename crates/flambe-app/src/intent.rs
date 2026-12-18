//! From an [`Intent`], which outside input may send, to the [`Action`] of the
//! same name. See `flambe_core::intent`.

use flambe_core as core;

use core::{Intent, callstack::FrameRef};

use crate::action::Action;

impl From<Intent> for Action {
    fn from(intent: Intent) -> Action {
        match intent {
            Intent::Attach { pid } => Action::Attach(pid),
            Intent::Detach => Action::Detach,
            Intent::ToggleRecording => Action::ToggleRecording,
            Intent::SelectCall {
                thread,
                depth,
                index,
                viewport,
            } => Action::SelectCall {
                call: Some(core::CallRef {
                    thread: core::ThreadId(thread),
                    depth,
                    index,
                }),
                viewport,
            },
            Intent::ClearCall => Action::SelectCall {
                call: None,
                viewport: None,
            },
            Intent::SelectFrame {
                stack,
                frame,
                extend,
            } => Action::SelectFrame {
                frame: Some(FrameRef { stack, frame }),
                extend,
            },
            Intent::ClearFrame => Action::SelectFrame {
                frame: None,
                extend: false,
            },
            Intent::SetViewport { viewport } => Action::SetViewport(viewport),
            Intent::SetFilter { text } => Action::SetFilter(text.into()),
            Intent::FilterInstrumented { on } => Action::FilterInstrumented(on),
            Intent::SelectFunction { address, extend } => {
                Action::SelectFunction { address, extend }
            }
            Intent::Instrument { address } => Action::Instrument(address),
            Intent::Uninstrument { address } => Action::Uninstrument(address),
            Intent::InstrumentAll { addresses } => Action::InstrumentAll(addresses.into()),
            Intent::UninstrumentAll { addresses } => Action::UninstrumentAll(addresses.into()),
            Intent::SetLaunch {
                program,
                args,
                cwd,
                env,
            } => Action::SetLaunch(crate::launch::spec(&program, &args, cwd.as_deref(), &env)),
            Intent::SetLaunchField { field, text } => Action::SetLaunchField {
                field,
                text: text.into(),
            },
            Intent::Launch => Action::Launch,
            Intent::Kill => Action::Kill,
            Intent::Quit => Action::Quit,
            Intent::Copy { text } => Action::Copy(text.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flambe_core as core;

    use core::viewport::Viewport;

    fn parse(s: &str) -> Action {
        Action::from(serde_json::from_str::<Intent>(s).unwrap())
    }

    #[test]
    fn a_call_is_selected_with_no_viewport_unless_given_one() {
        let Action::SelectCall {
            call: Some(call),
            viewport: None,
        } = parse(r#"{"SelectCall":{"thread":7,"depth":1,"index":0}}"#)
        else {
            panic!("a call, with no viewport");
        };
        assert_eq!(call.thread.0, 7);
        assert_eq!(call.depth, 1);
    }

    #[test]
    fn a_viewport_with_no_fields_is_its_name() {
        assert_eq!(
            parse(r#"{"SetViewport":{"viewport":"Fit"}}"#),
            Action::SetViewport(Viewport::Fit)
        );
    }

    #[test]
    fn a_function_selection_extends_only_when_asked() {
        assert_eq!(
            parse(r#"{"SelectFunction":{"address":16}}"#),
            Action::SelectFunction {
                address: 16,
                extend: false
            }
        );
        assert_eq!(
            parse(r#"{"SelectFunction":{"address":32,"extend":true}}"#),
            Action::SelectFunction {
                address: 32,
                extend: true
            }
        );
        assert_eq!(
            parse(r#"{"InstrumentAll":{"addresses":[16,32]}}"#),
            Action::InstrumentAll([16, 32].into())
        );
    }

    #[test]
    fn a_frame_selection_extends_only_when_asked() {
        let frame = |stack, frame| Some(FrameRef { stack, frame });
        assert_eq!(
            parse(r#"{"SelectFrame":{"stack":1,"frame":0}}"#),
            Action::SelectFrame {
                frame: frame(1, 0),
                extend: false
            }
        );
        assert_eq!(
            parse(r#"{"SelectFrame":{"stack":0,"frame":2,"extend":true}}"#),
            Action::SelectFrame {
                frame: frame(0, 2),
                extend: true
            }
        );
    }
}

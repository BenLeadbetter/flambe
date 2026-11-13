//! The flame graph's placeholder, from its props alone.

mod support;

use flambe_app::{Action, Probe};
use flambe_aquisition::ProbeId;
use flambe_tui::Component;
use flambe_tui::calls::{InstrumentedCalls, Props};

use support::{apply, buffer, text};

fn screen(props: Props) -> String {
    text(&buffer(60, 6, |f, area| {
        InstrumentedCalls::render(&props, &mut (), f, area)
    }))
}

#[test]
fn with_nothing_instrumented_it_says_where_to_choose() {
    let text = screen(Props {
        attached: true,
        ..Props::default()
    });
    assert!(text.contains("Nothing instrumented"), "{text}");
    assert!(text.contains("[i] instrument"), "{text}");
}

#[test]
fn it_counts_the_instrumented_set_and_the_calls() {
    let text = screen(Props {
        attached: true,
        instrumented: 2,
        pending: 1,
        calls: Some(1234),
    });
    assert!(
        text.contains("2 functions instrumented, 1 changing"),
        "{text}"
    );
    assert!(text.contains("1234 calls in this capture"), "{text}");

    let text = screen(Props {
        attached: true,
        instrumented: 1,
        pending: 0,
        calls: None,
    });
    assert!(text.contains("1 function instrumented"), "{text}");
    assert!(text.contains("Press space to record"), "{text}");
}

#[test]
fn props_count_only_probes_on_the_target_as_instrumented() {
    let mut model = support::recorded(vec![], 0, false);
    model = apply(
        model,
        [
            Action::Instrument(1),
            Action::Instrumented {
                address: 1,
                probe: ProbeId(0),
            },
            Action::Instrument(2),
        ],
    );
    let props = InstrumentedCalls::props(&model);
    assert_eq!((props.instrumented, props.pending), (1, 1));
    assert!(props.attached);
    assert_eq!(model.instrumented.get(&2), Some(&Probe::Adding));
}

//! Gecko interop: the structural contract, and what survives a round trip.
//!
//! Two different jobs here, and they catch different things.
//!
//! [`validate`] checks the *internal consistency* of an exported profile —
//! every index in range, every column as long as its table says, every interval
//! ordered. It cannot tell us the Firefox Profiler will accept the file; only
//! loading it can do that, and `docs/m2-profile-model.md` records that
//! separately. What it can do is catch the malformed export that a human
//! spot-check would wave through, which is the failure mode this format
//! invites: it is nine parallel arrays of integers, and an off-by-one in any of
//! them still looks like a profile.
//!
//! The round-trip tests check the *other* direction: that our reader and writer
//! agree, and — just as important — that they agree about what is lost.

use std::sync::Arc;

use flambe_acquisition as acquisition;
use flambe_core as core;

use acquisition::backend::FunctionSpec;
use acquisition::gecko::schema::{PROCESSED_PROFILE_VERSION, Profile, category, frame_flag, phase};
use acquisition::gecko::{GeckoError, export, import, to_json};
use acquisition::{CallTree, RenderOptions, render};
use core::{Capture, ThreadId, Window, calls};

mod support;

use support::fake_backend::{BASE, Scripted, session_with};

fn sampled(thread: u32, timestamp: u64, leaf: u64) -> Scripted {
    Scripted::Sample {
        thread,
        timestamp,
        frames: vec![BASE + leaf, BASE + 0x40, BASE + 0x60],
    }
}

/// A capture with two threads, a branch, an instrumented function with complete
/// calls, and one call the capture only saw half of.
fn busy_capture() -> Arc<Capture> {
    let mut session = session_with(
        vec![
            sampled(259, 1_000_000, 0x20),
            sampled(259, 2_000_000, 0x20),
            sampled(259, 3_000_000, 0x30),
            sampled(7171, 2_500_000, 0x30),
            Scripted::Enter(0, 259, 1_100_000),
            Scripted::Exit(0, 259, 1_900_000),
            Scripted::Enter(0, 259, 2_100_000),
            Scripted::Exit(0, 259, 2_400_000),
            // Entered and never returned before the capture froze.
            Scripted::Enter(0, 7171, 2_600_000),
        ],
        0,
    );
    session
        .instrument(&FunctionSpec::Address(BASE + 0x20))
        .expect("instrument");
    session.start_capture().expect("start");
    session.freeze().expect("freeze")
}

// -- the structural contract ---------------------------------------------------

/// Assert every internal invariant of a processed profile, or explain which one
/// broke.
fn validate(profile: &Profile) {
    let shared = &profile.shared;
    let strings = shared.string_array.len();

    assert_eq!(
        profile.meta.preprocessed_profile_version, PROCESSED_PROFILE_VERSION,
        "the version is pinned; bumping it is a deliberate act that needs re-verifying \
         against the profiler"
    );

    // Column lengths agree with the length each table declares. A short column
    // is the classic way to write a table that parses and then reads garbage.
    let funcs = &shared.func_table;
    for (name, len) in [
        ("name", funcs.name.len()),
        ("isJS", funcs.is_js.len()),
        ("relevantForJS", funcs.relevant_for_js.len()),
        ("resource", funcs.resource.len()),
        ("source", funcs.source.len()),
    ] {
        assert_eq!(len, funcs.length, "funcTable.{name} is the wrong length");
    }
    let frames = &shared.frame_table;
    for (name, len) in [
        ("func", frames.func.len()),
        ("category", frames.category.len()),
        ("address", frames.address.len()),
        ("lib", frames.lib.len()),
        ("nativeSymbol", frames.native_symbol.len()),
        ("flags", frames.flags.len()),
    ] {
        assert_eq!(len, frames.length, "frameTable.{name} is the wrong length");
    }
    let stacks = &shared.stack_table;
    assert_eq!(stacks.frame.len(), stacks.length);
    assert_eq!(stacks.prefix_offset.len(), stacks.length);

    // Every index points at something.
    for (i, &name) in funcs.name.iter().enumerate() {
        assert!(
            (name as usize) < strings,
            "funcTable.name[{i}] = {name} is past the end of stringArray"
        );
    }
    for (i, &resource) in funcs.resource.iter().enumerate() {
        if resource != -1 {
            assert!(
                (resource as usize) < shared.resource_table.length,
                "funcTable.resource[{i}] = {resource} is not a resource"
            );
        }
    }
    for (i, &func) in frames.func.iter().enumerate() {
        assert!(
            (func as usize) < funcs.length,
            "frameTable.func[{i}] = {func} is not a function"
        );
    }
    for (i, &category) in frames.category.iter().enumerate() {
        assert!(
            (category as usize) < profile.meta.categories.len(),
            "frameTable.category[{i}] = {category} is not a category"
        );
    }
    // v71: a column only means something where its flag bit says so, and those
    // are the only places it has to point at something.
    let known = frame_flag::IS_INLINED
        | frame_flag::HAS_ADDRESS
        | frame_flag::HAS_CATEGORY
        | frame_flag::HAS_NATIVE_SYMBOL
        | frame_flag::HAS_LINE
        | frame_flag::HAS_COLUMN
        | frame_flag::HAS_ORIGINAL_LOCATION;
    for (i, &flags) in frames.flags.iter().enumerate() {
        assert_eq!(
            flags & !known,
            0,
            "frameTable.flags[{i}] = {flags:#x} has unknown bits"
        );
        if flags & frame_flag::HAS_ADDRESS != 0 {
            let lib = frames.lib[i];
            assert!(
                lib >= 0,
                "frameTable.lib[{i}] = {lib} is negative, but HasAddress is set"
            );
            assert!(
                (lib as usize) < profile.libs.len(),
                "frameTable.lib[{i}] = {lib} is not a lib, but HasAddress is set"
            );
        }
        if flags & frame_flag::HAS_ORIGINAL_LOCATION != 0 {
            let original = frames.original_location[i];
            assert!(
                original >= 0,
                "frameTable.originalLocation[{i}] = {original} is negative"
            );
            assert!(
                (original as usize) < shared.source_location_table.length,
                "frameTable.originalLocation[{i}] = {original} has nothing to point at"
            );
        }
    }
    for (i, &frame) in stacks.frame.iter().enumerate() {
        assert!(
            (frame as usize) < frames.length,
            "stackTable.frame[{i}] = {frame} is not a frame"
        );
    }

    // `prefixOffset` is a distance backwards, and following it must terminate.
    for (i, &offset) in stacks.prefix_offset.iter().enumerate() {
        assert!(
            offset as usize <= i,
            "stackTable.prefixOffset[{i}] = {offset} points before the table, or forwards"
        );
    }

    for thread in &profile.threads {
        let samples = &thread.samples;
        assert_eq!(samples.stack.len(), samples.length);
        assert_eq!(samples.weight.len(), samples.length);
        assert_eq!(samples.thread_cpu_delta.len(), samples.length);
        assert_eq!(
            samples.time_deltas.len(),
            samples.length,
            "the timeDeltas column is what carries sample times"
        );
        for (i, &stack) in samples.stack.iter().enumerate() {
            if let Some(stack) = stack {
                assert!(
                    (stack as usize) < stacks.length,
                    "thread {}: samples.stack[{i}] = {stack} is not a stack",
                    thread.tid
                );
            }
        }
        // Deltas are non-negative, which is the same statement as "the timeline
        // moves forwards".
        for (i, &delta) in samples.time_deltas.iter().enumerate() {
            assert!(
                delta >= 0.0,
                "thread {}: timeDeltas[{i}] = {delta} runs backwards",
                thread.tid
            );
        }

        let markers = &thread.markers;
        assert_eq!(markers.name.len(), markers.length);
        assert_eq!(markers.phase.len(), markers.length);
        assert_eq!(markers.start_time.len(), markers.length);
        assert_eq!(markers.end_time.len(), markers.length);
        assert_eq!(markers.data.len(), markers.length);
        for i in 0..markers.length {
            assert!(
                (markers.name[i] as usize) < strings,
                "thread {}: markers.name[{i}] is past the end of stringArray",
                thread.tid
            );
            assert!(
                markers.phase[i] <= phase::INTERVAL_END,
                "thread {}: markers.phase[{i}] is not a phase",
                thread.tid
            );
            if markers.phase[i] == phase::INTERVAL {
                assert!(
                    markers.start_time[i] <= markers.end_time[i],
                    "thread {}: marker {i} ends before it starts",
                    thread.tid
                );
            }
        }

        assert!(
            thread.tid.parse::<u32>().is_ok(),
            "tid is a string in this format, but it still has to be a number"
        );
        assert!(thread.pid.parse::<u32>().is_ok());
    }

    assert!(
        profile
            .meta
            .marker_schema
            .iter()
            .any(|s| s.name == "FlambeCall"),
        "markers without a registered schema render as nothing useful"
    );
}

#[test]
fn an_exported_profile_is_internally_consistent() {
    let capture = busy_capture();
    let (profile, report) = export(&capture, &Window::all());
    validate(&profile);

    assert_eq!(report.threads, 2);
    assert_eq!(report.samples, 4);
    assert_eq!(report.call_markers, 2, "two complete calls");
    assert_eq!(report.half_call_markers, 1, "one that never returned");
}

#[test]
fn an_empty_capture_still_exports_a_valid_profile() {
    let mut session = session_with(vec![], 0);
    session.start_capture().expect("start");
    let capture = session.freeze().expect("freeze");
    let (profile, report) = export(&capture, &Window::all());
    validate(&profile);
    assert_eq!(report.samples, 0);
    assert_eq!(report.threads, 0);
}

#[test]
fn the_exported_json_parses_back_into_the_same_profile() {
    let capture = busy_capture();
    let (json, _) = to_json(&capture, &Window::all()).expect("serialise");
    let parsed: Profile = serde_json::from_str(&json).expect("deserialise");
    validate(&parsed);
    // The one field that decides whether the profiler will even try.
    assert!(json.contains("\"preprocessedProfileVersion\": 71"));
    // Two field names it is easy to get wrong, pinned here rather than in prose.
    assert!(json.contains("\"prefixOffset\""), "not `prefix`");
    // Checked by path: the samples column has the same name, so a bare
    // `contains` passed while `meta.sampleUnits` was spelt `threadCpuDelta`.
    let raw: serde_json::Value = serde_json::from_str(&json).expect("json");
    assert_eq!(raw["meta"]["sampleUnits"]["threadCPUDelta"], "ns");
    assert!(raw["threads"][0]["samples"]["threadCPUDelta"].is_array());
    assert!(raw["shared"]["frameTable"]["innerWindowID"].is_array());
}

#[test]
fn every_frame_states_its_category_so_instrumented_code_is_coloured() {
    let capture = busy_capture();
    let (profile, _) = export(&capture, &Window::all());
    let frames = &profile.shared.frame_table;
    let instrumented = capture.meta().instrumented[0];

    for i in 0..frames.length {
        // Without the flag the profiler ignores `category` and the frame takes
        // its caller's instead, which is how every frame came out "Other".
        assert_ne!(
            frames.flags[i] & frame_flag::HAS_CATEGORY,
            0,
            "frame {i} does not set HasCategory"
        );
        // Flambé writes no libs, so no address can be claimed.
        assert_eq!(
            frames.flags[i] & frame_flag::HAS_ADDRESS,
            0,
            "frame {i} claims an address without a lib"
        );
        let expected = if frames.func[i] == instrumented.0 {
            category::INSTRUMENTED
        } else {
            category::OTHER
        };
        assert_eq!(frames.category[i], expected, "frame {i}");
    }
    assert!(
        frames.category.contains(&category::INSTRUMENTED),
        "the instrumented function is one of the frames"
    );
}

// -- the round trip ------------------------------------------------------------

#[test]
fn a_round_trip_preserves_the_call_tree_exactly() {
    let original = busy_capture();
    let (profile, _) = export(&original, &Window::all());
    let (reimported, report) = import(&profile).expect("import");

    let before = render(
        &CallTree::build(&original, &Window::all()),
        &original,
        &RenderOptions::default(),
    );
    let after = render(
        &CallTree::build(&reimported, &Window::all()),
        &reimported,
        &RenderOptions::default(),
    );
    assert_eq!(
        before, after,
        "the projection must not notice the round trip"
    );
    assert!(before.contains("fake+0x60()"), "and it must be a real tree");

    assert!(report.had_flambe_metadata);
    assert_eq!(report.threads, 2);
    assert_eq!(report.samples, 4);
}

#[test]
fn a_round_trip_preserves_exact_calls_including_their_timestamps() {
    let original = busy_capture();
    let (profile, _) = export(&original, &Window::all());
    let (reimported, _) = import(&profile).expect("import");

    let before = calls(&original, &Window::all());
    let after = calls(&reimported, &Window::all());

    assert_eq!(before.calls.len(), after.calls.len());
    for (a, b) in before.calls.iter().zip(after.calls.iter()) {
        assert_eq!(a.thread, b.thread);
        assert_eq!(
            (a.start, a.end),
            (b.start, b.end),
            "timestamps survive the trip through relative milliseconds"
        );
        assert_eq!(
            original.function_name(a.func),
            reimported.function_name(b.func)
        );
    }
    assert_eq!(
        before.unclosed.len(),
        after.unclosed.len(),
        "a call the capture only half saw is still only half seen"
    );
}

/// The Apple Silicon clock ticks every ~42ns, so a callee and its caller
/// returning back to back routinely share a timestamp. Live, arrival order
/// keeps them apart; a Gecko marker has no arrival order, only an interval, so
/// the importer has to recover the nesting from the intervals themselves.
#[test]
fn a_round_trip_keeps_nested_calls_that_end_on_the_same_nanosecond() {
    let mut session = session_with(
        vec![
            // outer [1.0ms, 2.0ms] contains inner [1.1ms, 2.0ms]; and a second
            // pair that also starts together, [3.0ms, 4.0ms] around [3.0ms, 3.5ms].
            Scripted::Enter(0, 259, 1_000_000),
            Scripted::Enter(1, 259, 1_100_000),
            Scripted::Exit(1, 259, 2_000_000),
            Scripted::Exit(0, 259, 2_000_000),
            Scripted::Enter(0, 259, 3_000_000),
            Scripted::Enter(1, 259, 3_000_000),
            Scripted::Exit(1, 259, 3_500_000),
            Scripted::Exit(0, 259, 4_000_000),
        ],
        0,
    );
    for leaf in [0x20, 0x30] {
        session
            .instrument(&FunctionSpec::Address(BASE + leaf))
            .expect("instrument");
    }
    session.start_capture().expect("start");
    let original = session.freeze().expect("freeze");

    let before = calls(&original, &Window::all());
    assert_eq!((before.calls.len(), before.unclosed.len()), (4, 0));

    let (profile, _) = export(&original, &Window::all());
    let (reimported, _) = import(&profile).expect("import");
    let after = calls(&reimported, &Window::all());

    assert_eq!(after.unclosed.len(), 0, "{:?}", after.unclosed);
    let shape = |m: &core::CallMatch, c: &Capture| -> Vec<_> {
        m.calls
            .iter()
            .map(|k| (c.function_name(k.func).to_string(), k.start, k.end, k.depth))
            .collect()
    };
    assert_eq!(shape(&before, &original), shape(&after, &reimported));
}

#[test]
fn a_round_trip_keeps_the_metadata_gecko_itself_has_no_room_for() {
    let mut session = session_with(vec![Scripted::Enter(0, 259, 1_000_000)], 9);
    session
        .instrument(&FunctionSpec::Address(BASE + 0x20))
        .expect("instrument");
    session.start_capture().expect("start");
    let original = session.freeze().expect("freeze");

    let (profile, export_report) = export(&original, &Window::all());
    let (reimported, _) = import(&profile).expect("import");

    // None of this is expressible in the format itself, which is why the export
    // report counts it — and why it survives only between our own reader and
    // writer, through the private `meta.flambe` key.
    assert_eq!(export_report.dropped_events_not_representable, 9);
    assert_eq!(
        reimported.dropped(),
        9,
        "a lossy capture must keep saying so"
    );
    assert_eq!(
        reimported.meta().instrumented.len(),
        original.meta().instrumented.len()
    );
    assert_eq!(
        reimported.meta().probe_cost.nanos_per_boundary(),
        original.meta().probe_cost.nanos_per_boundary()
    );
    assert_eq!(&*reimported.meta().backend, &*original.meta().backend);
}

#[test]
fn the_profilers_own_threads_are_still_flagged_after_a_round_trip() {
    let mut session = session_with(
        vec![
            sampled(259, 1_000_000, 0x20),
            Scripted::AgentSample {
                thread: 999,
                timestamp: 1_500_000,
                frames: vec![BASE + 0x80, BASE + 0x60],
            },
        ],
        0,
    );
    session.start_capture().expect("start");
    let original = session.freeze().expect("freeze");

    let (profile, _) = export(&original, &Window::all().with_agent_threads());
    let (reimported, _) = import(&profile).expect("import");

    assert!(
        reimported
            .thread(ThreadId(999))
            .expect("agent thread")
            .is_agent,
        "otherwise the profiler's own overhead silently becomes the program's"
    );
    assert_eq!(
        CallTree::build(&reimported, &Window::all()).total_samples(),
        1,
        "and the default window still excludes it"
    );
}

#[test]
fn scheduling_state_does_not_survive_and_the_report_says_so() {
    let original = busy_capture();
    let (profile, export_report) = export(&original, &Window::all());
    let (reimported, import_report) = import(&profile).expect("import");

    // The ingest path records a ThreadSwitch alongside every sample.
    assert_eq!(export_report.thread_switches_folded, 4);
    assert_eq!(
        original.counts().thread_switches,
        4,
        "they were in the capture on the way in"
    );
    assert_eq!(
        reimported.counts().thread_switches,
        0,
        "and they are not in it on the way back"
    );
    assert_eq!(import_report.run_states_not_recovered, 4);
}

#[test]
fn a_window_narrows_the_events_but_keeps_the_threads() {
    let capture = busy_capture();
    let (whole, whole_report) = export(&capture, &Window::all());
    let (early, report) = export(&capture, &Window::all().between(0, 1_500_000));
    validate(&early);

    assert_eq!(whole_report.samples, 4);
    assert_eq!(report.samples, 1, "only the sample inside the window");

    // A thread that was idle for the window still existed, so it keeps its lane
    // and the lane is empty. Dropping it would make a zoomed-in view claim the
    // thread did not exist, which is a different and wrong statement.
    assert_eq!(early.threads.len(), whole.threads.len());
    let empty = early
        .threads
        .iter()
        .filter(|t| t.samples.length == 0)
        .count();
    assert_eq!(empty, 1);
}

// -- refusals ------------------------------------------------------------------

#[test]
fn a_profile_from_another_format_version_is_refused_rather_than_misread() {
    let capture = busy_capture();
    let (mut profile, _) = export(&capture, &Window::all());
    profile.meta.preprocessed_profile_version = 55;

    match import(&profile) {
        Err(GeckoError::UnsupportedVersion { found, expected }) => {
            assert_eq!(found, 55);
            assert_eq!(expected, PROCESSED_PROFILE_VERSION);
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn a_stack_table_pointing_at_nothing_is_an_error_not_a_guess() {
    let capture = busy_capture();
    let (mut profile, _) = export(&capture, &Window::all());
    profile.shared.stack_table.frame[0] = 9_999;

    assert!(
        matches!(import(&profile), Err(GeckoError::Malformed(_))),
        "a dangling frame index must not become a plausible tree"
    );
}

#[test]
fn markers_we_did_not_write_are_counted_rather_than_read_as_calls() {
    let capture = busy_capture();
    let (mut profile, _) = export(&capture, &Window::all());
    let markers = &mut profile.threads[0].markers;
    markers.category.push(0);
    markers.data.push(Some(serde_json::json!({
        "type": "RefreshDriverTick",
        "reason": "something Firefox cares about and we do not",
    })));
    markers.name.push(0);
    markers.phase.push(phase::INTERVAL);
    markers.start_time.push(0.0);
    markers.end_time.push(1.0);
    markers.length += 1;

    let (reimported, report) = import(&profile).expect("import");
    assert_eq!(report.markers_ignored, 1);
    assert_eq!(
        calls(&reimported, &Window::all()).calls.len(),
        2,
        "a RefreshDriverTick is not a function call"
    );
}

#[test]
fn a_foreign_profile_without_our_metadata_still_yields_a_call_tree() {
    let capture = busy_capture();
    let (mut profile, _) = export(&capture, &Window::all());
    // Strip everything only Flambé writes — what a samply or Firefox profile
    // would look like to us.
    profile.meta.flambe = None;
    for thread in &mut profile.threads {
        thread.markers = Default::default();
    }

    let (reimported, report) = import(&profile).expect("import");
    assert!(!report.had_flambe_metadata);
    let tree = CallTree::build(&reimported, &Window::all());
    assert_eq!(tree.total_samples(), 4);
    assert!(
        render(&tree, &reimported, &RenderOptions::default()).contains("fake+0x60()"),
        "the point of import is to render a call tree from someone else's profile"
    );

    // Without the origin, times are relative to the profile rather than to the
    // boot clock — correct durations, different absolute instants.
    assert_eq!(reimported.meta().started_at, 0);
    assert_eq!(reimported.duration(), capture.duration());
}

/// `(name, module, module_offset)` for every function, which is what a
/// function's identity is made of.
fn identities(capture: &Capture) -> Vec<(String, String, Option<u64>)> {
    let mut out: Vec<_> = capture
        .tables()
        .functions
        .iter()
        .map(|(id, f)| {
            (
                capture.function_name(id).to_owned(),
                capture.string(f.module).unwrap_or_default().to_owned(),
                f.module_offset,
            )
        })
        .collect();
    out.sort();
    out
}

#[test]
fn a_round_trip_keeps_each_functions_module_offset() {
    let capture = busy_capture();
    let (profile, _) = export(&capture, &Window::all());
    let (reimported, _) = import(&profile).expect("import");
    assert!(
        identities(&capture)
            .iter()
            .any(|(_, _, offset)| offset.is_some()),
        "the fixture has functions placed at an offset"
    );
    assert_eq!(identities(&reimported), identities(&capture));
}

#[test]
fn a_foreign_frame_address_counts_only_when_its_flag_says_so() {
    let capture = busy_capture();
    let (mut profile, _) = export(&capture, &Window::all());
    profile.meta.flambe = None;
    let frames = &mut profile.shared.frame_table;
    for i in 0..frames.length {
        frames.address[i] = 0x1000 + i as i64;
    }

    // Unflagged, the address is a placeholder and must not become an offset.
    let (reimported, _) = import(&profile).expect("import");
    for identity in identities(&reimported) {
        assert_eq!(identity.2, None, "{identity:?}");
    }

    // Flagged, it is the frame's real address relative to its lib.
    let frames = &mut profile.shared.frame_table;
    frames.flags[0] |= frame_flag::HAS_ADDRESS;
    let func = frames.func[0];
    let (reimported, _) = import(&profile).expect("import");
    let with_offset: Vec<_> = identities(&reimported)
        .into_iter()
        .filter_map(|(_, _, offset)| offset)
        .collect();
    assert_eq!(
        with_offset,
        vec![0x1000],
        "only frame 0 (func {func}) was flagged"
    );
}

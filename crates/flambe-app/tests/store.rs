//! The whole store, end to end, without a terminal or a live process.
//!
//! A real uniflow store on tokio, the real acquisition thread, and a real
//! `Session` whose backend is scripted. This is the test docs/design.md's split of
//! `flambe-app` from `flambe-tui` exists to make possible.

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use uniflow::Dispatch;

use flambe_acquisition as acquisition;
use flambe_app as app;

use acquisition::testing::{BASE, session_with};
use app::reducer::FIRST_MATCHES;
use app::{Acquisition, Action, Deps, Functions, Model, Phase, Probe, Severity, Store, store};

fn start_executor() {
    // NOTE: the executor is process-global and every test calls this; only the
    // first call wins, and the rest are harmless errors.
    let _ = uniflow::any_spawner::Executor::init_tokio();
}

fn fake_store() -> Store {
    start_executor();
    // NOTE: the scripted session is always pid 4242, whatever was asked for.
    let acquisition = Acquisition::spawn(Arc::new(|_pid| {
        Ok(session_with(support::three_states(), 0))
    }))
    .expect("acquisition thread");
    store(Deps::new(acquisition))
}

/// Wait for the model to satisfy `pred`, or fail with what it looked like.
async fn wait_until(store: &Store, what: &str, pred: impl Fn(&Model) -> bool) -> Model {
    use uniflow::Read;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let model = store.get();
        if pred(&model) {
            return model;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}; the model is {model:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn space_records_and_space_freezes_through_the_real_session() {
    use uniflow::Read;

    let store = fake_store();

    let generations = Arc::new(Mutex::new(Vec::new()));
    let seen = generations.clone();
    store.watch(move |model: &Model| {
        if let Some(capture) = &model.capture {
            let mut seen = seen.lock().unwrap();
            if seen.last() != Some(&capture.generation()) {
                seen.push(capture.generation());
            }
        }
    });

    store.dispatch(Action::Attach(4242));
    let model = wait_until(&store, "the attach", |m| m.phase == Phase::Idle).await;
    assert_eq!(model.target.clone().map(|t| t.pid), Some(4242));

    store.dispatch(Action::ToggleRecording);
    let model = wait_until(&store, "two snapshots", |m| {
        m.phase.is_recording() && m.capture.as_ref().is_some_and(|c| c.generation() >= 2)
    })
    .await;
    let recording = model.capture.clone().unwrap().id();

    store.dispatch(Action::ToggleRecording);
    let model = wait_until(&store, "the freeze", |m| m.phase == Phase::Idle).await;
    let frozen = model.capture.clone().expect("a frozen capture");
    assert_eq!(frozen.id(), recording);
    assert!(frozen.is_frozen());
    assert_eq!(
        frozen.counts().thread_switches,
        3,
        "exactly the scripted thread states"
    );

    // The poll loop has stopped: nothing replaces the frozen capture.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(Arc::ptr_eq(store.get().capture.as_ref().unwrap(), &frozen));

    let generations = generations.lock().unwrap().clone();
    for pair in generations.windows(2) {
        assert!(pair[0] < pair[1], "generations only rise: {generations:?}");
    }
    assert!(
        generations.len() >= 3,
        "several snapshots and a freeze: {generations:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn recording_again_makes_a_new_capture() {
    let store = fake_store();
    store.dispatch(Action::Attach(4242));
    wait_until(&store, "the attach", |m| m.phase == Phase::Idle).await;

    let mut ids = Vec::new();
    for _ in 0..2 {
        store.dispatch(Action::ToggleRecording);
        wait_until(&store, "recording", |m| {
            m.phase.is_recording() && m.capture.is_some()
        })
        .await;
        store.dispatch(Action::ToggleRecording);
        let model = wait_until(&store, "the freeze", |m| m.phase == Phase::Idle).await;
        ids.push(model.capture.clone().unwrap().id());
    }
    assert_ne!(ids[0], ids[1]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_attach_is_a_notice_not_a_crash() {
    start_executor();
    let acquisition = Acquisition::spawn(Arc::new(|pid| {
        Err(acquisition::AcquisitionError::Attach {
            pid,
            message: "no such process".into(),
        })
    }))
    .expect("acquisition thread");
    let store = store(Deps::new(acquisition));

    store.dispatch(Action::Attach(1));
    let model = wait_until(&store, "the failure", |m| m.notice.is_some()).await;
    assert_eq!(model.phase, Phase::Detached);
    let notice = model.notice.clone().unwrap();
    assert_eq!(notice.severity, Severity::Error);
    assert!(
        notice.message.contains("no such process"),
        "{}",
        notice.message
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn quitting_mid_recording_detaches_and_finishes() {
    let store = fake_store();
    store.dispatch(Action::Attach(4242));
    wait_until(&store, "the attach", |m| m.phase == Phase::Idle).await;
    store.dispatch(Action::ToggleRecording);
    wait_until(&store, "recording", |m| m.phase.is_recording()).await;

    store.dispatch(Action::Quit);
    wait_until(&store, "the detach", |m: &Model| m.finished()).await;
}

/// Issue #1: the target exiting mid-recording ends the session, keeps what was
/// drained, and leaves nothing for a quit to wait on.
#[tokio::test(flavor = "multi_thread")]
async fn the_target_exiting_mid_recording_ends_the_session_and_keeps_the_capture() {
    start_executor();
    let acquisition = Acquisition::spawn(Arc::new(|_pid| {
        let mut script = support::three_states();
        script.push(acquisition::testing::Scripted::TargetExits);
        Ok(session_with(script, 0))
    }))
    .expect("acquisition thread");
    let store = store(Deps::new(acquisition));

    store.dispatch(Action::Attach(4242));
    wait_until(&store, "the attach", |m| m.phase == Phase::Idle).await;
    store.dispatch(Action::ToggleRecording);
    let model = wait_until(&store, "the session to end", |m| m.phase == Phase::Detached).await;

    assert!(model.target.is_none());
    let notice = model.notice.clone().expect("a notice");
    assert_eq!(notice.severity, Severity::Error);
    assert!(notice.message.contains("has exited"), "{}", notice.message);
    let capture = model.capture.clone().expect("the capture is kept");
    assert!(capture.is_frozen());
    assert_eq!(capture.counts().thread_switches, 3);

    store.dispatch(Action::Quit);
    wait_until(&store, "the quit", |m: &Model| m.finished()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn attaching_reads_the_functions_and_i_instruments_one_on_the_session() {
    start_executor();
    let acquisition = Acquisition::spawn(Arc::new(|_pid| {
        Ok(session_with(support::three_states(), 0))
    }))
    .expect("acquisition thread");
    let mut deps = Deps::new(acquisition);
    let read_from = Arc::new(Mutex::new(None));
    let seen = read_from.clone();
    // The scripted backend's module has no file, so the real reader
    // would fail. This stands in for it, and records what it was asked for.
    deps.functions = Arc::new(move |module| {
        *seen.lock().unwrap() = Some(module.name.to_string());
        // NOTE: at the module's base, as the real reader reads them.
        let entry = acquisition::FunctionEntry {
            name: "update_scene".into(),
            address: BASE + 0x1000,
        };
        Ok(acquisition::FunctionList::new(module.name.clone(), vec![entry]).with_base(module.base))
    });
    let store = store(deps);

    store.dispatch(Action::Attach(4242));
    let model = wait_until(&store, "the functions", |m| {
        matches!(m.functions, Functions::Loaded(_))
    })
    .await;
    assert_eq!(read_from.lock().unwrap().as_deref(), Some("fake"));
    assert_eq!(model.browser.selected, Some(BASE + 0x1000));

    store.dispatch(Action::Instrument(BASE + 0x1000));
    let model = wait_until(&store, "the probe", |m| {
        matches!(m.instrumented.get(&fake(0x1000)), Some(Probe::On(_)))
    })
    .await;
    assert!(model.notice.is_none(), "{:?}", model.notice);

    store.dispatch(Action::Uninstrument(BASE + 0x1000));
    wait_until(&store, "the probe to come off", |m| {
        m.instrumented.is_empty()
    })
    .await;

    store.dispatch(Action::Quit);
    wait_until(&store, "the quit", |m: &Model| m.finished()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_puts_a_probe_on_each_function_and_takes_them_all_off() {
    start_executor();
    let acquisition = Acquisition::spawn(Arc::new(|_pid| {
        Ok(session_with(support::three_states(), 0))
    }))
    .expect("acquisition thread");
    let mut deps = Deps::new(acquisition);
    let addresses = [BASE + 0x1000, BASE + 0x2000, BASE + 0x3000];
    deps.functions = Arc::new(move |module| {
        let entries =
            addresses
                .iter()
                .enumerate()
                .map(|(i, &address)| acquisition::FunctionEntry {
                    name: format!("f{i}").into(),
                    address,
                });
        Ok(
            acquisition::FunctionList::new(module.name.clone(), entries.collect())
                .with_base(module.base),
        )
    });
    let store = store(deps);

    store.dispatch(Action::Attach(4242));
    wait_until(&store, "the functions", |m| {
        matches!(m.functions, Functions::Loaded(_))
    })
    .await;

    store.dispatch(Action::InstrumentAll(addresses.into()));
    let model = wait_until(&store, "every probe", |m| {
        addresses.iter().all(|&address| {
            matches!(
                m.instrumented.get(&fake(address - BASE)),
                Some(Probe::On(_))
            )
        })
    })
    .await;
    assert!(model.notice.is_none(), "{:?}", model.notice);

    store.dispatch(Action::UninstrumentAll(addresses.into()));
    wait_until(&store, "every probe to come off", |m| {
        m.instrumented.is_empty()
    })
    .await;

    store.dispatch(Action::Quit);
    wait_until(&store, "the quit", |m: &Model| m.finished()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_filter_is_scanned_off_the_store_and_its_answer_arrives_in_two_parts() {
    use uniflow::Read;

    start_executor();
    let acquisition = Acquisition::spawn(Arc::new(|_pid| {
        Ok(session_with(support::three_states(), 0))
    }))
    .expect("acquisition thread");
    let mut deps = Deps::new(acquisition);
    // Enough functions that a scan reports its first matches before the rest:
    // `f00000` to `f19999`.
    deps.functions = Arc::new(|module| {
        let entries = (0..20_000u64).map(|i| acquisition::FunctionEntry {
            name: format!("f{i:05}").into(),
            address: BASE + i,
        });
        Ok(
            acquisition::FunctionList::new(module.name.clone(), entries.collect())
                .with_base(module.base),
        )
    });
    let store = store(deps);

    let partials = Arc::new(Mutex::new(Vec::new()));
    let seen = partials.clone();
    store.watch(move |model: &Model| {
        if model.browser.partial {
            let rows = model.browser.shown.len(20_000);
            seen.lock()
                .unwrap()
                .push((model.browser.shown_for.to_string(), rows));
        }
    });

    store.dispatch(Action::Attach(4242));
    wait_until(&store, "the functions", |m| {
        matches!(m.functions, Functions::Loaded(_))
    })
    .await;

    store.dispatch(Action::SetFilter("f".into()));
    // The dispatch is asynchronous, so wait for the filter itself too.
    let settled = |m: &Model, filter: &str| &*m.browser.filter == filter && !m.browser.pending();
    let model = wait_until(&store, "the scan", |m| settled(m, "f")).await;
    assert_eq!(&*model.browser.shown_for, "f");
    assert_eq!(model.browser.shown.len(20_000), 20_000);
    let partials = std::mem::take(&mut *partials.lock().unwrap());
    assert!(!partials.is_empty(), "the first matches came ahead");
    for (filter, rows) in partials {
        assert_eq!(filter, "f");
        assert!((FIRST_MATCHES..20_000).contains(&rows), "{rows}");
    }

    // Typed faster than a scan answers: only the last filter's answer stays.
    for filter in ["f1", "f12", "f123"] {
        store.dispatch(Action::SetFilter(filter.into()));
    }
    let model = wait_until(&store, "the last scan", |m| settled(m, "f123")).await;
    assert_eq!(&*model.browser.filter, "f123");
    assert_eq!(model.browser.shown.len(20_000), 100, "f12300 to f12399");
    assert_eq!(model.browser.selected, Some(BASE + 12_300));

    store.dispatch(Action::Quit);
    wait_until(&store, "the quit", |m: &Model| m.finished()).await;
}

/// The function `offset` into the fake target's module.
fn fake(offset: u64) -> app::Function {
    app::Function {
        module: "fake".into(),
        offset,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_to_launch_has_its_functions_read_from_its_file_at_0() {
    start_executor();
    let acquisition = Acquisition::spawn(Arc::new(|_pid| {
        Ok(session_with(support::three_states(), 0))
    }))
    .expect("acquisition thread");
    let mut deps = Deps::new(acquisition);
    let asked = Arc::new(Mutex::new(None));
    let seen = asked.clone();
    deps.functions = Arc::new(move |module| {
        *seen.lock().unwrap() = Some(module.clone());
        let entry = acquisition::FunctionEntry {
            name: "main".into(),
            address: 0x3f00,
        };
        Ok(acquisition::FunctionList::new(module.name.clone(), vec![entry]).with_base(module.base))
    });
    let store = store(deps);

    // Any file will do: the reader above stands in for reading it.
    let program = std::env::current_exe().expect("this test's own path");
    let program = program.to_str().expect("a UTF-8 path");
    store.dispatch(Action::from(app::Intent::SetLaunch {
        program: program.into(),
        args: vec![],
        cwd: None,
        env: vec![],
    }));
    let model = wait_until(&store, "the functions", |m| {
        matches!(m.functions, Functions::Loaded(_))
    })
    .await;
    let module = asked.lock().unwrap().clone().expect("a module was read");
    let file = std::path::Path::new(program).file_name().unwrap();
    assert_eq!(*module.name, *file.to_string_lossy());
    assert_eq!(module.base, 0, "read as if loaded at 0");
    assert_eq!(model.browser.selected, Some(0x3f00));

    store.dispatch(Action::Instrument(0x3f00));
    let model = wait_until(&store, "the choice", |m| !m.instrumented.is_empty()).await;
    let chosen = app::Function {
        module: module.name.clone(),
        offset: 0x3f00,
    };
    assert_eq!(model.instrumented.get(&chosen), Some(&Probe::Chosen));
}

// ── Launching ────────────────────────────────────────────────────────────────

type Script = Arc<Mutex<Vec<acquisition::testing::Scripted>>>;

/// A store that launches a scripted program, with this test's own executable
/// set to launch and `main` at 0x1000 in it, and the script of the program
/// it launched last.
async fn launching_store() -> (Store, Arc<Mutex<Option<Script>>>) {
    launching_store_listing(None).await
}

/// [`launching_store`], its functions listed as `module`'s if given.
async fn launching_store_listing(
    module: Option<&'static str>,
) -> (Store, Arc<Mutex<Option<Script>>>) {
    start_executor();
    let script: Arc<Mutex<Option<Script>>> = Arc::default();
    let launched = script.clone();
    let acquisition = Acquisition::spawn_with(
        Arc::new(|_pid| Ok(session_with(support::three_states(), 0))),
        Arc::new(move |_spec| {
            let backend = acquisition::testing::FakeBackend::launched(support::three_states(), 0);
            *launched.lock().unwrap() = Some(backend.script());
            acquisition::Session::with_backend(acquisition::testing::PID, Box::new(backend))
        }),
    )
    .expect("acquisition thread");
    let mut deps = Deps::new(acquisition);
    deps.functions = Arc::new(move |read| {
        let entry = acquisition::FunctionEntry {
            name: "main".into(),
            address: 0x1000,
        };
        let name = module.map_or_else(|| read.name.clone(), Arc::from);
        Ok(acquisition::FunctionList::new(name, vec![entry]).with_base(read.base))
    });
    let store = store(deps);

    let program = std::env::current_exe().expect("this test's own path");
    store.dispatch(Action::from(app::Intent::SetLaunch {
        program: program.to_str().expect("a UTF-8 path").into(),
        args: vec![],
        cwd: None,
        env: vec![],
    }));
    wait_until(&store, "the program's functions", |m| {
        matches!(m.functions, Functions::Loaded(_))
    })
    .await;
    (store, script)
}

/// Make the program launched last exit.
fn exit(script: &Mutex<Option<Script>>) {
    let script = script
        .lock()
        .unwrap()
        .clone()
        .expect("a program was launched");
    script
        .lock()
        .unwrap()
        .push(acquisition::testing::Scripted::TargetExits);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_launched_program_is_recorded_until_it_exits() {
    let (store, script) = launching_store().await;
    store.dispatch(Action::Instrument(0x1000));
    store.dispatch(Action::Launch);
    let model = wait_until(&store, "the run", |m| m.phase.is_recording()).await;
    assert!(model.launched());
    // The program's file and the scripted module go by different names: the
    // chosen function goes on in the module all the same.
    assert!(
        model
            .instrumented
            .values()
            .all(|p| matches!(p, Probe::On(_))),
        "{:?}",
        model.instrumented
    );

    exit(&script);
    let model = wait_until(&store, "the exit", |m| {
        matches!(m.phase, Phase::Exited { .. })
    })
    .await;
    assert_eq!(model.notice, None);
    let capture = model.capture.clone().expect("the run's capture");
    assert!(capture.is_frozen());
    assert_eq!(capture.counts().thread_switches, 3);
    assert!(model.instrumented.values().all(|p| *p == Probe::Chosen));

    store.dispatch(Action::Quit);
    wait_until(&store, "the quit", |m: &Model| m.finished()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_launched_program_that_exits_after_an_early_freeze_is_seen_to_exit() {
    let (store, script) = launching_store().await;
    store.dispatch(Action::Launch);
    wait_until(&store, "the run", |m| m.phase.is_recording()).await;
    store.dispatch(Action::ToggleRecording);
    let model = wait_until(&store, "the freeze", |m| m.phase == Phase::Idle).await;
    assert!(model.launched(), "it is still running");

    exit(&script);
    let model = wait_until(&store, "the exit", |m| {
        matches!(m.phase, Phase::Exited { .. })
    })
    .await;
    assert_eq!(model.notice, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_launched_program_is_killed_with_its_capture_kept() {
    let (store, _) = launching_store().await;
    store.dispatch(Action::Launch);
    wait_until(&store, "the run", |m| m.phase.is_recording()).await;
    store.dispatch(Action::Kill);
    let model = wait_until(&store, "the kill", |m| {
        matches!(m.phase, Phase::Exited { .. })
    })
    .await;
    assert_eq!(model.notice, None);
    assert!(model.capture.clone().expect("its capture").is_frozen());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_launch_that_fails_says_why() {
    start_executor();
    let acquisition = Acquisition::spawn(Arc::new(|_pid| {
        Ok(session_with(support::three_states(), 0))
    }))
    .expect("acquisition thread");
    let mut deps = Deps::new(acquisition);
    deps.functions =
        Arc::new(|module| Ok(acquisition::FunctionList::new(module.name.clone(), vec![])));
    let store = store(deps);
    let program = std::env::current_exe().expect("this test's own path");
    store.dispatch(Action::from(app::Intent::SetLaunch {
        program: program.to_str().expect("a UTF-8 path").into(),
        args: vec![],
        cwd: None,
        env: vec![],
    }));
    store.dispatch(Action::Launch);
    let model = wait_until(&store, "the failure", |m| m.notice.is_some()).await;
    assert_eq!(model.phase, Phase::Detached);
    assert_eq!(
        model.notice.clone().map(|n| n.severity),
        Some(Severity::Error)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_function_in_a_library_not_yet_loaded_waits_then_goes_on() {
    let (store, script) = launching_store_listing(Some("libplugin.dylib")).await;
    store.dispatch(Action::Instrument(0x1000));
    store.dispatch(Action::Launch);
    let model = wait_until(&store, "the run", |m| m.phase.is_recording()).await;
    let plugin = app::Function {
        module: "libplugin.dylib".into(),
        offset: 0x1000,
    };
    let Some(&Probe::Waiting(probe)) = model.instrumented.get(&plugin) else {
        panic!("waiting for its library: {:?}", model.instrumented);
    };

    let script = script
        .lock()
        .unwrap()
        .clone()
        .expect("a program was launched");
    script
        .lock()
        .unwrap()
        .push(acquisition::testing::Scripted::ProbePlaced {
            probe: probe.0,
            address: BASE + 0x8000,
        });
    wait_until(&store, "the library to load", |m| {
        m.instrumented.get(&plugin) == Some(&Probe::On(probe))
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn copy_puts_the_text_on_the_clipboard_through_the_effect() {
    start_executor();
    let acquisition = Acquisition::spawn(Arc::new(|_pid| {
        Ok(session_with(support::three_states(), 0))
    }))
    .expect("acquisition thread");
    let mut deps = Deps::new(acquisition);
    let copied = Arc::new(Mutex::new(Vec::new()));
    let seen = copied.clone();
    // NOTE: never the real clipboard, which belongs to whoever runs the tests.
    deps.clipboard = Arc::new(move |text| {
        seen.lock().unwrap().push(text.to_string());
        Ok(())
    });
    let store = store(deps);

    store.dispatch(Action::Copy("update_scene".into()));
    let model = wait_until(&store, "the copy", |m| m.notice.is_some()).await;
    assert_eq!(*copied.lock().unwrap(), ["update_scene"]);
    let notice = model.notice.clone().expect("a notice");
    assert_eq!(notice.severity, Severity::Info);
    assert_eq!(&*notice.message, "Copied update_scene");
}

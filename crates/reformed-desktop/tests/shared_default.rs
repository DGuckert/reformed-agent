//! The shared gateway as the window's default: the profile's answer to the question that comes
//! first, `reformed gateway ensure` against a stand-in engine, and the window's fallback to a
//! private engine when it cannot start one.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;
use reformed_desktop::app::{
    read_shared_choice, save_shared_choice, DesktopApp, SHARED_CHOICE_FILE, SHARED_NOTE,
};
use reformed_desktop::engine::{ensure, ensure_within, Config};
use reformed_desktop::ui::{KEEP_QUESTION, TAKES_EFFECT};

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_engine-fixture"))
}

/// The stand-in engine in `mode`, serving `home`.
fn config(mode: &str, home: &Path) -> Config {
    let mut config = Config::new(fixture(), home.to_owned());
    config.prefix_args = vec![mode.into()];
    // The instrumented stand-in writes its profile where the test run's own go.
    config.extra_env = std::env::vars_os()
        .filter(|(name, _)| name == "LLVM_PROFILE_FILE")
        .collect();
    config
}

/// The stand-in engine that adds the arguments of each run to the file returned, and stops.
fn recording(home: &Path) -> (Config, PathBuf) {
    let runs = home.join("runs.txt");
    let mut config = config("args", home);
    config.prefix_args.push(runs.clone().into());
    (config, runs)
}

/// A home with a provider set up, so no onboarding covers the window.
fn set_up_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.yaml"),
        "llm_providers:\n  ollama:\n    base_url: http://127.0.0.1:11434/v1\n",
    )
    .unwrap();
    home
}

#[test]
fn ensure_reports_the_verdict_the_engine_prints() {
    let home = tempfile::tempdir().unwrap();
    assert_eq!(ensure(&config("ensure-ready", home.path())), Ok(()));
    assert_eq!(
        ensure(&config("ensure-refused", home.path())),
        Err("runtime_exited".to_owned())
    );
    assert_eq!(
        ensure(&config("ensure-state", home.path())),
        Err("starting".to_owned())
    );
    assert_eq!(
        ensure(&config("ensure-garbled", home.path())),
        Err("badreasonbrunb".to_owned())
    );
    // Exit 0 alone is not a gateway, nor is a ready verdict without it.
    assert_eq!(
        ensure(&config("ensure-unready", home.path())),
        Err("stopped".to_owned())
    );
    assert_eq!(
        ensure(&config("ensure-ready-failed", home.path())),
        Err("ready".to_owned())
    );
    let missing = Config::new(home.path().join("no-such-engine"), home.path().to_owned());
    let err = ensure(&missing).unwrap_err();
    assert!(
        err.starts_with("the engine could not be started: "),
        "{err}"
    );
}

#[test]
fn an_engine_that_prints_more_than_is_kept_ends_at_once() {
    let home = tempfile::tempdir().unwrap();
    let started = Instant::now();
    // Past what is kept the runner stops reading and closes the pipe, so the engine's next write
    // fails rather than blocks: no verdict, well before the deadline.
    assert_eq!(
        ensure_within(&config("ensure-flood", home.path()), Duration::from_secs(5)),
        Err("no verdict".to_owned())
    );
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn ensure_ends_a_command_that_never_answers() {
    let home = tempfile::tempdir().unwrap();
    let config = config("ensure-hang", home.path());
    let (tx, answer) = std::sync::mpsc::channel();
    // On a thread of its own, so a command that is never ended fails the test, not hangs it.
    std::thread::spawn(move || {
        let _ = tx.send(ensure_within(&config, Duration::from_secs(1)));
    });
    assert_eq!(
        answer.recv_timeout(Duration::from_secs(10)),
        Ok(Err("no answer".to_owned()))
    );
}

#[test]
fn ensure_does_not_wait_for_a_process_left_holding_its_output() {
    let home = tempfile::tempdir().unwrap();
    let started = Instant::now();
    // `holder` ends at once, leaving a process that holds the pipe for 15 seconds.
    assert_eq!(
        ensure(&config("holder", home.path())),
        Err("no verdict".to_owned())
    );
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn the_answer_is_read_as_it_was_saved() {
    let home = tempfile::tempdir().unwrap();
    assert_eq!(read_shared_choice(home.path()), None);
    save_shared_choice(home.path(), true).unwrap();
    assert_eq!(read_shared_choice(home.path()), Some(true));
    save_shared_choice(home.path(), false).unwrap();
    assert_eq!(read_shared_choice(home.path()), Some(false));
    std::fs::write(home.path().join(SHARED_CHOICE_FILE), "maybe").unwrap();
    assert_eq!(read_shared_choice(home.path()), None);
}

/// Steps the window until a label containing `text` shows, or fails after 10 seconds.
fn wait_for_label(harness: &mut Harness<'_, DesktopApp>, text: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        harness.step();
        if harness.query_by_label_contains(text).is_some() {
            return;
        }
        assert!(Instant::now() < deadline, "{text:?} never showed");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Waits up to 10 seconds for a run whose arguments contain `text`, and returns every run.
fn wait_for_run(runs: &Path, text: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let seen = std::fs::read_to_string(runs).unwrap_or_default();
        if seen.contains(text) {
            return seen;
        }
        assert!(Instant::now() < deadline, "no run with {text:?}: {seen}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn shared_window(
    config: Option<Result<Config, String>>,
    home: &Path,
    choice: Option<bool>,
) -> Harness<'static, DesktopApp> {
    let home = home.to_owned();
    let config = std::cell::RefCell::new(Some(config));
    Harness::builder()
        .allow_missing_glyphs()
        .build_eframe(move |cc| {
            let config = config.borrow_mut().take().unwrap();
            DesktopApp::build_shared_from(&cc.egui_ctx, None, &home, config, choice)
        })
}

#[test]
fn the_window_attaches_to_the_shared_gateway_once_it_answers() {
    let home = tempfile::tempdir().unwrap();
    let config = Some(Ok(config("ensure-ready", home.path())));
    let mut window = shared_window(config, home.path(), Some(true));
    window.step();
    wait_for_label(&mut window, SHARED_NOTE);
    assert!(window.query_by_label_contains(KEEP_QUESTION).is_none());
}

#[test]
fn the_window_runs_a_private_engine_when_the_gateway_will_not_start() {
    let home = tempfile::tempdir().unwrap();
    let config = Some(Ok(config("ensure-refused", home.path())));
    let mut window = shared_window(config, home.path(), Some(true));
    wait_for_label(
        &mut window,
        "Turns stop when this window closes: the shared gateway did not start (runtime_exited).",
    );
    assert!(window.query_by_label_contains(SHARED_NOTE).is_none());
}

#[test]
fn the_window_says_why_when_there_is_no_engine() {
    let home = tempfile::tempdir().unwrap();
    let mut window = shared_window(Some(Err("no engine here".into())), home.path(), None);
    wait_for_label(&mut window, "no engine here");
    // With nothing to start, there is nothing to ask.
    assert!(window.query_by_label_contains(KEEP_QUESTION).is_none());
}

#[test]
fn a_profile_that_said_no_gets_a_private_engine_and_no_question() {
    let home = set_up_home();
    let (config, runs) = recording(home.path());
    let mut window = shared_window(Some(Ok(config)), home.path(), Some(false));
    window.step();
    let seen = wait_for_run(&runs, "desktop-gateway --private");
    assert!(!seen.contains("ensure"), "{seen}");
    window.step();
    assert!(window.query_by_label_contains(KEEP_QUESTION).is_none());
    assert_eq!(window.state_mut().state_mut().engine_note, None);
}

/// A window for a profile not yet asked, once its private engine has run and the question shows.
fn asking_window(home: &Path) -> Harness<'static, DesktopApp> {
    let (config, runs) = recording(home);
    let mut window = shared_window(Some(Ok(config)), home, None);
    wait_for_label(&mut window, KEEP_QUESTION);
    let seen = wait_for_run(&runs, "desktop-gateway --private");
    assert!(!seen.contains("ensure"), "{seen}");
    // A click in the frame the engine status changes can be lost, so let the window settle first.
    for _ in 0..4 {
        window.step();
    }
    window
}

#[test]
fn keep_running_is_saved_for_next_time() {
    let home = set_up_home();
    let mut window = asking_window(home.path());
    window.get_by_label("Keep running").click_accesskit();
    wait_for_label(&mut window, TAKES_EFFECT);
    assert!(window.query_by_label_contains(KEEP_QUESTION).is_none());
    assert_eq!(read_shared_choice(home.path()), Some(true));
}

#[test]
fn stop_with_the_window_is_saved_and_the_question_goes() {
    let home = set_up_home();
    let mut window = asking_window(home.path());
    window
        .get_by_label("Stop with the window")
        .click_accesskit();
    window.step();
    window.step();
    assert!(window.query_by_label_contains(KEEP_QUESTION).is_none());
    assert!(window.query_by_label_contains(TAKES_EFFECT).is_none());
    assert_eq!(read_shared_choice(home.path()), Some(false));
}

#[test]
fn an_answer_that_cannot_be_saved_says_so() {
    let home = set_up_home();
    // A folder where the answer goes cannot be replaced by a file.
    let blocker = home.path().join(SHARED_CHOICE_FILE);
    std::fs::create_dir(&blocker).unwrap();
    let mut window = asking_window(home.path());
    window.get_by_label("Keep running").click_accesskit();
    wait_for_label(&mut window, "Your answer was not saved: ");
    assert!(window.query_by_label_contains(TAKES_EFFECT).is_none());
    // The question stays, so the answer can be given again once the cause is gone.
    assert!(window.query_by_label_contains(KEEP_QUESTION).is_some());
    let seen = std::fs::read_to_string(home.path().join("runs.txt")).unwrap();
    assert!(!seen.contains("ensure"), "{seen}");
    std::fs::remove_dir(&blocker).unwrap();
    for _ in 0..4 {
        window.step();
    }
    window.get_by_label("Keep running").click_accesskit();
    wait_for_label(&mut window, TAKES_EFFECT);
    assert!(window
        .query_by_label_contains("Your answer was not saved: ")
        .is_none());
    assert_eq!(read_shared_choice(home.path()), Some(true));
}

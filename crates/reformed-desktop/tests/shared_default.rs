//! The shared gateway as the window's default: `reformed gateway ensure` against a stand-in
//! engine, and the window's fallback to a private engine when it cannot start one.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;
use reformed_desktop::app::{DesktopApp, SHARED_NOTE};
use reformed_desktop::engine::{ensure, Config};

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
        Err("no verdict".to_owned())
    );
    let missing = Config::new(home.path().join("no-such-engine"), home.path().to_owned());
    let err = ensure(&missing).unwrap_err();
    assert!(
        err.starts_with("the engine could not be started: "),
        "{err}"
    );
}

/// Steps the window until a label containing `text` shows, or fails after 30 seconds.
fn wait_for_label(harness: &mut Harness<'_, DesktopApp>, text: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        harness.step();
        if harness.query_by_label_contains(text).is_some() {
            return;
        }
        assert!(Instant::now() < deadline, "{text:?} never showed");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn shared_window(
    config: Option<Result<Config, String>>,
    home: &Path,
) -> Harness<'static, DesktopApp> {
    let home = home.to_owned();
    let config = std::cell::RefCell::new(Some(config));
    Harness::builder()
        .allow_missing_glyphs()
        .build_eframe(move |cc| {
            let config = config.borrow_mut().take().unwrap();
            DesktopApp::build_shared_from(&cc.egui_ctx, None, &home, config)
        })
}

#[test]
fn the_window_attaches_to_the_shared_gateway_once_it_answers() {
    let home = tempfile::tempdir().unwrap();
    let mut window = shared_window(Some(Ok(config("ensure-ready", home.path()))), home.path());
    window.step();
    wait_for_label(&mut window, SHARED_NOTE);
}

#[test]
fn the_window_runs_a_private_engine_when_the_gateway_will_not_start() {
    let home = tempfile::tempdir().unwrap();
    let mut window = shared_window(Some(Ok(config("ensure-refused", home.path()))), home.path());
    wait_for_label(
        &mut window,
        "Turns stop when this window closes: the shared gateway did not start (runtime_exited).",
    );
    assert!(window.query_by_label_contains(SHARED_NOTE).is_none());
}

#[test]
fn the_window_says_why_when_there_is_no_engine() {
    let home = tempfile::tempdir().unwrap();
    let mut window = shared_window(Some(Err("no engine here".into())), home.path());
    wait_for_label(&mut window, "no engine here");
}

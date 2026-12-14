//! The update check: the engine's `update --json` answer, the opt-in setting, when automatic
//! checks are due, the About page's controls and the home screen's line. Every checker here is
//! a stand-in: nothing reaches the network or a real engine.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, OpenUrl, OutputCommand};
use egui_kittest::kittest::{NodeT, Queryable};
use egui_kittest::Harness;
use reformed_desktop::app::DesktopApp;
use reformed_desktop::engine::{run_update_check, Config};
use reformed_desktop::ui::UiAction;
use reformed_desktop::updates::{
    automatic_checks, engine_checker, next_automatic_check, parse_reply, release_page,
    save_automatic_checks, Outcome, UpdateChecker, UpdateState, DEADLINE, INTERVAL,
    PREFERENCE_FILE,
};

const PAGE: &str = "https://github.com/yungSNAT/reformed-agent/releases/tag/v999.0.0";
const UNREADABLE: &str = "the engine's answer could not be read";
const NOTICE: &str = "Version 999.0.0 is available (About).";

fn newer() -> Outcome {
    Outcome::Newer {
        version: "999.0.0".into(),
        page: Some(PAGE.into()),
    }
}

fn up_to_date() -> Outcome {
    Outcome::UpToDate {
        current: "1.2.3".into(),
    }
}

fn failed(reason: &str) -> Outcome {
    Outcome::Failed(reason.into())
}

/// A checker that answers `outcome` and counts its calls.
fn counting(outcome: Outcome) -> (UpdateChecker, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let checker: UpdateChecker = Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
        outcome.clone()
    });
    (checker, calls)
}

fn app(home: &Path, checker: Option<UpdateChecker>) -> Harness<'static, DesktopApp> {
    let home = home.to_owned();
    let mut harness = Harness::builder()
        .allow_missing_glyphs()
        .build_eframe(move |cc| {
            let app = DesktopApp::build_from(&cc.egui_ctx, None, None, false);
            match checker {
                Some(checker) => app.with_updates(&home, checker),
                None => app,
            }
        });
    harness.run_steps(3);
    harness
}

fn state<'a>(harness: &'a mut Harness<'_, DesktopApp>) -> &'a mut UpdateState {
    &mut harness.state_mut().state_mut().updates
}

fn open_about(harness: &mut Harness<'_, DesktopApp>) {
    harness.get_by_label("About").click();
    harness.run_steps(3);
}

/// Steps until a widget whose label contains `label` appears, as a background check finishes.
fn wait_for(harness: &mut Harness<'_, DesktopApp>, label: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        harness.step();
        if harness.query_by_label_contains(label).is_some() {
            return;
        }
        assert!(Instant::now() < deadline, "{label:?} never appeared");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn check_button_disabled(harness: &Harness<'_, DesktopApp>) -> bool {
    harness
        .get_by_label("Check for updates")
        .accesskit_node()
        .is_disabled()
}

fn fixture(mode: &str, home: &Path) -> Config {
    let mut config = Config::new(
        PathBuf::from(env!("CARGO_BIN_EXE_engine-fixture")),
        home.to_owned(),
    );
    config.prefix_args = vec![mode.into()];
    // The instrumented stand-in writes its profile where the test run's own go.
    config.extra_env = std::env::vars_os()
        .filter(|(name, _)| name == "LLVM_PROFILE_FILE")
        .collect();
    config
}

#[test]
fn the_engines_answer_is_read_from_its_last_line_and_sanitised() {
    let page =
        |url: &str| format!(r#"{{"current":"1.2.3","latest":"2.0.0","url":{url},"newer":true}}"#);
    for (stdout, expected) in [
        (
            r#"{"current":"1.2.3","latest":"1.2.3","url":null,"newer":false}"#.to_owned(),
            up_to_date(),
        ),
        (
            format!("checking\n{}\n\n", page(&format!("\"{PAGE}\""))),
            Outcome::Newer {
                version: "2.0.0".into(),
                page: Some(PAGE.into()),
            },
        ),
        (
            page("\"https://example.com/release\""),
            Outcome::Newer {
                version: "2.0.0".into(),
                page: None,
            },
        ),
        (
            page("null"),
            Outcome::Newer {
                version: "2.0.0".into(),
                page: None,
            },
        ),
        (
            "{\"current\":\"1.2.3\",\"latest\":\"2.0.0\u{202e}\",\"newer\":true}".to_owned(),
            Outcome::Newer {
                version: "2.0.0\\u{202e}".into(),
                page: None,
            },
        ),
        (
            "{\"current\":\"1.2.3\u{200b}\",\"latest\":null,\"newer\":false}".to_owned(),
            Outcome::UpToDate {
                current: "1.2.3\\u{200b}".into(),
            },
        ),
        (
            "{\"error\":\"bad \u{202e} news\",\"current\":\"1.2.3\",\"newer\":false}".to_owned(),
            failed("bad \\u{202e} news"),
        ),
        (
            r#"{"current":"1.2.3","latest":null,"newer":true}"#.to_owned(),
            failed(UNREADABLE),
        ),
        (
            r#"{"latest":"2.0.0","newer":true}"#.to_owned(),
            failed(UNREADABLE),
        ),
        (
            r#"{"current":"1.2.3","latest":"1.2.3"}"#.to_owned(),
            failed(UNREADABLE),
        ),
        (String::new(), failed(UNREADABLE)),
        (
            "error: unexpected argument '--json'".to_owned(),
            failed(UNREADABLE),
        ),
    ] {
        assert_eq!(parse_reply(&stdout), expected, "{stdout}");
    }
}

#[test]
fn only_this_projects_release_pages_are_opened() {
    for (url, expected) in [
        (PAGE, Some(PAGE)),
        (
            "https://github.com/yungSNAT/reformed-agent/releases/tag/v1 b",
            Some("https://github.com/yungSNAT/reformed-agent/releases/tag/v1%20b"),
        ),
        (
            "https://GITHUB.com/yungSNAT/reformed-agent/releases/tag/v1",
            Some("https://github.com/yungSNAT/reformed-agent/releases/tag/v1"),
        ),
        (
            "https://github.com/yungSNAT/reformed-agent/../other/releases/",
            None,
        ),
        (
            "https://github.com/other/reformed-agent/releases/tag/v1",
            None,
        ),
        ("https://github.com/yungSNAT/reformed-agent/issues/1", None),
        (
            "https://github.com.example.net/yungSNAT/reformed-agent/releases/",
            None,
        ),
        (
            "https://github.com@example.net/yungSNAT/reformed-agent/releases/",
            None,
        ),
        (
            "http://github.com/yungSNAT/reformed-agent/releases/tag/v1",
            None,
        ),
        ("not a url", None),
    ] {
        assert_eq!(release_page(url).as_deref(), expected, "{url}");
    }
}

#[test]
fn results_read_as_one_line_and_home_hears_only_of_automatic_finds() {
    assert_eq!(
        up_to_date().message(),
        "Reformed Agent 1.2.3 is up to date."
    );
    assert_eq!(newer().message(), "Version 999.0.0 is available.");
    assert_eq!(
        failed("no answer").message(),
        "The update check failed: no answer"
    );
    for (automatic, outcome, expected) in [
        (true, Some(newer()), Some(NOTICE)),
        (false, Some(newer()), None),
        (true, Some(up_to_date()), None),
        (true, Some(failed("no answer")), None),
        (true, None, None),
    ] {
        let state = UpdateState {
            automatic,
            outcome,
            ..UpdateState::default()
        };
        assert_eq!(state.notice().as_deref(), expected, "{state:?}");
    }
}

#[test]
fn automatic_checks_are_off_unless_the_home_says_yes() {
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join(PREFERENCE_FILE);
    assert!(!automatic_checks(home.path()), "no file");
    for (text, on) in [
        ("yes", true),
        ("yes\n", true),
        ("no\n", false),
        ("YES", false),
        ("yes please", false),
        ("", false),
    ] {
        std::fs::write(&file, text).unwrap();
        assert_eq!(automatic_checks(home.path()), on, "{text:?}");
    }

    save_automatic_checks(home.path(), true).unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "yes\n");
    assert!(automatic_checks(home.path()));
    save_automatic_checks(home.path(), false).unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "no\n");
    assert!(!automatic_checks(home.path()));

    let missing = home.path().join("missing");
    let error = save_automatic_checks(&missing, true).unwrap_err();
    assert!(
        error.starts_with("The setting could not be saved: "),
        "{error}"
    );
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    assert!(!automatic_checks(home.path()), "unreadable");
}

#[test]
fn an_automatic_check_is_due_at_start_up_then_every_six_hours() {
    assert_eq!(INTERVAL, Duration::from_secs(6 * 60 * 60));
    assert_eq!(DEADLINE, Duration::from_secs(30));
    let start = Instant::now();
    let hour = Duration::from_secs(60 * 60);
    for (on, last, now, expected) in [
        (false, None, start, None),
        (false, Some(start), start + INTERVAL, None),
        (true, None, start, Some(Duration::ZERO)),
        (true, Some(start), start, Some(INTERVAL)),
        (true, Some(start), start + hour, Some(INTERVAL - hour)),
        (true, Some(start), start + INTERVAL, Some(Duration::ZERO)),
        (
            true,
            Some(start),
            start + INTERVAL + hour,
            Some(Duration::ZERO),
        ),
        (true, Some(start + hour), start, Some(INTERVAL)),
    ] {
        assert_eq!(next_automatic_check(on, last, now), expected);
    }
}

#[test]
fn the_engine_beside_the_app_answers_update_json() {
    let home = tempfile::tempdir().unwrap();
    let own = env!("CARGO_PKG_VERSION");
    let reply = run_update_check(&fixture("ready", home.path()), DEADLINE).unwrap();
    assert_eq!(
        parse_reply(&reply),
        Outcome::UpToDate {
            current: own.into()
        }
    );
    assert_eq!(
        engine_checker(Ok(fixture("newer", home.path())))(),
        Outcome::Newer {
            version: "999.0.0".into(),
            page: Some(PAGE.into()),
        }
    );
    assert_eq!(
        engine_checker(Ok(fixture("update-failed", home.path())))(),
        failed("GitHub answered 503 Service Unavailable")
    );
    assert_eq!(
        engine_checker(Err("no engine here".into()))(),
        failed("no engine here")
    );

    let missing = Config::new(home.path().join("missing-engine"), home.path().to_owned());
    let error = run_update_check(&missing, DEADLINE).unwrap_err();
    assert!(
        error.starts_with("the engine could not be started: "),
        "{error}"
    );
    assert!(matches!(
        engine_checker(Ok(missing))(),
        Outcome::Failed(reason) if reason.starts_with("the engine could not be started: ")
    ));
}

#[test]
fn an_engine_that_does_not_answer_is_killed_at_the_deadline() {
    let home = tempfile::tempdir().unwrap();
    let started = Instant::now();
    let error =
        run_update_check(&fixture("hang", home.path()), Duration::from_millis(300)).unwrap_err();
    assert_eq!(error, "the engine did not answer within 0.3 seconds");
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn nothing_is_checked_until_asked_and_a_newer_release_links_its_page() {
    let home = tempfile::tempdir().unwrap();
    let (checker, calls) = counting(newer());
    let mut harness = app(home.path(), Some(checker));
    harness.run_steps(5);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "checked without being asked"
    );
    assert!(!state(&mut harness).automatic);

    open_about(&mut harness);
    assert!(!check_button_disabled(&harness));
    assert!(harness.query_by_label("Open release page").is_none());
    harness.get_by_label("Check for updates").click();
    wait_for(&mut harness, "Version 999.0.0 is available.");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(!check_button_disabled(&harness));
    assert!(!home.path().join(PREFERENCE_FILE).exists());

    harness.run_steps(3);
    harness.get_by_label("Open release page").click();
    harness.step();
    assert!(harness
        .output()
        .platform_output
        .commands
        .contains(&OutputCommand::OpenUrl(OpenUrl::new_tab(PAGE))));

    // A manual find stays on the About page.
    harness.get_by_label("Back").click();
    harness.run_steps(3);
    assert!(harness.query_by_label("About").is_some());
    assert!(harness.query_by_label(NOTICE).is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn one_check_runs_at_a_time_and_the_button_waits_for_it() {
    let home = tempfile::tempdir().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let (release, released) = mpsc::channel::<()>();
    let released = Mutex::new(released);
    let counter = Arc::clone(&calls);
    let checker: UpdateChecker = Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
        let _ = released.lock().unwrap().recv();
        up_to_date()
    });
    let mut harness = app(home.path(), Some(checker));
    open_about(&mut harness);
    harness.get_by_label("Check for updates").click();
    harness.run_steps(3);
    assert!(check_button_disabled(&harness));
    for _ in 0..2 {
        harness
            .state_mut()
            .state_mut()
            .actions
            .push(UiAction::CheckForUpdates);
        harness.run_steps(2);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    release.send(()).unwrap();
    wait_for(&mut harness, "Reformed Agent 1.2.3 is up to date.");
    harness.run_steps(2);
    assert!(!check_button_disabled(&harness));
    assert!(harness.query_by_label("Open release page").is_none());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn automatic_checks_run_at_start_up_and_tell_the_home_screen() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join(PREFERENCE_FILE), "yes\n").unwrap();
    let (checker, calls) = counting(newer());
    let mut harness = app(home.path(), Some(checker));
    assert!(state(&mut harness).automatic);
    wait_for(&mut harness, NOTICE);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    harness.run();
    let wait = harness.output().viewport_output[&egui::ViewportId::ROOT].repaint_delay;
    assert!(
        wait <= INTERVAL && wait > INTERVAL - Duration::from_secs(60),
        "next wake in {wait:?}"
    );
    harness.run_steps(5);
    assert_eq!(calls.load(Ordering::SeqCst), 1, "checked again too soon");

    open_about(&mut harness);
    harness.get_by_label("Version 999.0.0 is available.");
    harness.get_by_label("Open release page");
}

#[test]
fn the_setting_is_saved_and_turning_it_on_checks() {
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join(PREFERENCE_FILE);
    let (checker, calls) = counting(failed("GitHub answered 503 Service Unavailable"));
    let mut harness = app(home.path(), Some(checker));
    open_about(&mut harness);

    harness
        .get_by_label("Check for updates automatically")
        .click();
    wait_for(
        &mut harness,
        "The update check failed: GitHub answered 503 Service Unavailable",
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "yes\n");
    assert!(state(&mut harness).automatic);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    // A failed automatic check says nothing on the home screen.
    assert_eq!(state(&mut harness).notice(), None);

    harness.run_steps(3);
    harness
        .get_by_label("Check for updates automatically")
        .click();
    harness.run_steps(3);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "no\n");
    assert!(!state(&mut harness).automatic);
    assert_eq!(state(&mut harness).save_error, None);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn a_setting_that_cannot_be_saved_says_so() {
    let home = tempfile::tempdir().unwrap();
    let missing = home.path().join("missing");
    let (checker, _) = counting(up_to_date());
    let mut harness = app(&missing, Some(checker));
    assert!(!state(&mut harness).automatic);
    open_about(&mut harness);
    harness
        .get_by_label("Check for updates automatically")
        .click();
    wait_for(&mut harness, "The setting could not be saved: ");
    assert!(!missing.exists());
}

#[test]
fn without_a_checker_the_app_never_checks() {
    let home = tempfile::tempdir().unwrap();
    let mut harness = app(home.path(), None);
    let actions = &mut harness.state_mut().state_mut().actions;
    actions.push(UiAction::CheckForUpdates);
    actions.push(UiAction::SetAutomaticUpdateChecks(true));
    state(&mut harness).automatic = true;
    harness.run_steps(5);
    let updates = state(&mut harness);
    assert!(!updates.checking);
    assert_eq!(updates.outcome, None);
    assert_eq!(updates.save_error, None);
    assert!(!home.path().join(PREFERENCE_FILE).exists());
}

//! The import page: its `migrate` arguments and state, `run_migrate` against the stand-in engine
//! (`tests/support/engine_fixture.rs`), and the page in the app with a fake runner.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui_kittest::kittest::{NodeT, Queryable};
use egui_kittest::Harness;
use reformed_desktop::app::DesktopApp;
use reformed_desktop::engine::{migrate_for, run_migrate, Config, Migrate, MigrateOutcome};
use reformed_desktop::import::{args, ImportFlow, RESTART_NOTE};
use reformed_desktop::ui::{self, Screen};

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

fn outcome(ok: bool, lines: &[&str]) -> Result<MigrateOutcome, String> {
    Ok(MigrateOutcome {
        ok,
        lines: strings(lines),
    })
}

/// The stand-in engine started as `engine-fixture <mode...> migrate <arguments...>`.
fn fixture(mode: &[&str]) -> (Config, tempfile::TempDir) {
    let home = tempfile::tempdir().unwrap();
    let mut config = Config::new(
        PathBuf::from(env!("CARGO_BIN_EXE_engine-fixture")),
        home.path().to_owned(),
    );
    config.prefix_args = mode.iter().map(OsString::from).collect();
    // The instrumented stand-in writes its profile where the test run's own go.
    config.extra_env = std::env::vars_os()
        .filter(|(name, _)| name == "LLVM_PROFILE_FILE")
        .collect();
    (config, home)
}

#[test]
fn args_name_the_folder_only_when_given_and_apply_adds_to_the_existing_home() {
    assert_eq!(args("", false), strings(&["--into-existing"]));
    assert_eq!(args("   ", false), strings(&["--into-existing"]));
    assert_eq!(
        args("  /h  ", false),
        strings(&["--from", "/h", "--into-existing"])
    );
    assert_eq!(args("", true), strings(&["--into-existing", "--apply"]));
    assert_eq!(
        args(" /h ", true),
        strings(&["--from", "/h", "--into-existing", "--apply"])
    );
}

#[test]
fn import_waits_for_a_successful_preview_of_the_same_folder() {
    let mut flow = ImportFlow::default();
    assert!(!flow.can_import());
    assert_eq!(flow.begin(true), None);
    assert!(!flow.busy);

    assert_eq!(flow.begin(false), Some(strings(&["--into-existing"])));
    assert!(flow.busy);
    assert_eq!(flow.begin(false), None, "one run at a time");
    assert_eq!(flow.begin(true), None);

    flow.finish(false, String::new(), outcome(true, &["a", "b"]));
    assert!(!flow.busy);
    assert_eq!(flow.lines, strings(&["a", "b"]));
    assert_eq!(flow.previewed.as_deref(), Some(""));
    assert!(flow.can_import());

    // Editing the folder after the preview disables Import; padding alone does not.
    flow.source = "/other".into();
    assert!(!flow.can_import());
    assert_eq!(flow.begin(true), None);
    flow.source = "  ".into();
    assert!(flow.can_import());

    // A preview in progress disables Import too.
    assert_eq!(flow.begin(false), Some(strings(&["--into-existing"])));
    assert!(!flow.can_import());
    flow.finish(false, String::new(), outcome(true, &["a"]));

    assert_eq!(
        flow.begin(true),
        Some(strings(&["--into-existing", "--apply"]))
    );
    assert!(flow.busy);
    flow.finish(true, String::new(), outcome(true, &["c"]));
    assert!(!flow.busy);
    assert!(flow.imported);
    assert_eq!(flow.lines, strings(&["c", RESTART_NOTE]));
    assert_eq!(
        flow.previewed.as_deref(),
        Some(""),
        "an import keeps the preview"
    );
}

#[test]
fn a_failed_preview_disables_import_and_a_failed_import_says_only_what_went_wrong() {
    let mut flow = ImportFlow {
        source: "/h".into(),
        ..ImportFlow::default()
    };
    flow.begin(false);
    flow.finish(false, "/h".into(), outcome(true, &["plan"]));
    assert!(flow.can_import());

    flow.begin(false);
    flow.finish(
        false,
        "/h".into(),
        outcome(false, &["Error: No Hermes home at /h"]),
    );
    assert_eq!(flow.previewed, None);
    assert!(!flow.can_import());
    assert_eq!(flow.lines, strings(&["Error: No Hermes home at /h"]));

    flow.begin(false);
    flow.finish(false, "/h".into(), Err("not started".into()));
    assert_eq!(flow.previewed, None);
    assert_eq!(flow.lines, strings(&["not started"]));

    flow.finish(false, "/h".into(), outcome(true, &["plan"]));
    flow.begin(true);
    flow.finish(true, "/h".into(), outcome(false, &["Nothing was written"]));
    assert!(!flow.imported);
    assert_eq!(flow.lines, strings(&["Nothing was written"]));

    flow.imported = true;
    flow.begin(true);
    flow.finish(true, "/h".into(), Err("not started".into()));
    assert!(!flow.imported);
    assert_eq!(flow.lines, strings(&["not started"]));
}

type Page = (ImportFlow, Vec<(bool, Vec<String>)>);

#[test]
fn the_page_previews_then_imports() {
    let mut page = Harness::builder().allow_missing_glyphs().build_ui_state(
        |ui, (flow, runs): &mut Page| runs.extend(flow.show(ui)),
        (ImportFlow::default(), Vec::new()),
    );
    page.run();
    page.get_by_label("Import from Hermes Agent");
    assert!(page.state().1.is_empty());
    assert!(!page.get_by_label("Preview").accesskit_node().is_disabled());
    assert!(page.get_by_label("Import").accesskit_node().is_disabled());
    assert!(page.query_by_label("Working…").is_none());

    page.get_by_label("Preview").click();
    page.run();
    assert_eq!(page.state().1, vec![(false, strings(&["--into-existing"]))]);
    assert!(page.state().0.busy);
    page.get_by_label("Working…");
    assert!(page.get_by_label("Preview").accesskit_node().is_disabled());
    assert!(page.get_by_label("Import").accesskit_node().is_disabled());

    let plan = outcome(true, &["config.yaml: would be copied"]);
    page.state_mut().0.finish(false, String::new(), plan);
    page.run();
    page.get_by_label("config.yaml: would be copied");
    assert!(page.query_by_label("Working…").is_none());
    assert!(!page.get_by_label("Import").accesskit_node().is_disabled());

    page.get_by_label("Import").click();
    page.run();
    assert_eq!(
        page.state().1[1],
        (true, strings(&["--into-existing", "--apply"]))
    );
    assert_eq!(page.state().1.len(), 2);
}

#[test]
fn run_migrate_returns_the_plan_without_trailing_blank_lines() {
    let (config, _home) = fixture(&["migrate-plan", "migrate|--from|/h"]);
    let result = run_migrate(&config, &strings(&["--from", "/h"])).unwrap();
    assert!(result.ok);
    assert_eq!(
        result.lines,
        strings(&[
            "config.yaml: would be copied",
            "Dry run: nothing was written. Run again with --apply to migrate.",
        ])
    );

    // Other arguments than expected: the stand-in fails and prints nothing.
    let result = run_migrate(&config, &strings(&["--from", "/other"])).unwrap();
    assert!(!result.ok);
    assert!(result.lines.is_empty());
}

#[test]
fn run_migrate_reports_a_refusal_and_an_engine_that_cannot_start() {
    let (config, _home) = fixture(&["migrate-refused"]);
    let result = run_migrate(&config, &[]).unwrap();
    assert!(!result.ok);
    assert_eq!(result.lines, strings(&["Error: No Hermes home at x"]));

    let (mut config, _home) = fixture(&[]);
    config.engine = PathBuf::from("/nonexistent/reformed-bin");
    let err = run_migrate(&config, &[]).unwrap_err();
    assert!(
        err.starts_with("the engine could not be started: "),
        "{err}"
    );
}

#[test]
fn migrate_for_never_reports_success_for_a_missing_hermes_home() {
    let home = tempfile::tempdir().unwrap();
    let missing = home.path().join("no-such-hermes-home");
    let migrate = migrate_for(home.path().to_owned());
    let result = migrate(args(&missing.to_string_lossy(), false));
    assert!(
        !matches!(result, Ok(MigrateOutcome { ok: true, .. })),
        "{result:?}"
    );
}

fn app(migrate: Option<Migrate>) -> Harness<'static, DesktopApp> {
    let mut harness = Harness::builder()
        .allow_missing_glyphs()
        .build_eframe(move |cc| {
            let app = DesktopApp::new(ui::setup(&cc.egui_ctx, None), false);
            match migrate {
                Some(migrate) => app.with_migrate(migrate),
                None => app,
            }
        });
    harness.run();
    harness.get_by_label("About").click();
    harness.run();
    harness.get_by_label("Import from Hermes").click();
    harness.run();
    assert_eq!(harness.state_mut().state_mut().screen, Screen::Import);
    harness
}

fn wait_for(harness: &mut Harness<'_, DesktopApp>, label: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while harness.query_by_label(label).is_none() {
        assert!(Instant::now() < deadline, "{label:?} never appeared");
        harness.step();
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn the_app_runs_the_preview_and_the_import_off_the_paint_thread() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    let migrate: Migrate = Arc::new(move |args: Vec<String>| {
        let apply = args.iter().any(|arg| arg == "--apply");
        record.lock().unwrap().push(args);
        let line = if apply {
            "config.yaml: copied"
        } else {
            "config.yaml: would be copied"
        };
        outcome(true, &[line])
    });
    let mut harness = app(Some(migrate));
    harness.state_mut().state_mut().import.source = " /h ".into();
    harness.run();

    harness.get_by_label("Preview").click();
    harness.run();
    wait_for(&mut harness, "config.yaml: would be copied");
    harness.run();
    harness.get_by_label("Import").click();
    harness.run();
    wait_for(&mut harness, RESTART_NOTE);
    harness.get_by_label("config.yaml: copied");
    assert!(harness.state_mut().state_mut().import.imported);
    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            strings(&["--from", "/h", "--into-existing"]),
            strings(&["--from", "/h", "--into-existing", "--apply"]),
        ]
    );

    harness.key_press(eframe::egui::Key::Escape);
    harness.run();
    assert_eq!(harness.state_mut().state_mut().screen, Screen::Home);
}

#[test]
fn without_a_runner_the_page_says_so_and_back_returns_home() {
    let mut harness = app(None);
    harness.get_by_label("Preview").click();
    harness.run();
    harness.get_by_label("The import service is not available.");
    assert!(!harness.state_mut().state_mut().import.busy);
    assert!(harness
        .get_by_label("Import")
        .accesskit_node()
        .is_disabled());

    harness.get_by_label("Back").click();
    harness.run();
    assert_eq!(harness.state_mut().state_mut().screen, Screen::Home);
}

//! Windows-only paths of the `reformed` binary. Some need a process of their own: a blank
//! `PATHEXT`, a missing `WINDIR`, an answer typed on standard input, or a console of its own
//! for Ctrl+C. Those tests run again as a child of this test binary, as `isolated_cli` does in
//! the doctor tests, and the parent fails unless the child passed.

use super::*;
use std::collections::BTreeMap;
use std::process::Command;
use std::time::Duration;

const CHILD: &str = "REFORMED_WINDOWS_COV_CHILD";
const CHILD_TIMEOUT: Duration = Duration::from_secs(180);

fn in_child(test: &str) -> bool {
    std::env::var(CHILD).as_deref() == Ok(test)
}

/// The full libtest path of a test in this module.
fn own_test(test: &str) -> String {
    let (_, module) = module_path!().split_once("::").unwrap();
    format!("{module}::{test}")
}

/// Runs the test at `path` alone in a new process of this binary and fails unless it passed.
fn run_test_in_child(path: &str, stdin: Option<&[u8]>, configure: impl FnOnce(&mut Command)) {
    let mut command = Command::new(std::env::current_exe().unwrap()); // nosemgrep: rust.lang.security.current-exe.current-exe
    command.args(["--exact", path, "--nocapture"]);
    configure(&mut command);
    let (status, stdout, stderr) =
        crate::test_subprocess_helpers::run_bounded(&mut command, stdin, CHILD_TIMEOUT, path);
    assert!(
        status.success() && stdout.contains("running 1 test"),
        "{path}: {status}\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

fn cli_with_dir(dir: &Path) -> Cli {
    let mut cli = <Cli as clap::Parser>::try_parse_from(["reformed"]).unwrap();
    cli.config_dir = Some(dir.to_str().unwrap().to_string());
    cli
}

#[tokio::test]
async fn profile_delete_by_path_drops_the_profile_its_aliases_and_the_active_marker() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("profiles");
    std::fs::create_dir_all(&dir).unwrap();
    let aliases_path = profile_aliases_path(&dir);
    let mut aliases = BTreeMap::new();

    let err = delete_profile_action(&dir, &aliases_path, &mut aliases, None, true)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Missing profile name"), "{err}");
    let err = delete_profile_action(&dir, &aliases_path, &mut aliases, Some("ghost"), true)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("not found"), "{err}");

    std::fs::write(dir.join("work.yaml"), "name: work\n").unwrap();
    std::fs::write(dir.join("home.yaml"), "name: home\n").unwrap();
    let both = BTreeMap::from([
        ("h".to_string(), "home".to_string()),
        ("w".to_string(), "work".to_string()),
    ]);
    save_profile_aliases(&aliases_path, &both).unwrap();
    write_active_profile_name(&dir, "work").unwrap();

    delete_profile_action(&dir, &aliases_path, &mut aliases, Some("w"), true)
        .await
        .unwrap();
    assert!(!dir.join("work.yaml").exists());
    let home_only = BTreeMap::from([("h".to_string(), "home".to_string())]);
    assert_eq!(aliases, home_only);
    assert_eq!(load_profile_aliases(&aliases_path).unwrap(), home_only);
    assert_eq!(read_active_profile_name(&dir), None);

    // Deleting a profile that is not the active one leaves the marker alone.
    write_active_profile_name(&dir, "other").unwrap();
    delete_profile_action(&dir, &aliases_path, &mut aliases, Some("home"), true)
        .await
        .unwrap();
    assert!(!dir.join("home.yaml").exists());
    assert!(aliases.is_empty());
    assert_eq!(read_active_profile_name(&dir).as_deref(), Some("other"));
}

#[test]
fn profile_delete_keeps_the_profile_when_confirmation_is_refused() {
    const NAME: &str = "profile_delete_keeps_the_profile_when_confirmation_is_refused";
    if !in_child(NAME) {
        // The confirmation reads the real standard input, so the answer goes to a child.
        run_test_in_child(&own_test(NAME), Some(b"n\n"), |command| {
            command.env(CHILD, NAME);
        });
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("profiles");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("keep.yaml"), "name: keep\n").unwrap();
    let aliases_path = profile_aliases_path(&dir);
    let mut aliases = BTreeMap::new();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(delete_profile_action(
            &dir,
            &aliases_path,
            &mut aliases,
            Some("keep"),
            false,
        ))
        .unwrap();
    assert!(dir.join("keep.yaml").exists());
}

#[test]
fn self_heal_reports_vault_permissions_as_skipped_off_unix() {
    let tmp = tempfile::tempdir().unwrap();
    let cli = cli_with_dir(tmp.path());
    let skipped = |actions: &[serde_json::Value]| {
        actions.iter().any(|action| {
            action["status"] == "noop"
                && action["detail"]
                    .as_str()
                    .is_some_and(|d| d.starts_with("permission normalization skipped on non-unix"))
        })
    };

    assert!(!skipped(&run_doctor_self_heal(&cli)));
    let vault = secret_vault_path_for_cli(&cli);
    std::fs::create_dir_all(vault.parent().unwrap()).unwrap();
    std::fs::write(&vault, "{}").unwrap();
    assert!(skipped(&run_doctor_self_heal(&cli)));
}

#[test]
fn elite_gate_lookup_treats_any_file_as_runnable_and_defaults_a_blank_pathext() {
    const NAME: &str = "elite_gate_lookup_treats_any_file_as_runnable_and_defaults_a_blank_pathext";
    if in_child(NAME) {
        assert_eq!(process_pathext().as_deref(), Some(".COM;.EXE;.BAT;.CMD"));
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let tool = tmp.path().join("tool.cmd");
    std::fs::write(&tool, "@echo off\n").unwrap();
    assert!(is_executable_file(&tool));
    assert!(!is_executable_file(tmp.path()));
    assert!(process_pathext().is_some_and(|exts| !exts.trim().is_empty()));

    run_test_in_child(&own_test(NAME), None, |command| {
        command.env(CHILD, NAME).env("PATHEXT", " ");
    });
}

#[test]
fn interactive_lock_replaces_a_lock_whose_holder_cannot_be_seen() {
    let tmp = tempfile::tempdir().unwrap();
    let cli = cli_with_dir(tmp.path());
    let lock_path = interactive_lock_path_for_cli(&cli);
    std::fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
    // Spawn and reap a short-lived child so its PID is demonstrably exited.
    let mut exited = Command::new(std::env::current_exe().unwrap()) // nosemgrep: rust.lang.security.current-exe.current-exe
        .args(["--list", "--exact", "__nonexistent_pid_probe__"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let dead_pid = exited.id();
    assert!(exited.wait().unwrap().success());
    std::fs::write(&lock_path, format!("{dead_pid}\n")).unwrap();
    assert!(!process_pid_is_alive(dead_pid));

    let guard = InteractiveSessionLockGuard::acquire(&cli)
        .unwrap()
        .expect("the lock is taken");
    assert_eq!(
        std::fs::read_to_string(&lock_path).unwrap().trim(),
        std::process::id().to_string()
    );
    drop(guard);
}

/// The binary links the library as shipped, without `cfg(test)`, so this reaches the release
/// form of the uninstall scan and removal.
#[test]
fn uninstall_in_the_shipped_library_removes_entries_and_keeps_the_marker() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join(".reformed-agent");
    std::fs::create_dir(&home).unwrap();
    std::fs::write(home.join(".reformed-install"), "reformed-agent\n").unwrap();
    std::fs::write(home.join("config.yaml"), "model: fixture\n").unwrap();

    let options = hermes_cli::uninstall::UninstallOptions {
        yes: true,
        ..Default::default()
    };
    hermes_cli::uninstall::uninstall_home_with_options(&home, options).unwrap();
    assert!(!home.join("config.yaml").exists());
    assert!(home.join(".reformed-install").exists());
}

#[test]
fn computer_use_hint_names_the_powershell_installer() {
    let hint = computer_use_install_hint();
    assert!(hint.contains("/install.ps1 | iex"), "{hint}");
    assert!(!hint.contains("install.sh"), "{hint}");
}

/// Shared tests that take a Windows-only branch; the Windows coverage run selects tests by
/// name, so this module runs them.
#[test]
fn shared_tests_with_windows_branches_pass_here() {
    for path in [
        "coverage_gen_main_doctor_routes::install_route_matches_a_home_spelt_another_way",
        "coverage_gen_main_tools_config::computer_use_install_aliases_print_platform_hint_and_unknown_actions_fail",
    ] {
        run_test_in_child(path, None, |_| {});
    }
    // Without `WINDIR` the doctor sandbox passes on `SystemRoot` alone.
    run_test_in_child(
        "coverage_gen_main_doctor_routes::bundle_debug_report_is_redacted",
        None,
        |command| {
            command.env_remove("WINDIR");
        },
    );
}

#[test]
fn gateway_shutdown_signal_resolves_on_ctrl_c() {
    const NAME: &str = "gateway_shutdown_signal_resolves_on_ctrl_c";
    if !in_child(NAME) {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        // A console of its own keeps the Ctrl+C away from this runner and from cargo.
        run_test_in_child(&own_test(NAME), None, |command| {
            command.env(CHILD, NAME).creation_flags(CREATE_NEW_CONSOLE);
        });
        return;
    }

    type HandlerRoutine = unsafe extern "system" fn(u32) -> i32;
    #[link(name = "kernel32")]
    extern "system" {
        fn SetConsoleCtrlHandler(handler: Option<HandlerRoutine>, add: i32) -> i32;
        fn GenerateConsoleCtrlEvent(event: u32, process_group: u32) -> i32;
    }
    const CTRL_C_EVENT: u32 = 0;

    // A parent that ignores Ctrl+C passes that on; restore normal handling first.
    // SAFETY: a null handler with FALSE only clears this process's ignore flag.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    assert_ne!(unsafe { SetConsoleCtrlHandler(None, 0) }, 0);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut shutdown = Box::pin(gateway_shutdown_signal().unwrap());
            // Poll once before sending Ctrl+C so the signal handler is registered.
            tokio::select! {
                biased;
                _ = &mut shutdown => panic!("shutdown resolved before Ctrl+C"),
                _ = tokio::task::yield_now() => {}
            }
            // SAFETY: group 0 is every process on this child's own console, which is only it.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            assert_ne!(unsafe { GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0) }, 0);
            // The bound only stops a lost event from hanging the run.
            tokio::time::timeout(Duration::from_secs(60), shutdown)
                .await
                .expect("Ctrl+C ends the wait");
        });
}

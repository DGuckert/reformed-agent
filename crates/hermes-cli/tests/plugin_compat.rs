//! Plugin files can migrate even when their Python hooks cannot run.

use assert_cmd::Command;
use std::{fs, path::Path};

fn cli(root: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::cargo_bin("reformed").unwrap();
    cmd.current_dir(root)
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("HERMES_HOME", root.join("new"))
        .env("HERMES_MANAGED_DIR", root.join("managed"))
        .env_remove("REFORMED_AGENT_HOME")
        .env_remove("HERMES_ENABLE_PROJECT_PLUGINS")
        .args(args);
    cmd
}

fn success(cmd: &mut Command) -> String {
    let output = cmd.assert().success();
    String::from_utf8(output.get_output().stdout.clone()).unwrap()
}

fn fixture(dir: &Path, name: &str) {
    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("plugin.yaml"),
        format!("name: {name}\nversion: '1'\ndescription: fixture\n"),
    )
    .unwrap();
}

#[test]
fn plugin_compat_preserves_python_files_without_promising_dispatch() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let dir = root.join("old/plugins/fixture-folder");
    fixture(&dir, "fixture-note");
    let content = b"raise RuntimeError('never execute this fixture')";
    fs::write(dir.join("__init__.py"), content).unwrap();
    let args = ["migrate", "--from", "old", "--to", "new"];
    let plan = success(&mut cli(root, &args));
    assert!(!root.join("new").exists());
    let apply = success(cli(root, &args).arg("--apply"));
    for report in [plan, apply] {
        assert!(
            report.contains("fixture-folder") && report.contains("Python"),
            "{report}"
        );
        assert!(!report.contains("RuntimeError"));
    }
    let target = root.join("new/plugins/fixture-folder");
    assert_eq!(fs::read(target.join("__init__.py")).unwrap(), content);
    assert_eq!(fs::read(dir.join("__init__.py")).unwrap(), content);

    for action in [
        &["list"][..],
        &["inspect", "fixture-note"],
        &["inspect", "fixture-folder"],
    ] {
        let text = success(cli(root, &["plugins"]).args(action));
        assert!(
            text.contains("Python") && !text.contains("enabled"),
            "{text}"
        );
    }
    cli(root, &["fixture-note"]).assert().failure();
    success(&mut cli(root, &["plugins", "disable", "fixture-note"]));
    let disabled = success(&mut cli(root, &["plugins", "list"]));
    assert!(disabled.contains("disabled") && disabled.contains("Python"));
    let enabled = success(&mut cli(root, &["plugins", "enable", "fixture-note"]));
    assert!(enabled.contains("Python") && !target.join(".disabled").exists());
    let again = success(&mut cli(root, &["plugins", "enable", "fixture-note"]));
    assert!(again.contains("Python") && !again.contains("enabled"));
}

#[test]
fn plugin_compat_preserves_the_markers_of_other_plugin_formats() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let plugins = root.join("new/plugins");
    let portable = plugins.join("portable");
    fixture(&portable, "portable");
    fs::write(portable.join("plugin.json"), r#"{"name":"portable"}"#).unwrap();
    fs::write(portable.join("helper.py"), "").unwrap();
    let plain = plugins.join("plain");
    fixture(&plain, "plain");
    fs::create_dir(plain.join(".git")).unwrap();
    fs::write(plain.join(".git/hook.py"), "").unwrap();
    fs::write(plain.join(".disabled"), "").unwrap();
    let list = success(&mut cli(root, &["plugins", "list"]));
    assert!(list.contains("portable v1 [enabled;"), "{list}");
    assert!(list.contains("plain v1 [disabled;"), "{list}");
    assert!(!list.contains("Python"), "{list}");
    let enabled = success(&mut cli(root, &["plugins", "enable", "plain"]));
    assert!(enabled.contains("'plain' enabled") && !plain.join(".disabled").exists());
    let again = success(&mut cli(root, &["plugins", "enable", "plain"]));
    assert!(again.contains("already enabled") && !again.contains("Python"));
}

#[test]
fn plugin_compat_warns_only_for_plugin_folders_that_will_be_copied() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let dir = root.join("old/plugins/nested");
    fixture(&dir, "nested");
    fixture(&root.join("old/plugins/plain"), "plain");
    fs::create_dir(dir.join("src")).unwrap();
    fs::write(dir.join("src/plugin.py"), "").unwrap();
    let args = [
        "migrate",
        "--from",
        "old",
        "--to",
        "existing",
        "--into-existing",
    ];
    let plan = success(&mut cli(root, &args));
    assert!(plan.contains("plugins/nested: files only"), "{plan}");
    assert_eq!(plan.matches("files only").count(), 1, "{plan}");
    fs::create_dir_all(root.join("existing/plugins")).unwrap();
    let skipped = success(cli(root, &args).arg("--apply"));
    assert!(skipped.contains("plugins/: skipped") && !skipped.contains("Python"));
    assert!(!root.join("existing/plugins/nested").exists());
}

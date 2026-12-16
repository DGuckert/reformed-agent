use std::process::Command;

use super::*;
use crate::test_env_lock::{self, EnvGuard};

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A repository on `main` with one commit, at `<tmp>/proj`.
fn repo() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    std::fs::create_dir(&root).unwrap();
    run_git(&root, &["init", "-q", "-b", "main"]);
    std::fs::write(root.join("a.txt"), "hello\n").unwrap();
    run_git(&root, &["add", "-A"]);
    run_git(&root, &["commit", "-q", "-m", "init"]);
    let root = root.canonicalize().unwrap();
    (tmp, root)
}

/// The repository's branches, one per line.
fn branches(root: &Path) -> String {
    run_git(
        root,
        &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
    )
}

fn args(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| w.to_string()).collect()
}

fn text(words: &[&str], cwd: &Path, active: Option<&Active>) -> String {
    match worktree(&args(words), cwd, active).unwrap() {
        Outcome::Text(text) => text,
        other => panic!("expected text, got {other:?}"),
    }
}

fn new_tree(root: &Path, name: &str) -> Active {
    match worktree(&args(&["new", name]), root, None).unwrap() {
        Outcome::Enter(tree, created) => {
            assert!(created.contains("✓ Worktree created:"), "{created}");
            tree
        }
        other => panic!("expected a new tree, got {other:?}"),
    }
}

#[test]
fn outside_a_repository_each_subcommand_says_so() {
    let tmp = tempfile::tempdir().unwrap();
    assert!(text(&[], tmp.path(), None).contains("(not inside a git repository)"));
    assert!(text(&["new"], tmp.path(), None).contains("requires being inside a git repository"));
    for sub in ["list", "prune"] {
        assert_eq!(text(&[sub], tmp.path(), None), NOT_IN_REPO);
    }
}

#[test]
fn a_repository_whose_config_names_a_user_gets_no_git() {
    let (_tmp, root) = repo();
    run_git(&root, &["config", "core.excludesFile", "~r2058-croft/x"]);
    let err = worktree(&args(&["list"]), &root, None).unwrap_err();
    assert!(err.contains("could not be run safely"), "{err}");
}

#[test]
fn status_shows_the_active_tree_and_unknown_subcommands_show_usage() {
    let (_tmp, root) = repo();
    let none = text(&["status"], &root, None);
    assert!(none.contains("No active worktree") && none.contains("/worktree new [name]"));
    let tree = Active {
        path: root.join("t"),
        branch: "hermes/t".into(),
    };
    let shown = text(&["SHOW"], &root, Some(&tree));
    assert!(shown.contains("Active worktree:") && shown.contains("Branch: hermes/t"));
    let unknown = text(&["frob"], &root, None);
    assert!(unknown.contains("Unknown /worktree subcommand: frob") && unknown.contains(USAGE));
}

#[test]
fn list_shows_the_repository() {
    let (_tmp, root) = repo();
    let out = text(&["ls"], &root, None);
    assert!(out.starts_with("  ") && out.contains("[main]"), "{out}");
}

#[test]
fn new_creates_a_named_tree_on_a_hermes_branch_and_ignores_the_folder() {
    let (_tmp, root) = repo();
    std::fs::write(root.join(".gitignore"), "target").unwrap();
    let tree = new_tree(&root, "fix login");
    assert_eq!(tree.path, root.join(".worktrees").join("fix-login"));
    assert_eq!(tree.branch, "hermes/fix-login");
    assert_eq!(
        std::fs::read_to_string(tree.path.join("a.txt")).unwrap(),
        "hello\n"
    );
    assert_eq!(
        run_git(&tree.path, &["branch", "--show-current"]),
        "hermes/fix-login"
    );
    assert_eq!(
        std::fs::read_to_string(root.join(".gitignore")).unwrap(),
        "target\n.worktrees/\n"
    );
    // Replaced by rename, with no temporary file left behind.
    let names: Vec<_> = std::fs::read_dir(&root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert!(
        !names.iter().any(|n| n.to_string_lossy().ends_with(".tmp")),
        "{names:?}"
    );
    // A second tree finds the line already there.
    new_tree(&root, "second");
    let ignore = std::fs::read_to_string(root.join(".gitignore")).unwrap();
    assert_eq!(ignore.matches(".worktrees/").count(), 1);
    let listed = text(&["list"], &root, None);
    assert!(
        listed.contains("fix-login") && listed.contains("second"),
        "{listed}"
    );
}

#[test]
fn new_without_a_name_picks_a_random_hermes_name() {
    let (_tmp, root) = repo();
    let tree = new_tree(&root, "");
    assert_eq!(
        std::fs::read_to_string(root.join(".gitignore")).unwrap(),
        ".worktrees/\n"
    );
    let name = tree.path.file_name().unwrap().to_string_lossy().to_string();
    assert!(name.starts_with("hermes-") && name.len() == 15, "{name}");
    let tree = new_tree(&root, "!!!");
    assert!(tree.branch.starts_with("hermes/hermes-"));
}

#[test]
fn names_are_cleaned_so_they_stay_in_the_worktree_folder() {
    for (raw, want) in [
        ("weird name!@#", Some("weird-name")),
        ("../../etc/passwd", Some("etc-passwd")),
        ("--force", Some("force")),
        (r"..\..\win", Some("win")),
        ("C:\\x", Some("C-x")),
        ("..", None),
        ("///", None),
        ("", None),
        ("console", Some("console")),
        ("com", Some("com")),
    ] {
        assert_eq!(tree_name(raw).unwrap().as_deref(), want, "{raw:?}");
    }
    let long = tree_name(&format!("{}-tail", "a".repeat(39)))
        .unwrap()
        .unwrap();
    assert_eq!(long, "a".repeat(39), "trailing '-' after the cut goes too");
    for device in ["CON", "nul.txt", "com1", "LPT9", "aux"] {
        let err = tree_name(device).unwrap_err();
        assert!(err.contains("reserved device name"), "{device}: {err}");
    }

    let (_tmp, root) = repo();
    let tree = new_tree(&root, "../../outside");
    assert_eq!(tree.path, root.join(".worktrees").join("outside"));
    assert!(!root.parent().unwrap().join("outside").exists());
}

#[test]
fn a_taken_name_or_branch_or_bad_ref_is_refused_and_leaves_nothing() {
    let (_tmp, root) = repo();
    new_tree(&root, "dup");
    let err = worktree(&args(&["new", "dup"]), &root, None).unwrap_err();
    assert!(err.contains("Worktree already exists"), "{err}");

    run_git(&root, &["branch", "hermes/taken"]);
    let err = create(&root, "taken").unwrap_err();
    assert!(err.contains("Branch already exists: hermes/taken"), "{err}");
    assert!(!root.join(".worktrees/taken").exists());

    let err = create(&root, "a..b").unwrap_err();
    assert!(err.contains("Failed to create worktree"), "{err}");
    assert!(!root.join(".worktrees/a..b").exists());
    assert_eq!(branches(&root), "hermes/dup\nhermes/taken\nmain");

    let err = create(&root, "nul").unwrap_err();
    assert!(err.contains("reserved device name"), "{err}");
}

#[cfg(unix)]
#[test]
fn a_linked_worktrees_folder_or_gitignore_is_not_followed() {
    let (tmp, root) = repo();
    let outside = tmp.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, root.join(".worktrees")).unwrap();
    let err = create(&root, "x").unwrap_err();
    assert!(err.contains("is not a folder in the repository"), "{err}");
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);

    let (tmp, root) = repo();
    let target = tmp.path().join("elsewhere");
    std::fs::write(&target, "keep").unwrap();
    std::os::unix::fs::symlink(&target, root.join(".gitignore")).unwrap();
    new_tree(&root, "y");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
}

#[cfg(unix)]
#[test]
fn a_gitignore_with_another_hard_link_or_that_is_no_file_is_left_alone() {
    let (tmp, root) = repo();
    let important = tmp.path().join("important");
    std::fs::write(&important, "keep\n").unwrap();
    std::fs::hard_link(&important, root.join(".gitignore")).unwrap();
    new_tree(&root, "x");
    assert_eq!(std::fs::read_to_string(&important).unwrap(), "keep\n");
    assert_eq!(
        std::fs::read_to_string(root.join(".gitignore")).unwrap(),
        "keep\n"
    );

    let (_tmp, root) = repo();
    std::fs::create_dir(root.join(".gitignore")).unwrap();
    new_tree(&root, "y");
    assert!(root.join(".gitignore").is_dir());
}

#[test]
fn a_relative_include_in_the_copied_worktree_config_is_refused() {
    let (tmp, root) = repo();
    run_git(&root, &["config", "extensions.worktreeConfig", "true"]);
    let absolute = tmp.path().join("abs.cfg");
    std::fs::write(&absolute, "").unwrap();
    run_git(
        &root,
        &[
            "config",
            "--worktree",
            "include.path",
            absolute.to_str().unwrap(),
        ],
    );
    new_tree(&root, "fine");
    run_git(
        &root,
        &[
            "config",
            "--worktree",
            "--add",
            "includeIf.onbranch:x.path",
            "rel.cfg",
        ],
    );
    let err = create(&root, "refused").unwrap_err();
    assert!(err.contains("relative path"), "{err}");
    assert!(!root.join(".worktrees/refused").exists());
}

#[test]
fn prune_removes_only_clean_merged_trees_it_made_and_their_branches() {
    let (_tmp, root) = repo();
    assert!(text(&["prune"], &root, None).contains("Nothing to reclaim"));
    let clean = new_tree(&root, "clean");
    let dirty = new_tree(&root, "dirty");
    std::fs::write(dirty.path.join("new.txt"), "work").unwrap();
    let edited = new_tree(&root, "edited");
    std::fs::write(edited.path.join("a.txt"), "changed").unwrap();
    let ahead = new_tree(&root, "ahead");
    run_git(
        &ahead.path,
        &["commit", "-q", "--allow-empty", "-m", "work"],
    );
    let active = new_tree(&root, "active");
    let locked = new_tree(&root, "locked");
    run_git(&root, &["worktree", "lock", locked.path.to_str().unwrap()]);
    let switched = new_tree(&root, "switched");
    run_git(&switched.path, &["checkout", "-q", "-b", "elsewhere"]);
    // Clean, merged trees made by hand, one on a `hermes/` branch.
    let other = root.join(".worktrees/other");
    let hand = root.join(".worktrees/hand");
    for (tree, branch) in [(&other, "feature"), (&hand, "hermes/hand")] {
        let tree = tree.to_str().unwrap();
        run_git(&root, &["worktree", "add", "-q", "-b", branch, tree]);
    }
    std::fs::create_dir(root.join(".worktrees/stray")).unwrap();
    std::fs::write(root.join(".worktrees/file"), "").unwrap();

    for words in [
        &["prune", "--dryrun"][..],
        &["clean", "one"],
        &["gc", "-n", "extra"],
    ] {
        assert_eq!(text(words, &root, Some(&active)), USAGE);
    }
    let planned = text(&["prune", "--dry-run"], &root, Some(&active));
    assert!(
        planned.contains("would remove clean (clean and merged)"),
        "{planned}"
    );
    assert!(planned.contains("1 action(s) planned.") && clean.path.exists());
    assert_eq!(text(&["gc", "-n"], &root, Some(&active)), planned);

    let done = text(&["clean"], &root, Some(&active));
    assert!(
        done.contains("removed clean and branch hermes/clean"),
        "{done}"
    );
    assert!(done.contains("1 action(s) done."), "{done}");
    for (name, reason) in [
        ("dirty", "uncommitted, untracked or ignored files"),
        ("edited", "uncommitted, untracked or ignored files"),
        ("ahead", "commits not on main"),
        ("locked", "locked"),
        ("switched", "not on the branch /worktree new made"),
        ("other", "not made by /worktree new"),
        ("hand", "not made by /worktree new"),
        ("stray", "not a registered worktree"),
    ] {
        assert!(
            done.contains(&format!("    {name}: {reason}\n"))
                || done.ends_with(&format!("    {name}: {reason}")),
            "{name}: {done}"
        );
    }
    assert!(!done.contains("active"), "{done}");
    assert!(!clean.path.exists());
    for kept in [
        &dirty.path,
        &edited.path,
        &ahead.path,
        &active.path,
        &locked.path,
        &switched.path,
        &other,
        &hand,
    ] {
        assert!(kept.join("a.txt").exists(), "{kept:?}");
    }
    let left = branches(&root);
    assert!(!left.contains("hermes/clean"), "{left}");
    for branch in ["feature", "hermes/hand", "hermes/switched", "elsewhere"] {
        assert!(left.lines().any(|line| line == branch), "{branch}: {left}");
    }
}

#[path = "worktree_command_prune_tests.rs"]
mod prune_tests;

use super::*;

#[test]
fn prune_preserves_edits_hidden_by_index_flags() {
    let (_tmp, root) = repo();
    for flag in ["--assume-unchanged", "--skip-worktree"] {
        let tree = new_tree(&root, flag);
        run_git(&tree.path, &["update-index", flag, "a.txt"]);
        let file = tree.path.join("a.txt");
        std::fs::write(&file, "edited").unwrap();
        assert_eq!(run_git(&tree.path, &["status", "--porcelain"]), "");
        let result = text(&["prune"], &root, None);
        assert!(
            result.contains("cannot verify all tracked files"),
            "{result}"
        );
        assert_eq!(std::fs::read_to_string(file).unwrap(), "edited");
    }
}

#[cfg(unix)]
#[test]
fn repository_paths_are_never_trimmed_or_replaced() {
    use std::os::unix::ffi::OsStrExt;
    let (_tmp, root) = repo();
    let sibling = root.with_file_name("proj ");
    std::fs::create_dir(&sibling).unwrap();
    run_git(&sibling, &["init", "-q"]);
    assert_eq!(repo_root(&sibling).unwrap(), Some(sibling.clone()));
    let invalid = root.with_file_name(OsStr::from_bytes(b"proj\xff"));
    std::fs::rename(sibling, &invalid).unwrap();
    assert!(repo_root(&invalid).is_err());
}

/// `worktree remove` deletes ignored files without asking, and the
/// repository's config can hide untracked ones from a plain status.
#[test]
fn prune_keeps_a_tree_with_ignored_or_hidden_untracked_files() {
    let (_tmp, root) = repo();
    let ignored = new_tree(&root, "ignored");
    let common = run_git(&root, &["rev-parse", "--git-common-dir"]);
    std::fs::write(root.join(common).join("info/exclude"), "*.secret\n").unwrap();
    std::fs::write(ignored.path.join("valuable.secret"), "key").unwrap();
    let hidden = new_tree(&root, "hidden");
    run_git(&root, &["config", "status.showUntrackedFiles", "no"]);
    std::fs::write(hidden.path.join("notes.txt"), "work").unwrap();

    let done = text(&["prune"], &root, None);

    assert!(done.contains("Nothing to reclaim"), "{done}");
    assert!(ignored.path.join("valuable.secret").exists());
    assert!(hidden.path.join("notes.txt").exists());
}

#[cfg(unix)]
#[test]
fn prune_never_follows_a_linked_worktrees_folder_or_tree() {
    let (tmp, root) = repo();
    let victim = new_tree(&root, "victim");
    let outside = tmp.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let moved = outside.join("victim");
    let (from, to) = (victim.path.to_str().unwrap(), moved.to_str().unwrap());
    run_git(&root, &["worktree", "move", from, to]);
    std::os::unix::fs::symlink(&moved, &victim.path).unwrap();

    let done = text(&["prune"], &root, None);
    assert!(done.contains("victim: a link, not a folder"), "{done}");
    assert!(moved.join("a.txt").exists());

    std::fs::remove_file(&victim.path).unwrap();
    std::fs::remove_dir(root.join(".worktrees")).unwrap();
    std::os::unix::fs::symlink(&outside, root.join(".worktrees")).unwrap();
    let err = worktree(&args(&["prune"]), &root, None).unwrap_err();
    assert!(err.contains("is not a folder in the repository"), "{err}");
    assert!(moved.join("a.txt").exists());
    assert!(branches(&root).contains("hermes/victim"));
}

/// A `worktree add` that fails part way, or is killed on timeout, may leave
/// files the user wants: nothing is forced away. Here git refuses a path a
/// missing tree is still registered at, which `worktree remove --force`
/// would have unregistered.
#[test]
fn a_failed_create_forces_nothing_away() {
    let (_tmp, root) = repo();
    let stale = root.join(".worktrees/gone");
    run_git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "kept",
            stale.to_str().unwrap(),
        ],
    );
    std::fs::remove_dir_all(&stale).unwrap();

    let err = create(&root, "gone").unwrap_err();

    assert!(err.contains("Failed to create worktree"), "{err}");
    let listed = run_git(&root, &["worktree", "list", "--porcelain"]);
    assert!(listed.contains(".worktrees/gone"), "{listed}");
    assert!(err.contains("branch hermes/gone"), "{err}");
    assert_eq!(branches(&root), "hermes/gone\nkept\nmain");
}

#[test]
fn prune_keeps_a_branch_git_calls_unmerged_and_every_tree_without_a_trunk() {
    let (_tmp, root) = repo();
    run_git(&root, &["branch", "dev"]);
    run_git(&root, &["commit", "-q", "--allow-empty", "-m", "on main"]);
    run_git(&root, &["checkout", "-q", "dev"]);
    let tree = new_tree(&root, "x");
    run_git(&tree.path, &["reset", "-q", "--hard", "main"]);
    let done = text(&["prune"], &root, None);
    assert!(
        done.contains("removed x (branch hermes/x kept: not fully merged)"),
        "{done}"
    );

    let (_tmp, root) = repo();
    run_git(&root, &["branch", "-m", "main", "dev"]);
    new_tree(&root, "y");
    let done = text(&["prune"], &root, None);
    assert!(done.contains("y: no trunk to compare with"), "{done}");
}

#[test]
fn git_bash_paths_become_drive_paths_on_windows_only() {
    for (text, want) in [
        ("/c/Users/r", r"C:\Users\r"),
        ("/cygdrive/d/a/b", r"D:\a\b"),
        ("/mnt/e/x", r"E:\x"),
        ("/c", "/c"),
        ("/home/x", "/home/x"),
        ("/cygdrive/home", "/cygdrive/home"),
        ("C:/x/y", "C:/x/y"),
    ] {
        assert_eq!(git_bash_path(text, true), PathBuf::from(want), "{text}");
    }
    assert_eq!(git_bash_path("/c/x", false), PathBuf::from("/c/x"));
}

#[test]
fn entering_a_tree_moves_the_process_or_reports_why_not() {
    let _lock = test_env_lock::lock();
    let _env = EnvGuard::capture(&["TERMINAL_CWD"]);
    let before = std::env::current_dir().unwrap();
    let (tmp, root) = repo();
    let mut active = None;

    let missing = Active {
        path: tmp.path().join("gone"),
        branch: "hermes/gone".into(),
    };
    let out = enter(&mut active, missing, "made".into());
    assert!(
        out.starts_with("made\n  ⚠ Created worktree but could not enter it:"),
        "{out}"
    );
    assert!(active.is_none());

    let tree = Active {
        path: root.clone(),
        branch: "hermes/here".into(),
    };
    let out = enter(&mut active, tree.clone(), "made".into());
    let moved = std::env::current_dir().unwrap();
    std::env::set_current_dir(&before).unwrap();
    assert!(out.contains("✅ Worktree ready:") && out.contains("Terminal and file tools"));
    assert_eq!(moved.canonicalize().unwrap(), root);
    assert_eq!(
        std::env::var_os("TERMINAL_CWD"),
        Some(root.into_os_string())
    );
    assert_eq!(active, Some(tree));
}

#[tokio::test]
async fn the_command_creates_and_enters_a_tree_from_the_session_folder() {
    use clap::Parser;
    let _lock = test_env_lock::lock_async().await;
    let _env = EnvGuard::capture(&["TERMINAL_CWD"]);
    let before = std::env::current_dir().unwrap();
    let (tmp, root) = repo();
    let cfg = tmp.path().join("config");
    std::fs::create_dir_all(&cfg).unwrap();
    let cli = crate::cli::Cli::try_parse_from([
        "hermes",
        "-C",
        &cfg.display().to_string(),
        "--ignore-user-config",
        "--ignore-rules",
    ])
    .unwrap();
    let mut app = App::new(cli).await.unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    app.set_stream_handle(Some(tx.into()));
    std::env::set_var("TERMINAL_CWD", &root);

    super::super::super::handle_slash_command(&mut app, "/worktree", &["new", "e2e"])
        .await
        .unwrap();
    super::super::super::handle_slash_command(&mut app, "/worktree", &[])
        .await
        .unwrap();
    let moved = std::env::current_dir().unwrap();
    std::env::set_current_dir(&before).unwrap();
    let active = ACTIVE.lock().unwrap_or_else(PoisonError::into_inner).take();

    let wt = root.join(".worktrees").join("e2e");
    assert_eq!(moved.canonicalize().unwrap(), wt);
    assert_eq!(
        active.map(|tree| tree.branch).as_deref(),
        Some("hermes/e2e")
    );
    let shown: Vec<String> = app
        .ui_messages
        .iter()
        .filter_map(|m| m.message.content.clone())
        .collect();
    assert!(
        shown.iter().any(|t| t.contains("✅ Worktree ready:")),
        "{shown:?}"
    );
    assert!(
        shown.iter().any(|t| t.contains("Active worktree:")),
        "{shown:?}"
    );
    assert!(super::super::super::SLASH_COMMANDS
        .iter()
        .any(|(name, _)| *name == "/worktree"));
}

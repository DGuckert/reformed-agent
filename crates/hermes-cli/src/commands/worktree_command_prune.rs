use std::path::{Path, PathBuf};

use hermes_core::git::{GitRead, WorktreeOp};

use super::{
    admin_dir, admin_dirs, contained, git_bash_path, read, worktrees_dir, write, Active,
    GIT_TIMEOUT, OWNER_MARK, TRUNKS,
};

/// A registered worktree: its canonical path, its branch and whether it is
/// locked.
type Registered = (PathBuf, Option<String>, bool);

struct PruneCtx<'a> {
    root: &'a Path,
    trees: Vec<Registered>,
    admins: Vec<(PathBuf, PathBuf)>,
    trunk: Option<&'static str>,
    dry_run: bool,
}

fn registered(root: &Path) -> Result<Vec<Registered>, String> {
    let (_, out) = write(root, WorktreeOp::List { porcelain: true }, GIT_TIMEOUT)?;
    let mut trees: Vec<Registered> = Vec::new();
    for line in out.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            let path = git_bash_path(path, cfg!(windows));
            trees.push((path.canonicalize().unwrap_or(path), None, false));
        } else if let Some(last) = trees.last_mut() {
            if let Some(branch) = line.strip_prefix("branch refs/heads/") {
                last.1 = Some(branch.to_string());
            } else if line == "locked" || line.starts_with("locked ") {
                last.2 = true;
            }
        }
    }
    Ok(trees)
}

fn worktree_entries(root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut entries: Vec<PathBuf> = match worktrees_dir(root) {
        Some(dir) => std::fs::read_dir(dir)
            .map(|dir| dir.filter_map(|e| e.ok().map(|e| e.path())).collect())
            .unwrap_or_default(),
        None if root.join(".worktrees").symlink_metadata().is_ok() => {
            return Err(format!(
                "✗ {} is not a folder in the repository.",
                root.join(".worktrees").display()
            ));
        }
        None => Vec::new(),
    };
    entries.sort();
    Ok(entries)
}

fn resolve_trunk(root: &Path) -> Result<Option<&'static str>, String> {
    for candidate in TRUNKS {
        let args = ["--verify", "--quiet", candidate];
        if read(root, GitRead::RevParse, args, GIT_TIMEOUT)?.0 {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

fn prune_one(
    ctx: &PruneCtx<'_>,
    entry: &Path,
    actions: &mut Vec<String>,
    kept: &mut Vec<String>,
) -> Result<(), String> {
    let name = entry
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let canonical = entry.canonicalize().unwrap_or_else(|_| entry.to_path_buf());
    let tree = ctx.trees.iter().find(|(path, ..)| *path == canonical);
    let branch = tree.and_then(|(_, branch, _)| branch.as_deref());
    let reason = match tree {
        _ if !contained(ctx.root, entry) => Some("a link, not a folder".to_string()),
        None => Some("not a registered worktree".to_string()),
        Some((.., true)) => Some("locked".to_string()),
        Some(_) => match not_made_here(&ctx.admins, entry, branch) {
            Some(reason) => Some(reason.to_string()),
            None => judge(entry, ctx.trunk)?,
        },
    };
    match (reason, branch) {
        (Some(reason), _) => kept.push(format!("    {name}: {reason}")),
        (None, _) if ctx.dry_run => {
            actions.push(format!("  would remove {name} (clean and merged)"));
        }
        (None, branch) => {
            actions.push(remove(ctx.root, entry, &name, branch.unwrap_or_default())?);
        }
    }
    Ok(())
}

/// Upstream's `/worktree prune`, kept to trees `new` made in the real
/// `.worktrees/` folder: a tree goes only when it is registered, unlocked,
/// not this session's, still on the branch `new` made, has no changed,
/// untracked or ignored file and no commit beyond the trunk. That branch is
/// then deleted with `branch -d`.
pub(super) fn prune(root: &Path, active: Option<&Active>, dry_run: bool) -> Result<String, String> {
    let entries = worktree_entries(root)?;
    let ctx = PruneCtx {
        root,
        trees: registered(root)?,
        admins: admin_dirs(root)?,
        trunk: resolve_trunk(root)?,
        dry_run,
    };
    let active = active.and_then(|tree| tree.path.canonicalize().ok());
    let (mut actions, mut kept) = (Vec::new(), Vec::new());
    for entry in entries {
        let canonical = entry.canonicalize().unwrap_or_else(|_| entry.clone());
        let file = entry.symlink_metadata().is_ok_and(|meta| meta.is_file());
        if active.as_ref() == Some(&canonical) || file {
            continue;
        }
        prune_one(&ctx, &entry, &mut actions, &mut kept)?;
    }
    let count = actions.len();
    let mut lines = actions;
    lines.push(match (count, dry_run) {
        (0, _) => "  Nothing to reclaim — remaining trees carry real work.".to_string(),
        (n, true) => format!("  {n} action(s) planned."),
        (n, false) => format!("  {n} action(s) done."),
    });
    if !kept.is_empty() {
        lines.push(format!(
            "  Preserved {} tree(s) with real work:",
            kept.len()
        ));
        lines.extend(kept);
    }
    Ok(lines.join("\n"))
}

/// Why `tree`, on `branch`, does not count as one `new` made, or `None` when
/// its admin folder holds [`OWNER_MARK`] naming that branch.
fn not_made_here(
    admins: &[(PathBuf, PathBuf)],
    tree: &Path,
    branch: Option<&str>,
) -> Option<&'static str> {
    let made = admin_dir(admins, tree)
        .and_then(|admin| std::fs::read_to_string(admin.join(OWNER_MARK)).ok());
    match made {
        None => Some("not made by /worktree new"),
        Some(made) if Some(made.trim_end()) != branch => {
            Some("not on the branch /worktree new made")
        }
        Some(_) => None,
    }
}

/// Why `tree` must stay, or `None` when it is clean and merged.
fn judge(tree: &Path, trunk: Option<&str>) -> Result<Option<String>, String> {
    // Status can miss edits under assume-unchanged or skip-worktree.
    // Only an ordinary cached entry has an uppercase H with ls-files -v.
    let (ok, files) = read(tree, GitRead::LsFiles, ["-v", "-z"], GIT_TIMEOUT)?;
    if !ok
        || files
            .split_terminator('\0')
            .any(|file| !file.starts_with("H "))
    {
        return Ok(Some("cannot verify all tracked files".to_string()));
    }
    // `worktree remove` deletes ignored files, and the repository's
    // `status.showUntrackedFiles` could hide untracked ones, so both are
    // asked for. A status git cannot read counts as uncommitted work.
    let args = ["--porcelain", "--ignored", "--untracked-files=normal"];
    match read(tree, GitRead::Status, args, GIT_TIMEOUT)? {
        (true, out) if out.is_empty() => {}
        _ => return Ok(Some("uncommitted, untracked or ignored files".to_string())),
    }
    let Some(trunk) = trunk else {
        return Ok(Some("no trunk to compare with".to_string()));
    };
    let range = format!("{trunk}..HEAD");
    // A range git cannot read counts as unmerged work.
    let (ok, out) = read(tree, GitRead::Log, ["--format=%H", &range], GIT_TIMEOUT)?;
    let short = trunk
        .trim_start_matches("refs/heads/")
        .trim_start_matches("refs/remotes/");
    Ok((!ok || !out.is_empty()).then(|| format!("commits not on {short}")))
}

fn remove(root: &Path, tree: &Path, name: &str, branch: &str) -> Result<String, String> {
    // Checked again just before git acts, for a folder swapped for a link.
    if !contained(root, tree) {
        return Ok(format!("  kept {name}: no longer a folder in .worktrees"));
    }
    if !write(root, WorktreeOp::Remove(tree), GIT_TIMEOUT)?.0 {
        return Ok(format!("  failed to remove {name}"));
    }
    if write(root, WorktreeOp::DeleteBranch(branch), GIT_TIMEOUT)?.0 {
        Ok(format!("  removed {name} and branch {branch}"))
    } else {
        Ok(format!(
            "  removed {name} (branch {branch} kept: not fully merged)"
        ))
    }
}

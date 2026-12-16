//! `/worktree`: isolated git worktrees (upstream `_handle_worktree_command`
//! in `hermes_cli/cli_commands_mixin.py`, with `_setup_worktree` and the
//! `worktree_gc` pruner).
//!
//! `new [name]` adds `<repo>/.worktrees/<name>` on branch `hermes/<name>`
//! from HEAD and moves this session there: the process folder and
//! `TERMINAL_CWD`, which the terminal and file tools and `/diff` read.
//! `prune [--dry-run]` removes only trees `new` made, inside the real
//! `.worktrees/` folder, with no changed, untracked or ignored file, no lock
//! and no commit beyond the trunk, through git's own `worktree remove` and
//! `branch -d`, which also refuse to lose work; nothing is forced. `new`
//! marks each tree it makes with [`OWNER_MARK`] in the tree's git admin
//! folder. Git runs through [`hermes_core::git::read_only_git`] and
//! [`hermes_core::git::worktree_git`], so the repository's configuration
//! cannot run a filter or a hook.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use hermes_core::git::{GitRead, WorktreeOp};

use super::{emit_command_output, AgentError, App, CommandResult};

/// The tree `new` moved this process into (upstream `_active_worktree`).
static ACTIVE: Mutex<Option<Active>> = Mutex::new(None);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Active {
    path: PathBuf,
    branch: String,
}

const USAGE: &str = "Usage: /worktree [new [name] | list | prune [--dry-run]]";
const NOT_IN_REPO: &str = "Not inside a git repository.";
const GIT_TIMEOUT: Duration = Duration::from_secs(10);
/// A checkout of a large tree takes a while; upstream allows 120 seconds.
const ADD_TIMEOUT: Duration = Duration::from_secs(120);
/// The file in a tree's git admin folder that says `new` made the tree; it
/// holds the branch made with it. `worktree remove` deletes it with the
/// folder.
const OWNER_MARK: &str = "hermes-worktree";
/// Trunks a tree's commits are judged against, in upstream's order.
const TRUNKS: [&str; 5] = [
    "refs/remotes/origin/HEAD",
    "refs/remotes/origin/main",
    "refs/remotes/origin/master",
    "refs/heads/main",
    "refs/heads/master",
];

/// `/worktree [status|new [name]|list|prune [--dry-run]]`. Git runs on the
/// blocking pool, as `worktree add` may take up to [`ADD_TIMEOUT`].
pub(super) async fn handle_worktree_command(
    app: &mut App,
    args: &[&str],
) -> Result<CommandResult, AgentError> {
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let text = tokio::task::spawn_blocking(move || {
        let mut active = ACTIVE.lock().unwrap_or_else(PoisonError::into_inner);
        let cwd = super::diff_command::diff_cwd(std::env::var_os("TERMINAL_CWD"))?;
        match worktree(&args, &cwd, active.as_ref())? {
            Outcome::Text(text) => Ok(text),
            Outcome::Enter(tree, created) => Ok(enter(&mut active, tree, created)),
        }
    })
    .await
    .unwrap_or_else(|err| Err(format!("/worktree stopped: {err}")))
    .unwrap_or_else(|reason| reason);
    emit_command_output(app, text);
    Ok(CommandResult::Handled)
}

#[derive(Debug)]
enum Outcome {
    Text(String),
    /// A new tree to move into, with the lines reporting its creation.
    Enter(Active, String),
}

fn worktree(args: &[String], cwd: &Path, active: Option<&Active>) -> Result<Outcome, String> {
    let sub = args.first().map(|s| s.to_lowercase()).unwrap_or_default();
    let rest = args.get(1..).unwrap_or_default().join(" ");
    let root = repo_root(cwd)?;
    let text = match (sub.as_str(), root) {
        ("" | "status" | "show", root) => status(active, root.is_some()),
        ("new" | "add" | "create", None) => {
            "❌ /worktree new requires being inside a git repository.".to_string()
        }
        ("new" | "add" | "create", Some(root)) => {
            let (tree, note) = create(&root, &rest)?;
            let created = format!(
                "✓ Worktree created: {}\n  Branch: {}\n  Base:   HEAD{note}",
                tree.path.display(),
                tree.branch
            );
            return Ok(Outcome::Enter(tree, created));
        }
        ("list" | "ls" | "prune" | "gc" | "clean", None) => NOT_IN_REPO.to_string(),
        ("list" | "ls", Some(root)) => {
            let (ok, out) = write(&root, WorktreeOp::List { porcelain: false }, GIT_TIMEOUT)?;
            let out = ok.then_some(out).ok_or("  Could not list worktrees.")?;
            let shown: Vec<String> = out.lines().map(|l| format!("  {l}")).collect();
            shown.join("\n")
        }
        ("prune" | "gc" | "clean", Some(root)) => {
            let dry_run = match &args[1..] {
                [] => false,
                [flag]
                    if flag.eq_ignore_ascii_case("--dry-run")
                        || flag.eq_ignore_ascii_case("-n") =>
                {
                    true
                }
                _ => return Ok(Outcome::Text(USAGE.to_string())),
            };
            prune(&root, active, dry_run)?
        }
        (other, _) => format!("  Unknown /worktree subcommand: {other}\n  {USAGE}"),
    };
    Ok(Outcome::Text(text))
}

fn status(active: Option<&Active>, in_repo: bool) -> String {
    let mut lines = match active {
        Some(tree) => vec![
            format!("  Active worktree: {}", tree.path.display()),
            format!("  Branch: {}", tree.branch),
        ],
        None => vec!["  No active worktree for this session.".to_string()],
    };
    if in_repo {
        lines.push("  /worktree new [name] — create one and move this session into it".into());
        lines.push("  /worktree prune      — reclaim clean trees with no unmerged commits".into());
    } else {
        lines.push("  (not inside a git repository)".into());
    }
    lines.join("\n")
}

/// Moves this process into `tree`, as upstream's `move_cli_workspace` does
/// for a local session; a refused move leaves the folder and the active tree
/// as they were.
fn enter(active: &mut Option<Active>, tree: Active, created: String) -> String {
    if let Err(err) = std::env::set_current_dir(&tree.path) {
        return format!("{created}\n  ⚠ Created worktree but could not enter it: {err}");
    }
    std::env::set_var("TERMINAL_CWD", &tree.path);
    let text = format!(
        "{created}\n  ✅ Worktree ready: {}\n  Branch: {}\n  Terminal and file tools now operate in the worktree.",
        tree.path.display(),
        tree.branch
    );
    *active = Some(tree);
    text
}

const UNSAFE: &str = "git could not be run safely here: it is missing, older than 2.39.1, or this repository's configuration could not be read or names a user.";

/// Hardened `git <sub> <args>` in `dir`: whether it succeeded, and its
/// standard output.
fn read<I, S>(
    dir: &Path,
    sub: GitRead,
    args: I,
    timeout: Duration,
) -> Result<(bool, String), String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut cmd = hermes_core::git::read_only_git(dir)
        .ok_or(UNSAFE)?
        .command(sub);
    cmd.args(args);
    finish(hermes_core::git::output_within_timeout(&mut cmd, timeout))
}

/// Hook-free `op` in `dir`, as [`read`] reports it.
fn write(dir: &Path, op: WorktreeOp, timeout: Duration) -> Result<(bool, String), String> {
    let git = hermes_core::git::worktree_git(dir).ok_or(UNSAFE)?;
    finish(git.output(op, timeout))
}

fn finish(out: Option<Output>) -> Result<(bool, String), String> {
    let out = out.ok_or("git timed out or could not start.")?;
    let text = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
    Ok((out.status.success(), text))
}

fn repo_root(cwd: &Path) -> Result<Option<PathBuf>, String> {
    Ok(
        match read(cwd, GitRead::RevParse, ["--show-toplevel"], GIT_TIMEOUT)? {
            (true, out) => Some(git_bash_path(&out, cfg!(windows))),
            _ => None,
        },
    )
}

/// A Git Bash path (`/c/x`, `/cygdrive/c/x`, `/mnt/c/x`) as `C:\x` on
/// Windows, as upstream's `_normalize_git_bash_path`; any other path as is.
fn git_bash_path(text: &str, windows: bool) -> PathBuf {
    let rest = ["/cygdrive/", "/mnt/", "/"]
        .iter()
        .find_map(|prefix| text.strip_prefix(prefix));
    match rest.map(str::as_bytes) {
        Some([drive, tail @ ..])
            if windows && drive.is_ascii_alphabetic() && tail.first() == Some(&b'/') =>
        {
            let tail = String::from_utf8_lossy(&tail[1..]);
            PathBuf::from(format!(
                "{}:\\{}",
                drive.to_ascii_uppercase() as char,
                tail.replace('/', "\\")
            ))
        }
        _ => PathBuf::from(text),
    }
}

/// Upstream's tree name: runs of anything but letters, digits, `.`, `_`
/// and `-` become `-`, leading and trailing `-`, `.` and `_` go, and at
/// most 40 characters stay. So no name holds a separator, starts with `-`
/// or is `..`. `None` when nothing is left. A Windows device name is
/// refused everywhere, so a repository works the same on every system.
fn tree_name(raw: &str) -> Result<Option<String>, String> {
    let mut name = String::new();
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            name.push(c);
        } else if !name.ends_with('-') {
            name.push('-');
        }
    }
    let trim = |s: &str| s.trim_matches(['-', '.', '_']).to_string();
    let name = trim(&trim(&name).chars().take(40).collect::<String>());
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit());
    if device {
        return Err(format!("✗ '{name}' is a reserved device name on Windows."));
    }
    Ok((!name.is_empty()).then_some(name))
}

/// Makes the tree and its branch and marks the tree as this command's. The
/// text is a line to add to the report, or empty.
fn create(root: &Path, raw: &str) -> Result<(Active, String), String> {
    let name = tree_name(raw)?
        .unwrap_or_else(|| format!("hermes-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]));
    let branch = format!("hermes/{name}");
    let dir = root.join(".worktrees");
    let path = dir.join(&name);
    if path.symlink_metadata().is_ok() {
        return Err(format!(
            "✗ Worktree already exists: {}\n  Pick a different name, or remove it with: git worktree remove {}",
            path.display(),
            path.display()
        ));
    }
    let reference = format!("refs/heads/{branch}");
    let args = ["--verify", "--quiet", &reference];
    if read(root, GitRead::RevParse, args, GIT_TIMEOUT)?.0 {
        return Err(format!("✗ Branch already exists: {branch}"));
    }
    copied_config_is_safe(root)?;
    let _ = std::fs::create_dir(&dir);
    // A link named `.worktrees` would put the tree outside the repository.
    if worktrees_dir(root).is_none() {
        return Err(format!(
            "✗ {} is not a folder in the repository.",
            dir.display()
        ));
    }
    ignore_worktrees(root);
    let add = WorktreeOp::Add {
        branch: &branch,
        path: &path,
    };
    if !write(root, add, ADD_TIMEOUT).is_ok_and(|(ok, _)| ok) {
        return Err(add_failed(root, &path, &branch));
    }
    let note = match mark(root, &path, &branch) {
        Ok(()) => String::new(),
        Err(err) => format!(
            "\n  ⚠ Could not mark it as this command's, so /worktree prune will keep it: {err}"
        ),
    };
    Ok((Active { path, branch }, note))
}

/// `worktree add` is not transactional, and a timed-out one is killed part
/// way. A tree it left stays for the user to inspect, as files may already
/// have been written into it. Without one, the branch, which did not exist
/// before and points at HEAD, goes with `branch -d`, so a retry is not
/// blocked.
fn add_failed(root: &Path, path: &Path, branch: &str) -> String {
    let failed = "✗ Failed to create worktree: git worktree add failed or timed out.";
    if path.symlink_metadata().is_ok() {
        return format!(
            "{failed}\n  Left in place for inspection: {} (branch {branch})",
            path.display()
        );
    }
    let _ = write(root, WorktreeOp::DeleteBranch(branch), GIT_TIMEOUT);
    failed.to_string()
}

/// Writes [`OWNER_MARK`], holding `branch`, into the git admin folder of the
/// tree `new` has just made.
fn mark(root: &Path, tree: &Path, branch: &str) -> Result<(), String> {
    use std::io::Write;
    let admin = admin_dir(&admin_dirs(root)?, tree).ok_or("its git admin folder was not found")?;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(admin.join(OWNER_MARK))
        .and_then(|mut file| writeln!(file, "{branch}"))
        .map_err(|err| err.to_string())
}

/// Each linked worktree's git admin folder with the canonical tree it
/// serves, read from the `gitdir` file git keeps there.
fn admin_dirs(root: &Path) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    let args = ["--path-format=absolute", "--git-common-dir"];
    let (ok, out) = read(root, GitRead::RevParse, args, GIT_TIMEOUT)?;
    let common = ok
        .then(|| git_bash_path(&out, cfg!(windows)))
        .ok_or("✗ Cannot find the repository's git folder.")?;
    let admins = std::fs::read_dir(common.join("worktrees"))
        .into_iter()
        .flatten()
        .flatten();
    Ok(admins
        .filter_map(|entry| {
            let admin = entry.path();
            let gitdir = std::fs::read_to_string(admin.join("gitdir")).ok()?;
            // A relative `gitdir` (`worktree.useRelativePaths`) is relative to
            // the admin folder.
            let dotgit = admin.join(git_bash_path(gitdir.trim_end(), cfg!(windows)));
            let tree = dotgit.parent()?.canonicalize().ok()?;
            Some((admin, tree))
        })
        .collect())
}

fn admin_dir(admins: &[(PathBuf, PathBuf)], tree: &Path) -> Option<PathBuf> {
    let tree = tree.canonicalize().ok()?;
    admins
        .iter()
        .find(|(_, served)| *served == tree)
        .map(|(admin, _)| admin.clone())
}

/// `<root>/.worktrees` when it is a real folder, not a link, directly inside
/// the repository.
fn worktrees_dir(root: &Path) -> Option<PathBuf> {
    let dir = root.join(".worktrees");
    let real = dir.symlink_metadata().ok()?.is_dir();
    let inside = dir.canonicalize().ok()?.parent() == Some(root.canonicalize().ok()?.as_path());
    (real && inside).then_some(dir)
}

/// Whether `tree` is a real folder, not a link, directly inside
/// [`worktrees_dir`].
fn contained(root: &Path, tree: &Path) -> bool {
    let dir = worktrees_dir(root).and_then(|dir| dir.canonicalize().ok());
    match (dir, tree.symlink_metadata(), tree.canonicalize()) {
        (Some(dir), Ok(meta), Ok(tree)) => meta.is_dir() && tree.parent() == Some(dir.as_path()),
        _ => false,
    }
}

/// `worktree add` copies `config.worktree` into the new tree's git folder,
/// where a relative include names another file than the one checked, as
/// upstream's `workspace_git(worktree_add=True)` refuses.
fn copied_config_is_safe(root: &Path) -> Result<(), String> {
    let args = ["--path-format=absolute", "--git-path", "config.worktree"];
    let (ok, out) = read(root, GitRead::RevParse, args, GIT_TIMEOUT)?;
    let unreadable = "✗ Cannot read the repository's worktree config.";
    let file = ok
        .then(|| git_bash_path(&out, cfg!(windows)))
        .ok_or(unreadable)?;
    if !file.exists() {
        return Ok(());
    }
    let args = [
        OsStr::new("--file"),
        file.as_os_str(),
        OsStr::new("--get-regexp"),
        OsStr::new(r"^include(if\..*)?\.path$"),
    ];
    let (_, out) = read(root, GitRead::Config, args, GIT_TIMEOUT)?;
    let relative = out
        .lines()
        .any(|line| !Path::new(line.split_once(' ').map_or("", |(_, v)| v)).is_absolute());
    if relative {
        return Err("✗ Refused: config.worktree includes a file by a relative path.".to_string());
    }
    Ok(())
}

/// Adds `.worktrees/` to the repository's `.gitignore` when missing, as
/// upstream does. Best effort: a link, a file that is not a regular one or
/// one with other hard links is left alone, and the new text replaces the
/// file by rename, so no other file changes and no reader sees half of it.
fn ignore_worktrees(root: &Path) {
    use std::io::Write;
    let file = root.join(".gitignore");
    let meta = file.symlink_metadata();
    let existing = match &meta {
        Ok(meta) if !meta.is_file() || hard_links(meta) > 1 => return,
        Ok(_) => match std::fs::read_to_string(&file) {
            Ok(text) => text,
            Err(_) => return,
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => return,
    };
    let lines = existing.trim_start_matches('\u{feff}');
    if lines.lines().any(|line| line == ".worktrees/") {
        return;
    }
    let sep = if lines.is_empty() || lines.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let tmp = root.join(format!(".gitignore.{}.tmp", uuid::Uuid::new_v4().simple()));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .and_then(|mut f| {
            writeln!(f, "{existing}{sep}.worktrees/")?;
            if let Ok(meta) = &meta {
                f.set_permissions(meta.permissions())?;
            }
            f.sync_all()
        })
        .and_then(|()| std::fs::rename(&tmp, &file));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

#[cfg(unix)]
fn hard_links(meta: &std::fs::Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::nlink(meta)
}

/// Stable Rust cannot read the count on Windows; the rename still leaves any
/// other link's file as it was.
#[cfg(not(unix))]
fn hard_links(_: &std::fs::Metadata) -> u64 {
    1
}

#[path = "worktree_command_prune.rs"]
mod worktree_command_prune;

use worktree_command_prune::prune;

#[cfg(test)]
#[path = "worktree_command_tests.rs"]
mod tests;

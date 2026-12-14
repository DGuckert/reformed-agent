//! `/worktree`: isolated git worktrees (upstream `_handle_worktree_command`
//! in `hermes_cli/cli_commands_mixin.py`, with `_setup_worktree` and the
//! `worktree_gc` pruner).
//!
//! `new [name]` adds `<repo>/.worktrees/<name>` on branch `hermes/<name>`
//! from HEAD and moves this session there: the process folder and
//! `TERMINAL_CWD`, which the terminal and file tools and `/diff` read.
//! `prune [--dry-run]` removes only clean trees under `.worktrees/` with no
//! commits beyond the trunk, through git's own `worktree remove` and
//! `branch -d`, which also refuse to lose work. Git runs through
//! [`hermes_core::git::read_only_git`], so the repository's configuration
//! cannot run a filter or a hook.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use hermes_core::git::{GitRead, ReadOnlyGit};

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
            let tree = create(&root, &rest)?;
            let created = format!(
                "✓ Worktree created: {}\n  Branch: {}\n  Base:   HEAD",
                tree.path.display(),
                tree.branch
            );
            return Ok(Outcome::Enter(tree, created));
        }
        ("list" | "ls" | "prune" | "gc" | "clean", None) => NOT_IN_REPO.to_string(),
        ("list" | "ls", Some(root)) => {
            let (ok, out) = git(&root, worktree_cmd, ["list"], GIT_TIMEOUT)?;
            let out = ok.then_some(out).ok_or("  Could not list worktrees.")?;
            let shown: Vec<String> = out.lines().map(|l| format!("  {l}")).collect();
            shown.join("\n")
        }
        ("prune" | "gc" | "clean", Some(root)) => {
            let rest = rest.to_lowercase();
            let dry_run = rest.contains("--dry-run") || rest.split(' ').any(|w| w == "-n");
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

fn worktree_cmd(git: ReadOnlyGit) -> Command {
    git.write("worktree")
}

/// Hardened git in `dir`: whether it succeeded, and its standard output.
fn git<I, S>(
    dir: &Path,
    sub: fn(ReadOnlyGit) -> Command,
    args: I,
    timeout: Duration,
) -> Result<(bool, String), String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let git = hermes_core::git::read_only_git(dir).ok_or(
        "git could not be run safely here: it is missing, older than 2.39.1, or this repository's configuration could not be read or names a user.",
    )?;
    let mut cmd = sub(git);
    cmd.args(args);
    let out = hermes_core::git::output_within_timeout(&mut cmd, timeout)
        .ok_or("git timed out or could not start.")?;
    let text = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
    Ok((out.status.success(), text))
}

fn repo_root(cwd: &Path) -> Result<Option<PathBuf>, String> {
    let rev_parse = |git: ReadOnlyGit| git.command(GitRead::RevParse);
    Ok(
        match git(cwd, rev_parse, ["--show-toplevel"], GIT_TIMEOUT)? {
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

fn create(root: &Path, raw: &str) -> Result<Active, String> {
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
    let rev_parse = |git: ReadOnlyGit| git.command(GitRead::RevParse);
    let reference = format!("refs/heads/{branch}");
    let args = ["--verify", "--quiet", &reference];
    let taken = git(root, rev_parse, args, GIT_TIMEOUT)?;
    if taken.0 {
        return Err(format!("✗ Branch already exists: {branch}"));
    }
    copied_config_is_safe(root)?;
    let _ = std::fs::create_dir(&dir);
    // A link named `.worktrees` would put the tree outside the repository.
    let inside = matches!(
        (dir.symlink_metadata(), dir.canonicalize(), root.canonicalize()),
        (Ok(meta), Ok(dir), Ok(root)) if meta.is_dir() && dir.parent() == Some(root.as_path())
    );
    if !inside {
        return Err(format!(
            "✗ {} is not a folder in the repository.",
            dir.display()
        ));
    }
    ignore_worktrees(root);
    let add = [
        OsStr::new("add"),
        OsStr::new("-b"),
        OsStr::new(&branch),
        OsStr::new("--"),
        path.as_os_str(),
        OsStr::new("HEAD"),
    ];
    if git(root, worktree_cmd, add, ADD_TIMEOUT).is_ok_and(|(ok, _)| ok) {
        return Ok(Active { path, branch });
    }
    // `worktree add` is not transactional: sweep the tree and branch this
    // call made (neither existed before it), so a retry is not blocked.
    // `remove` acts only on a registered worktree.
    let remove = [
        OsStr::new("remove"),
        OsStr::new("--force"),
        path.as_os_str(),
    ];
    let _ = git(root, worktree_cmd, remove, GIT_TIMEOUT);
    let _ = git(
        root,
        |git| git.write("branch"),
        ["-d", &branch],
        GIT_TIMEOUT,
    );
    Err("✗ Failed to create worktree: git worktree add failed or timed out.".to_string())
}

/// `worktree add` copies `config.worktree` into the new tree's git folder,
/// where a relative include names another file than the one checked, as
/// upstream's `workspace_git(worktree_add=True)` refuses.
fn copied_config_is_safe(root: &Path) -> Result<(), String> {
    let rev_parse = |git: ReadOnlyGit| git.command(GitRead::RevParse);
    let args = ["--path-format=absolute", "--git-path", "config.worktree"];
    let (ok, out) = git(root, rev_parse, args, GIT_TIMEOUT)?;
    let unreadable = "✗ Cannot read the repository's worktree config.";
    let file = ok
        .then(|| git_bash_path(&out, cfg!(windows)))
        .ok_or(unreadable)?;
    if !file.exists() {
        return Ok(());
    }
    let config = |git: ReadOnlyGit| git.command(GitRead::Config);
    let args = [
        OsStr::new("--file"),
        file.as_os_str(),
        OsStr::new("--get-regexp"),
        OsStr::new(r"^include(if\..*)?\.path$"),
    ];
    let (_, out) = git(root, config, args, GIT_TIMEOUT)?;
    let relative = out
        .lines()
        .any(|line| !Path::new(line.split_once(' ').map_or("", |(_, v)| v)).is_absolute());
    if relative {
        return Err("✗ Refused: config.worktree includes a file by a relative path.".to_string());
    }
    Ok(())
}

/// Adds `.worktrees/` to the repository's `.gitignore` when missing, as
/// upstream does. Best effort, and never through a link.
fn ignore_worktrees(root: &Path) {
    use std::io::Write;
    let file = root.join(".gitignore");
    if file
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
    {
        return;
    }
    let existing = std::fs::read_to_string(&file).unwrap_or_default();
    let existing = existing.trim_start_matches('\u{feff}');
    if existing.lines().any(|line| line == ".worktrees/") {
        return;
    }
    let sep = if existing.is_empty() || existing.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file)
        .and_then(|mut f| writeln!(f, "{sep}.worktrees/"));
}

/// Paths and branches of the repository's registered worktrees.
fn registered(root: &Path) -> Result<Vec<(PathBuf, Option<String>)>, String> {
    let (_, out) = git(root, worktree_cmd, ["list", "--porcelain"], GIT_TIMEOUT)?;
    let mut trees: Vec<(PathBuf, Option<String>)> = Vec::new();
    for line in out.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            let path = git_bash_path(path, cfg!(windows));
            trees.push((path.canonicalize().unwrap_or(path), None));
        } else if let (Some(branch), Some(last)) =
            (line.strip_prefix("branch refs/heads/"), trees.last_mut())
        {
            last.1 = Some(branch.to_string());
        }
    }
    Ok(trees)
}

/// Upstream's `/worktree prune`, kept to `.worktrees/`: a tree goes only when
/// it is registered, not this session's, has no uncommitted or untracked
/// file and no commit beyond the trunk. Only its own `hermes/` branch is
/// deleted, with `branch -d`.
fn prune(root: &Path, active: Option<&Active>, dry_run: bool) -> Result<String, String> {
    let trees = registered(root)?;
    let active = active.and_then(|tree| tree.path.canonicalize().ok());
    let rev_parse = |git: ReadOnlyGit| git.command(GitRead::RevParse);
    let mut trunk = None;
    for candidate in TRUNKS {
        let args = ["--verify", "--quiet", candidate];
        if git(root, rev_parse, args, GIT_TIMEOUT)?.0 {
            trunk = Some(candidate);
            break;
        }
    }
    let mut entries: Vec<PathBuf> = std::fs::read_dir(root.join(".worktrees"))
        .map(|dir| dir.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    entries.sort();
    let (mut actions, mut kept) = (Vec::new(), Vec::new());
    for entry in entries {
        let name = entry
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let canonical = entry.canonicalize().unwrap_or_else(|_| entry.clone());
        if active.as_ref() == Some(&canonical) || !entry.is_dir() {
            continue;
        }
        let Some((_, branch)) = trees.iter().find(|(path, _)| *path == canonical) else {
            kept.push(format!("    {name}: not a registered worktree"));
            continue;
        };
        match judge(&entry, trunk)? {
            Some(reason) => kept.push(format!("    {name}: {reason}")),
            None if dry_run => actions.push(format!("  would remove {name} (clean and merged)")),
            None => actions.push(remove(root, &entry, &name, branch.as_deref())?),
        }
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

/// Why `tree` must stay, or `None` when it is clean and merged.
fn judge(tree: &Path, trunk: Option<&str>) -> Result<Option<String>, String> {
    let status = |git: ReadOnlyGit| git.command(GitRead::Status);
    // A status git cannot read counts as uncommitted work.
    match git(tree, status, ["--porcelain"], GIT_TIMEOUT)? {
        (true, out) if out.is_empty() => {}
        _ => return Ok(Some("uncommitted changes".to_string())),
    }
    let Some(trunk) = trunk else {
        return Ok(Some("no trunk to compare with".to_string()));
    };
    let log = |git: ReadOnlyGit| git.command(GitRead::Log);
    let range = format!("{trunk}..HEAD");
    // A range git cannot read counts as unmerged work.
    let (ok, out) = git(tree, log, ["--format=%H", &range], GIT_TIMEOUT)?;
    let short = trunk
        .trim_start_matches("refs/heads/")
        .trim_start_matches("refs/remotes/");
    Ok((!ok || !out.is_empty()).then(|| format!("commits not on {short}")))
}

fn remove(root: &Path, tree: &Path, name: &str, branch: Option<&str>) -> Result<String, String> {
    let args = [OsStr::new("remove"), tree.as_os_str()];
    if !git(root, worktree_cmd, args, GIT_TIMEOUT)?.0 {
        return Ok(format!("  failed to remove {name}"));
    }
    match branch.filter(|b| b.starts_with("hermes/")) {
        Some(b) if git(root, |git| git.write("branch"), ["-d", b], GIT_TIMEOUT)?.0 => {
            Ok(format!("  removed {name} and branch {b}"))
        }
        Some(b) => Ok(format!(
            "  removed {name} (branch {b} kept: not fully merged)"
        )),
        None => Ok(format!("  removed {name}")),
    }
}

#[cfg(test)]
#[path = "worktree_command_tests.rs"]
mod tests;

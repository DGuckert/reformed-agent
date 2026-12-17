//! Code execution tool: run local non-Python snippets through hermes_tools RPC.

use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::{json, Value};

use hermes_core::{tool_schema, JsonSchema, ToolError, ToolHandler, ToolSchema};

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

// ---------------------------------------------------------------------------
// CodeExecutionBackend trait
// ---------------------------------------------------------------------------

/// Backend for code execution operations.
#[async_trait]
pub trait CodeExecutionBackend: Send + Sync {
    /// Execute code and return the output.
    async fn execute(
        &self,
        code: &str,
        language: Option<&str>,
        timeout: Option<u64>,
    ) -> Result<String, ToolError>;
}

// ---------------------------------------------------------------------------
// ExecuteCodeHandler
// ---------------------------------------------------------------------------

/// Tool for executing code in a sandboxed environment.
pub struct ExecuteCodeHandler {
    backend: Arc<dyn CodeExecutionBackend>,
}

impl ExecuteCodeHandler {
    pub fn new(backend: Arc<dyn CodeExecutionBackend>) -> Self {
        Self { backend }
    }
}

#[async_trait]
impl ToolHandler for ExecuteCodeHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let code = params
            .get("code")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'code' parameter".into()))?;

        let language = params
            .get("language")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                ToolError::InvalidParams(
                    "Missing 'language' parameter; Python is not a default in Reformed Agent"
                        .into(),
                )
            })?;
        let timeout = params.get("timeout").and_then(|v| v.as_u64());

        self.backend.execute(code, Some(language), timeout).await
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "code".into(),
            json!({
                "type": "string",
                "description": "The code to execute"
            }),
        );
        props.insert(
            "language".into(),
            json!({
                "type": "string",
                "description": "Programming language. Python execution is disabled in Reformed Agent's Rust-only runtime.",
                "enum": ["javascript", "typescript", "bash", "sh"]
            }),
        );
        props.insert(
            "timeout".into(),
            json!({
                "type": "integer",
                "description": "Execution timeout in seconds (default: 30)",
                "default": 30
            }),
        );

        tool_schema(
            "execute_code",
            "Execute code in a sandboxed environment. Supports JavaScript, TypeScript, and shell snippets; Python execution is disabled in Reformed Agent's Rust-only runtime.",
            JsonSchema::object(props, vec!["code".into(), "language".into()]),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MsixGitEntry {
    PackagedSubdir {
        rel: &'static [&'static str],
        has_direct_git: bool,
    },
    SharedAliasDir,
}

fn unquote_path_entry(entry: &str) -> &str {
    entry
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(entry)
}

fn is_local_absolute_path(raw: &str) -> bool {
    let raw = unquote_path_entry(raw);
    let bytes = raw.as_bytes();
    if bytes.is_empty()
        || (bytes.len() >= 2
            && matches!(bytes[0], b'\\' | b'/')
            && matches!(bytes[1], b'\\' | b'/'))
    {
        return false;
    }
    let win_drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    win_drive || Path::new(raw).is_absolute()
}

fn has_path_segment_ci(raw: &str, needle: &str) -> bool {
    unquote_path_entry(raw)
        .split(['\\', '/'])
        .any(|seg| seg.eq_ignore_ascii_case(needle))
}

fn last_path_segment(raw: &str) -> &str {
    unquote_path_entry(raw)
        .trim_end_matches(['\\', '/'])
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
}

fn join_segments(root: &Path, segments: &[&str]) -> PathBuf {
    segments
        .iter()
        .fold(root.to_path_buf(), |acc, seg| acc.join(seg))
}

pub(crate) fn find_path_key(
    env: &BTreeMap<String, String>,
    case_insensitive: bool,
) -> Option<String> {
    if env.contains_key("PATH") {
        return Some("PATH".to_string());
    }
    if case_insensitive {
        return env
            .keys()
            .find(|key| key.eq_ignore_ascii_case("PATH"))
            .cloned();
    }
    None
}

fn find_git_sibling_shell(dir: &Path, shell: &str, is_file: fn(&Path) -> bool) -> Option<String> {
    if !last_path_segment(&dir.to_string_lossy()).eq_ignore_ascii_case("cmd")
        || !is_file(&dir.join("git.exe"))
    {
        return None;
    }
    let root = dir.parent()?;
    [&["bin"][..], &["usr", "bin"][..]]
        .into_iter()
        .find_map(|rel| {
            let exe = join_segments(root, rel).join(shell);
            is_file(&exe).then(|| exe.to_string_lossy().into_owned())
        })
}

/// Resolves a Windows shell binary (`bash.exe` or `sh.exe`) from `PATH`,
/// skipping relative, UNC, `System32` (WSL), and `WindowsApps` entries.
pub(crate) fn resolve_windows_shell_or_default(
    lang: &str,
    default_interpreter: &str,
    env: &BTreeMap<String, String>,
    sep: Option<char>,
    is_file: fn(&Path) -> bool,
) -> String {
    let Some((sep, path_key)) = sep.zip(find_path_key(env, true)) else {
        return default_interpreter.to_string();
    };
    let names: &[&str] = if lang == "sh" {
        &["sh.exe", "bash.exe"]
    } else {
        &["bash.exe"]
    };
    let safe_dirs: Vec<&str> = env[&path_key]
        .split(sep)
        .map(unquote_path_entry)
        .filter(|e| {
            is_local_absolute_path(e)
                && !has_path_segment_ci(e, "System32")
                && !has_path_segment_ci(e, "WindowsApps")
        })
        .collect();
    for name in names {
        let found = safe_dirs
            .iter()
            .find_map(|d| {
                let exe = Path::new(d).join(name);
                is_file(&exe).then(|| exe.to_string_lossy().into_owned())
            })
            .or_else(|| {
                safe_dirs
                    .iter()
                    .find_map(|d| find_git_sibling_shell(Path::new(d), name, is_file))
            });
        if let Some(exe) = found {
            return exe;
        }
    }
    default_interpreter.to_string()
}

fn msix_git_entry(entry: &str, is_file: fn(&Path) -> bool) -> Option<MsixGitEntry> {
    let clean = unquote_path_entry(entry);
    if !is_local_absolute_path(clean) || !has_path_segment_ci(clean, "WindowsApps") {
        return None;
    }
    let dir = Path::new(clean);
    let last = last_path_segment(clean);
    if last.eq_ignore_ascii_case("cmd") && is_file(&dir.join("git.exe")) {
        return Some(MsixGitEntry::PackagedSubdir {
            rel: &["cmd"],
            has_direct_git: true,
        });
    }
    if last.eq_ignore_ascii_case("bin") {
        let parent = dir.parent()?;
        if last_path_segment(&parent.to_string_lossy()).eq_ignore_ascii_case("usr")
            && parent
                .parent()
                .is_some_and(|root| is_file(&root.join("cmd").join("git.exe")))
        {
            return Some(MsixGitEntry::PackagedSubdir {
                rel: &["usr", "bin"],
                has_direct_git: false,
            });
        }
        let has_direct_git = is_file(&dir.join("git.exe"));
        if has_direct_git || is_file(&parent.join("cmd").join("git.exe")) {
            return Some(MsixGitEntry::PackagedSubdir {
                rel: &["bin"],
                has_direct_git,
            });
        }
    }
    if last.eq_ignore_ascii_case("WindowsApps") && is_file(&dir.join("git.exe")) {
        return Some(MsixGitEntry::SharedAliasDir);
    }
    None
}

fn is_verified_non_msix_git_root(root: &Path, is_file: fn(&Path) -> bool) -> bool {
    let text = root.to_string_lossy();
    is_local_absolute_path(&text)
        && !has_path_segment_ci(&text, "WindowsApps")
        && is_file(&root.join("cmd").join("git.exe"))
}

fn non_msix_git_root_from_entry(entry: &str, is_file: fn(&Path) -> bool) -> Option<PathBuf> {
    let clean = unquote_path_entry(entry);
    if !is_local_absolute_path(clean) || has_path_segment_ci(clean, "WindowsApps") {
        return None;
    }
    let last = last_path_segment(clean);
    if !last.eq_ignore_ascii_case("cmd") && !last.eq_ignore_ascii_case("bin") {
        return None;
    }
    let parent = Path::new(clean).parent()?;
    is_verified_non_msix_git_root(parent, is_file).then(|| parent.to_path_buf())
}

fn find_non_msix_git_root(
    entries: &[&str],
    env: &BTreeMap<String, String>,
    hermes_home: Option<&Path>,
    is_file: fn(&Path) -> bool,
) -> Option<PathBuf> {
    if let Some(root) = entries
        .iter()
        .find_map(|e| non_msix_git_root_from_entry(e, is_file))
    {
        return Some(root);
    }
    let home_dir = hermes_home.map(|home| home.join("tools").join("git"));
    let env_dirs = [
        ("ProgramFiles", &["Git"][..]),
        ("ProgramFiles(x86)", &["Git"][..]),
        ("LOCALAPPDATA", &["Programs", "Git"][..]),
    ]
    .into_iter()
    .filter_map(|(var, rel)| {
        let base = env
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(var))
            .map(|(_, v)| v.as_str())?;
        Some(join_segments(Path::new(unquote_path_entry(base)), rel))
    });
    home_dir
        .into_iter()
        .chain(env_dirs)
        .find(|root| is_verified_non_msix_git_root(root, is_file))
}

fn push_dedup_cmd(out: &mut Vec<String>, cmd_str: &str) {
    let target = cmd_str.trim_end_matches(['\\', '/']);
    if !out.iter().any(|p| {
        unquote_path_entry(p)
            .trim_end_matches(['\\', '/'])
            .eq_ignore_ascii_case(target)
    }) {
        out.push(cmd_str.to_string());
    }
}

fn push_rewritten_msix_entry(
    out: &mut Vec<String>,
    entry: &str,
    kind: Option<MsixGitEntry>,
    root: &Path,
    cmd_str: &str,
    is_dir: fn(&Path) -> bool,
) {
    match kind {
        Some(MsixGitEntry::PackagedSubdir {
            rel,
            has_direct_git,
        }) => {
            let candidate = join_segments(root, rel);
            if is_dir(&candidate) {
                out.push(candidate.to_string_lossy().into_owned());
            } else {
                if has_direct_git {
                    push_dedup_cmd(out, cmd_str);
                }
                out.push(entry.to_string());
            }
        }
        Some(MsixGitEntry::SharedAliasDir) => {
            push_dedup_cmd(out, cmd_str);
            out.push(entry.to_string());
        }
        None => out.push(entry.to_string()),
    }
}

/// Preserves `PATH` order while substituting inherited MSIX `WindowsApps` Git
/// directories with a verified non-`WindowsApps` Git root so external children
/// spawned by `execute_code` can invoke `git` without `Access is denied`.
pub(crate) fn apply_msix_git_path_in_env(
    env: &mut BTreeMap<String, String>,
    sep: Option<char>,
    hermes_home: Option<&Path>,
    is_file: fn(&Path) -> bool,
    is_dir: fn(&Path) -> bool,
) {
    let Some((sep, path_key)) = sep.zip(find_path_key(env, true)) else {
        return;
    };
    let path_val = env[&path_key].as_str();
    if !path_val.to_ascii_lowercase().contains("windowsapps") {
        return;
    }
    let entries: Vec<&str> = path_val.split(sep).collect();
    let kinds: Vec<Option<MsixGitEntry>> =
        entries.iter().map(|e| msix_git_entry(e, is_file)).collect();
    if kinds.iter().all(Option::is_none) {
        return;
    }
    let Some(root) = find_non_msix_git_root(&entries, env, hermes_home, is_file) else {
        return;
    };
    let cmd_str = root.join("cmd").to_string_lossy().into_owned();
    let mut out = Vec::with_capacity(entries.len() + 1);
    for (entry, kind) in entries.iter().zip(kinds) {
        push_rewritten_msix_entry(&mut out, entry, kind, &root, &cmd_str, is_dir);
    }
    env.insert(path_key, out.join(&sep.to_string()));
}

#[cfg(test)]
#[path = "code_execution_tests.rs"]
mod tests;

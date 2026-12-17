//! Text-to-speech tool

use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::{json, Value};

use hermes_config::file_safety::normalize_path_lexical;
use hermes_core::{tool_schema, JsonSchema, ToolError, ToolHandler, ToolSchema};

use std::ffi::OsStr;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use crate::credential_guard::CredentialGuard;

// ---------------------------------------------------------------------------
// TtsBackend trait
// ---------------------------------------------------------------------------

/// Backend for text-to-speech operations.
#[async_trait]
pub trait TtsBackend: Send + Sync {
    /// Convert text to speech.
    async fn synthesize(
        &self,
        text: &str,
        voice: Option<&str>,
        provider: Option<&str>,
        output_path: Option<&str>,
        speed: Option<f64>,
    ) -> Result<String, ToolError>;
}

// ---------------------------------------------------------------------------
// TextToSpeechHandler
// ---------------------------------------------------------------------------

/// Tool for converting text to speech using various TTS providers.
pub struct TextToSpeechHandler {
    backend: Arc<dyn TtsBackend>,
}

impl TextToSpeechHandler {
    pub fn new(backend: Arc<dyn TtsBackend>) -> Self {
        Self { backend }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathEntryKind {
    Symlink,
    Directory,
    Other,
}

trait OutputPathFs {
    fn home_dir(&self) -> Option<PathBuf>;
    fn absolute(&self, path: &Path) -> io::Result<PathBuf>;
    fn entry_kind(&self, path: &Path) -> io::Result<Option<PathEntryKind>>;
    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf>;
    fn read_link(&self, path: &Path) -> io::Result<PathBuf>;
}

struct RealOutputPathFs;

fn classify_existing_meta(meta: &std::fs::Metadata) -> PathEntryKind {
    if meta.file_type().is_symlink() {
        PathEntryKind::Symlink
    } else if meta.is_dir() {
        PathEntryKind::Directory
    } else {
        PathEntryKind::Other
    }
}

fn classify_metadata(result: io::Result<std::fs::Metadata>) -> io::Result<Option<PathEntryKind>> {
    match result {
        Ok(meta) => Ok(Some(classify_existing_meta(&meta))),
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

impl OutputPathFs for RealOutputPathFs {
    fn home_dir(&self) -> Option<PathBuf> {
        dirs::home_dir()
    }

    fn absolute(&self, path: &Path) -> io::Result<PathBuf> {
        std::path::absolute(path)
    }

    fn entry_kind(&self, path: &Path) -> io::Result<Option<PathEntryKind>> {
        classify_metadata(std::fs::symlink_metadata(path))
    }

    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        std::fs::canonicalize(path)
    }

    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        std::fs::read_link(path)
    }
}

fn is_path_sep(byte: u8) -> bool {
    matches!(byte, b'\\' | b'/')
}

fn is_directory_like_path(raw: &str, path: &Path) -> bool {
    raw.ends_with('/')
        || raw.ends_with('\\')
        || raw.ends_with("/.")
        || raw.ends_with("\\.")
        || path.file_name().is_none()
}

fn starts_with_unc_sep(bytes: &[u8], windows: bool) -> bool {
    let double_sep = bytes.len() >= 2 && is_path_sep(bytes[0]) && is_path_sep(bytes[1]);
    double_sep && (windows || bytes[0] == b'\\' || bytes[1] == b'\\')
}

fn is_unc_or_nt_namespace(raw: &str, windows: bool) -> bool {
    if starts_with_unc_sep(raw.as_bytes(), windows) {
        return true;
    }
    let lower = raw.replace('/', "\\").to_ascii_lowercase();
    [r"\??\", r"\device\", r"\global??\"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

fn is_drive_relative_path(raw: &str, windows: bool) -> bool {
    let bytes = raw.as_bytes();
    windows
        && bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && !bytes.get(2).is_some_and(|b| is_path_sep(*b))
}

fn has_windows_ads_colon(path: &Path, windows: bool) -> bool {
    windows
        && path.components().any(
            |part| matches!(part, Component::Normal(seg) if seg.to_string_lossy().contains(':')),
        )
}

fn expand_tilde_path(raw: &str, fs: &dyn OutputPathFs) -> Result<PathBuf, ToolError> {
    let Some(after_tilde) = raw.strip_prefix('~') else {
        return Ok(PathBuf::from(raw));
    };
    let rest = if after_tilde.is_empty() {
        ""
    } else if let Some(rest) = after_tilde
        .strip_prefix('/')
        .or_else(|| after_tilde.strip_prefix('\\'))
    {
        rest.trim_start_matches(['/', '\\'])
    } else {
        return Err(ToolError::ExecutionFailed(format!(
            "Write denied: named-user tilde output_path is not supported: {raw}"
        )));
    };
    if rest.is_empty() {
        return Err(ToolError::InvalidParams(format!(
            "output_path must name a file, not a directory: {raw}"
        )));
    }
    let home = fs.home_dir().ok_or_else(|| {
        ToolError::ExecutionFailed(format!(
            "Write denied: cannot resolve home directory for output_path: {raw}"
        ))
    })?;
    Ok(home.join(rest))
}

fn strip_windows_name_aliases(path: &Path) -> Option<PathBuf> {
    let mut changed = false;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(seg) => {
                let text = seg.to_string_lossy();
                let without_stream = text
                    .split_once(':')
                    .filter(|(stem, _)| !stem.is_empty())
                    .map_or(text.as_ref(), |(stem, _)| stem);
                let trimmed = without_stream.trim_end_matches(['.', ' ']);
                let clean = if trimmed.is_empty() {
                    without_stream
                } else {
                    trimmed
                };
                changed |= clean != text.as_ref();
                out.push(clean);
            }
            other => out.push(other.as_os_str()),
        }
    }
    changed.then_some(out)
}

fn simplify_canonical_path(path: PathBuf) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path;
    };
    let Some(rest) = text.strip_prefix(r"\\?\") else {
        return path;
    };
    let bytes = rest.as_bytes();
    let is_drive = bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || bytes[2] == b'\\');
    if is_drive {
        PathBuf::from(rest)
    } else {
        path
    }
}

fn path_to_utf8(path: &Path, raw: &str) -> Result<String, ToolError> {
    path.to_str().map(str::to_owned).ok_or_else(|| {
        ToolError::InvalidParams(format!(
            "Invalid output_path '{raw}': resolved path is not valid UTF-8"
        ))
    })
}

fn check_credential_guard(guard: &CredentialGuard, path: &Path) -> Result<(), ToolError> {
    guard.check_write_access(path, "")?;
    if let Some(stripped) = strip_windows_name_aliases(path) {
        guard.check_write_access(&stripped, "")?;
    }
    Ok(())
}

fn reject_resolved_namespace(path: &Path, raw: &str, windows: bool) -> Result<(), ToolError> {
    if is_unc_or_nt_namespace(&path.to_string_lossy(), windows) {
        return Err(ToolError::ExecutionFailed(format!(
            "Write denied: output_path resolves to a UNC or device namespace: {raw}"
        )));
    }
    Ok(())
}

fn check_raw_path_syntax(raw: &str, windows: bool) -> Result<(), ToolError> {
    if raw.trim().is_empty() || raw.contains('\0') {
        return Err(ToolError::InvalidParams(format!(
            "Invalid output_path '{raw}': path must not be empty or contain NUL bytes"
        )));
    }
    if is_unc_or_nt_namespace(raw, windows) {
        return Err(ToolError::ExecutionFailed(format!(
            "Write denied: output_path must not use a UNC or device namespace: {raw}"
        )));
    }
    let slash_normalized = PathBuf::from(raw.replace('\\', "/"));
    if slash_normalized
        .components()
        .any(|part| part == Component::ParentDir)
    {
        return Err(ToolError::InvalidParams(format!(
            "output_path must not contain '..': {raw}"
        )));
    }
    if is_drive_relative_path(raw, windows) {
        return Err(ToolError::InvalidParams(format!(
            "output_path must not be a drive-relative path: {raw}"
        )));
    }
    Ok(())
}

fn validate_raw_output_path(
    raw: &str,
    fs: &dyn OutputPathFs,
    windows: bool,
) -> Result<PathBuf, ToolError> {
    check_raw_path_syntax(raw, windows)?;
    let expanded = expand_tilde_path(raw, fs)?;
    if is_directory_like_path(raw, &expanded) {
        return Err(ToolError::InvalidParams(format!(
            "output_path must name a file, not a directory: {raw}"
        )));
    }
    let absolute = fs
        .absolute(&expanded)
        .map_err(|e| ToolError::InvalidParams(format!("Invalid output_path '{raw}': {e}")))?;
    let normalized = normalize_path_lexical(&absolute);
    if has_windows_ads_colon(&normalized, windows) {
        return Err(ToolError::ExecutionFailed(format!(
            "Write denied: output_path must not contain an NTFS alternate data stream: {raw}"
        )));
    }
    Ok(normalized)
}

fn check_existing_target(
    guard: &CredentialGuard,
    path: &Path,
    raw: &str,
    fs: &dyn OutputPathFs,
    windows: bool,
) -> Result<(), ToolError> {
    let canonical = fs.canonicalize(path).map_err(|e| {
        ToolError::ExecutionFailed(format!(
            "Write denied: cannot resolve output_path '{raw}': {e}"
        ))
    })?;
    let resolved = simplify_canonical_path(canonical);
    reject_resolved_namespace(&resolved, raw, windows)?;
    check_credential_guard(guard, &resolved)
}

fn resolve_symlink_target_safe(link_path: &Path, fs: &dyn OutputPathFs, windows: bool) -> PathBuf {
    let mut current = link_path.to_path_buf();
    for _ in 0..40 {
        let Ok(target) = fs.read_link(&current) else {
            return current;
        };
        let simplified = simplify_canonical_path(target);
        if is_unc_or_nt_namespace(&simplified.to_string_lossy(), windows) {
            return simplified;
        }
        current = current.parent().unwrap_or(Path::new("")).join(simplified);
    }
    link_path.to_path_buf()
}

fn check_symlink_target(
    guard: &CredentialGuard,
    link_path: &Path,
    raw: &str,
    fs: &dyn OutputPathFs,
    windows: bool,
) -> Result<(), ToolError> {
    let resolved_target = resolve_symlink_target_safe(link_path, fs, windows);
    reject_resolved_namespace(&resolved_target, raw, windows)?;
    let target = normalize_path_lexical(&resolved_target);
    check_credential_guard(guard, &target)?;
    if let Ok(resolved) = resolve_with_canonical_ancestor(&target, raw, fs, windows) {
        check_credential_guard(guard, &resolved)?;
    }
    Ok(())
}

fn resolve_ancestor_dir(
    cursor: &Path,
    kind: PathEntryKind,
    raw: &str,
    fs: &dyn OutputPathFs,
    windows: bool,
) -> Result<PathBuf, ToolError> {
    let canonical = fs.canonicalize(cursor).map_err(|e| {
        ToolError::ExecutionFailed(format!(
            "Write denied: output_path ancestor could not be resolved '{raw}': {e}"
        ))
    })?;
    let resolved = simplify_canonical_path(canonical);
    reject_resolved_namespace(&resolved, raw, windows)?;
    let is_dir = kind == PathEntryKind::Directory
        || fs
            .entry_kind(&resolved)
            .is_ok_and(|k| k == Some(PathEntryKind::Directory));
    if !is_dir {
        return Err(ToolError::InvalidParams(format!(
            "output_path ancestor is not a directory: {raw}"
        )));
    }
    Ok(resolved)
}

fn resolve_with_canonical_ancestor(
    absolute: &Path,
    raw: &str,
    fs: &dyn OutputPathFs,
    windows: bool,
) -> Result<PathBuf, ToolError> {
    let mut cursor = absolute.to_path_buf();
    let mut tail = Vec::new();
    loop {
        let Some(name) = cursor.file_name().map(OsStr::to_os_string) else {
            return Err(ToolError::InvalidParams(format!(
                "Invalid output_path '{raw}': no existing ancestor directory"
            )));
        };
        tail.push(name);
        cursor.pop();
        let Some(kind) = fs.entry_kind(&cursor).map_err(|e| {
            ToolError::ExecutionFailed(format!(
                "Write denied: cannot inspect output_path ancestor '{}': {e}",
                cursor.display()
            ))
        })?
        else {
            continue;
        };
        let mut resolved = resolve_ancestor_dir(&cursor, kind, raw, fs, windows)?;
        for part in tail.into_iter().rev() {
            resolved.push(part);
        }
        return Ok(resolved);
    }
}

/// Refuse an `output_path` that escapes into a protected path, follows a
/// symlinked final component, or would overwrite an existing entry, and return
/// the validated path with its longest existing ancestor canonicalized.
fn check_output_path_with(
    raw: &str,
    fs: &dyn OutputPathFs,
    windows: bool,
) -> Result<String, ToolError> {
    let absolute = validate_raw_output_path(raw, fs, windows)?;
    let guard = CredentialGuard::path_only();
    check_credential_guard(&guard, &absolute)?;
    match fs.entry_kind(&absolute).map_err(|e| {
        ToolError::ExecutionFailed(format!(
            "Write denied: cannot inspect output_path '{raw}': {e}"
        ))
    })? {
        Some(PathEntryKind::Symlink) => {
            check_symlink_target(&guard, &absolute, raw, fs, windows)?;
            return Err(ToolError::ExecutionFailed(format!(
                "Write denied: output_path must not be a symlink: {raw}"
            )));
        }
        Some(PathEntryKind::Directory) => {
            check_existing_target(&guard, &absolute, raw, fs, windows)?;
            return Err(ToolError::InvalidParams(format!(
                "output_path must name a file, not a directory: {raw}"
            )));
        }
        Some(PathEntryKind::Other) => {
            check_existing_target(&guard, &absolute, raw, fs, windows)?;
            return Err(ToolError::ExecutionFailed(format!(
                "Write denied: output_path already exists: {raw}"
            )));
        }
        None => {}
    }
    let resolved = resolve_with_canonical_ancestor(&absolute, raw, fs, windows)?;
    check_credential_guard(&guard, &resolved)?;
    path_to_utf8(&resolved, raw)
}

fn check_output_path(raw: &str) -> Result<String, ToolError> {
    check_output_path_with(raw, &RealOutputPathFs, cfg!(windows))
}

#[async_trait]
impl ToolHandler for TextToSpeechHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let text = params
            .get("text")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'text' parameter".into()))?;

        let voice = params.get("voice").and_then(|v| v.as_str());
        let provider = params.get("provider").and_then(|v| v.as_str());
        let output_path = params
            .get("output_path")
            .and_then(|v| v.as_str())
            .map(check_output_path)
            .transpose()?;
        let speed = params.get("speed").and_then(|v| v.as_f64());

        self.backend
            .synthesize(text, voice, provider, output_path.as_deref(), speed)
            .await
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "text".into(),
            json!({
                "type": "string",
                "description": "Text to convert to speech"
            }),
        );
        props.insert(
            "voice".into(),
            json!({
                "type": "string",
                "description": "Voice to use (provider-specific)"
            }),
        );
        props.insert(
            "provider".into(),
            json!({
                "type": "string",
                "description": "TTS provider to use",
                "enum": ["elevenlabs", "openai", "minimax", "piper"],
                "default": "openai"
            }),
        );
        props.insert(
            "output_path".into(),
            json!({
                "type": "string",
                "description": "Optional output file path. Defaults to a temporary audio file."
            }),
        );
        props.insert(
            "speed".into(),
            json!({
                "type": "number",
                "description": "Optional provider-specific speech speed multiplier."
            }),
        );

        tool_schema(
            "text_to_speech",
            "Convert text to speech audio using ElevenLabs, OpenAI, MiniMax, or local Piper. HTTP providers use direct API calls; Piper uses a local binary (no Python runtime required).",
            JsonSchema::object(props, vec!["text".into()]),
        )
    }
}

#[cfg(test)]
#[path = "tts_tests.rs"]
mod tests;

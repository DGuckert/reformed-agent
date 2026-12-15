//! Workspace-confined `file://` URI and filesystem path validation.

use std::fs;
use std::path::{Component, Path, PathBuf};

use url::Url;

use super::protocol::LspError;

/// Enforces that every LSP document path and `file://` URI stays strictly
/// inside a canonicalized workspace root directory.
#[derive(Debug, Clone)]
pub struct WorkspaceUriPolicy {
    root: PathBuf,
}

pub(super) fn encode_file_uri(path: &Path, is_dir: bool) -> Result<String, LspError> {
    let encoded = if is_dir {
        Url::from_directory_path(path)
    } else {
        Url::from_file_path(path)
    };
    encoded.map(String::from).map_err(|()| {
        LspError::WorkspaceBoundary(format!("cannot encode {} as file URI", path.display()))
    })
}

fn has_uri_scheme(raw: &str) -> bool {
    raw.contains("://")
        || raw.split_once(':').is_some_and(|(scheme, _)| {
            scheme.len() > 1
                && scheme
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        })
}

#[cfg(windows)]
fn is_link_metadata(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}

#[cfg(not(windows))]
fn is_link_metadata(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

impl WorkspaceUriPolicy {
    /// Construct a policy rooted at an existing workspace directory.
    pub fn new(workspace_root: impl AsRef<Path>) -> Result<Self, LspError> {
        let root = fs::canonicalize(workspace_root.as_ref()).map_err(|e| {
            LspError::WorkspaceBoundary(format!(
                "cannot resolve workspace root {}: {e}",
                workspace_root.as_ref().display()
            ))
        })?;
        if !root.is_dir() {
            return Err(LspError::WorkspaceBoundary(format!(
                "workspace root {} is not a directory",
                root.display()
            )));
        }
        Ok(Self { root })
    }

    /// Canonical workspace root path.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Canonical `file://` directory URI for the workspace root.
    pub fn root_uri(&self) -> Result<String, LspError> {
        encode_file_uri(&self.root, true)
    }

    /// Resolve and verify that `path` stays inside the workspace root,
    /// rejecting parent traversal (`..`), NUL bytes, and symlink escapes.
    pub fn confine_path(&self, path: &Path) -> Result<PathBuf, LspError> {
        let raw_str = path.to_string_lossy();
        if raw_str.trim().is_empty() || raw_str.contains('\0') {
            return Err(LspError::WorkspaceBoundary(
                "path must be non-empty without NUL bytes".to_string(),
            ));
        }
        if path.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(LspError::WorkspaceBoundary(format!(
                "parent traversal rejected: {}",
                path.display()
            )));
        }
        let candidate = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.join_relative(path)?
        };
        self.verify_canonical_inside(&candidate)
    }

    fn join_relative(&self, rel: &Path) -> Result<PathBuf, LspError> {
        let stripped = rel.strip_prefix(".").unwrap_or(rel);
        let rel_str = stripped.to_string_lossy();
        hermes_config::join_confined(&self.root, &rel_str).ok_or_else(|| {
            LspError::WorkspaceBoundary(format!(
                "relative path escapes workspace or crosses link: {}",
                rel.display()
            ))
        })
    }

    fn resolve_with_missing_tail(&self, candidate: &Path) -> Option<PathBuf> {
        let mut cursor = candidate;
        let mut tail: Vec<&std::ffi::OsStr> = Vec::new();
        while !cursor.exists() {
            if fs::symlink_metadata(cursor).is_ok_and(|m| is_link_metadata(&m)) {
                return None;
            }
            tail.push(cursor.file_name()?);
            cursor = cursor.parent()?;
        }
        let mut resolved = fs::canonicalize(cursor).ok()?;
        for name in tail.into_iter().rev() {
            resolved.push(name);
        }
        Some(resolved)
    }

    fn verify_canonical_inside(&self, candidate: &Path) -> Result<PathBuf, LspError> {
        let resolved = fs::canonicalize(candidate)
            .ok()
            .or_else(|| self.resolve_with_missing_tail(candidate))
            .ok_or_else(|| {
                LspError::WorkspaceBoundary(format!("cannot confine path {}", candidate.display()))
            })?;
        if resolved == self.root || !resolved.starts_with(&self.root) {
            return Err(LspError::WorkspaceBoundary(format!(
                "resolved path {} lies outside workspace {}",
                resolved.display(),
                self.root.display()
            )));
        }
        Ok(resolved)
    }

    /// Convert a confined path into its normalized `file://` URI.
    pub fn path_to_uri(&self, path: &Path) -> Result<String, LspError> {
        let confined = self.confine_path(path)?;
        encode_file_uri(&confined, false)
    }

    /// Validate a `file://` URI and return its workspace-confined canonical path.
    pub fn uri_to_path(&self, uri: &str) -> Result<PathBuf, LspError> {
        let trimmed = uri.trim();
        let parsed = Url::parse(trimmed).map_err(|e| {
            LspError::WorkspaceBoundary(format!("invalid file URI {trimmed:?}: {e}"))
        })?;
        if parsed.scheme() != "file" {
            return Err(LspError::WorkspaceBoundary(format!(
                "non-file URI scheme rejected: {}",
                parsed.scheme()
            )));
        }
        if parsed.query().is_some() || parsed.fragment().is_some() {
            return Err(LspError::WorkspaceBoundary(
                "file URI must not include query or fragment".to_string(),
            ));
        }
        let raw_path = parsed
            .to_file_path()
            .ok()
            .filter(|_| matches!(parsed.host_str(), None | Some("") | Some("localhost")))
            .ok_or_else(|| {
                LspError::WorkspaceBoundary(format!(
                    "disallowed or undecodable file URI {trimmed:?}"
                ))
            })?;
        self.confine_path(&raw_path)
    }

    /// Resolve either a workspace path or a `file://` URI into `(confined_path, canonical_uri)`.
    pub fn resolve_target(&self, path_or_uri: &str) -> Result<(PathBuf, String), LspError> {
        let trimmed = path_or_uri.trim();
        let path = if has_uri_scheme(trimmed) {
            self.uri_to_path(trimmed)?
        } else {
            self.confine_path(Path::new(trimmed))?
        };
        let uri = encode_file_uri(&path, false)?;
        Ok((path, uri))
    }
}

/// Map a file extension to an LSP `languageId`.
pub fn language_id_for_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" => "rust",
        "py" => "python",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "typescriptreact",
        "js" | "mjs" | "cjs" => "javascript",
        "jsx" => "javascriptreact",
        "go" => "go",
        "c" | "h" => "c",
        "cpp" | "cc" | "cxx" | "hpp" => "cpp",
        "java" => "java",
        "json" => "json",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "md" => "markdown",
        _ => "plaintext",
    }
}

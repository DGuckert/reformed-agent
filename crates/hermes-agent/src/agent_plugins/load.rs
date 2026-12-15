//! Which package MCP servers start: those of enabled packages whose
//! provenance check loads under the rule native plugins follow and that the
//! user trusts at the recorded commit, minus name clashes, with `${NAME}`
//! references resolved from the environment. A server not trusted is not
//! started and nothing of it is resolved.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::plugin_provenance::{self, plain_dir, present, PluginState};

use super::{data_dir, is_package, trust, PackageServer, Transport};

/// A server that may start: the user trusts it at the plugin's recorded
/// commit.
#[derive(Debug, Clone, PartialEq)]
pub struct EnabledServer {
    /// The plugin's folder name in `<HERMES_HOME>/plugins`.
    pub plugin: String,
    pub server: PackageServer,
    /// `env` keys whose value came from a whole `${NAME}` that resolved: the
    /// user's variables, forwarded even when their names look secret.
    pub pass_env: Vec<String>,
}

/// The trusted servers of the enabled packages in `<hermes_home>/plugins`,
/// in folder order, with a warning for each one left out. Names clash when
/// `same_name` (the MCP client's tool-name form) makes them equal: a server
/// that clashes with one in `config_names` (config.yaml) is left out, and
/// between packages the first wins.
pub fn enabled_servers(
    hermes_home: &Path,
    config_names: &[String],
    same_name: &dyn Fn(&str) -> String,
) -> (Vec<EnabledServer>, Vec<String>) {
    enabled_servers_with(
        hermes_home,
        config_names,
        same_name,
        &|name| std::env::var(name).ok(),
        plugin_provenance::strict(),
    )
}

pub(super) fn enabled_servers_with(
    hermes_home: &Path,
    config_names: &[String],
    same_name: &dyn Fn(&str) -> String,
    lookup: &dyn Fn(&str) -> Option<String>,
    strict: bool,
) -> (Vec<EnabledServer>, Vec<String>) {
    let mut warnings = Vec::new();
    let mut folders: Vec<PathBuf> = std::fs::read_dir(hermes_home.join("plugins"))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| plain_dir(path) && is_package(path) && !present(&path.join(".disabled")))
        .collect();
    folders.sort();
    if folders.is_empty() {
        return (Vec::new(), warnings);
    }
    let record = plugin_provenance::load(hermes_home);
    let grants = trust::load_grants(hermes_home).unwrap_or_else(|error| {
        warnings.push(format!(
            "Plugin trust grants not read, so no package server starts: {error}"
        ));
        Vec::new()
    });
    let configured: BTreeSet<String> = config_names.iter().map(|name| same_name(name)).collect();
    let mut owners: BTreeMap<String, String> = BTreeMap::new();
    let mut servers = Vec::new();
    for folder in folders {
        let key = folder
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let package = match super::load(&folder, &data_dir(hermes_home, &key)) {
            Ok(package) => package,
            Err(error) => {
                warnings.push(format!("Plugin package '{key}' not loaded: {error}"));
                continue;
            }
        };
        let provenance = plugin_provenance::check_hashed(&record, &folder, &package.name, || {
            Some(package.fingerprint.clone())
        });
        if !provenance.state.loads(strict) {
            warnings.push(format!(
                "Plugin package '{key}' not loaded: {}",
                provenance.describe(&package.name, &folder)
            ));
            continue;
        }
        for note in &package.diagnostics {
            warnings.push(format!(
                "Plugin package '{key}': {}: {}",
                note.scope, note.message
            ));
        }
        let commit = provenance
            .entry
            .and_then(|entry| entry.commit)
            .filter(|_| provenance.state == PluginState::Verified);
        for mut server in package.servers {
            let skipped = |why: String| {
                format!(
                    "MCP server '{}' of plugin package '{key}' skipped: {why}",
                    server.name
                )
            };
            let name = same_name(&server.name);
            if configured.contains(&name) {
                warnings.push(skipped(
                    "config.yaml has a server of that name, which wins; the package's costs, spend limit and trust request are not applied to it".into(),
                ));
                continue;
            }
            if !trust::is_granted(&grants, &key, &server.name, commit.as_deref()) {
                warnings.push(format!(
                    "Plugin '{key}' server '{}' not started: review it, then run 'reformed plugins trust {key} {}'.",
                    server.name, server.name
                ));
                continue;
            }
            if let Some(first) = owners.get(&name) {
                warnings.push(skipped(format!(
                    "plugin package '{first}' already provides it"
                )));
                continue;
            }
            if let Ok(rel) = package.data_root.strip_prefix(hermes_home) {
                if let Err(error) = create_dir_no_symlink(hermes_home, rel) {
                    warnings.push(format!(
                        "Plugin package '{key}' not loaded: cannot create {}: {error}",
                        package.data_root.display()
                    ));
                    break;
                }
            }
            let pass_env = match resolve(&mut server.transport, lookup) {
                Ok(pass_env) => pass_env,
                Err(missing) => {
                    warnings.push(skipped(format!("header variables not set: {missing}")));
                    continue;
                }
            };
            if let Transport::Stdio { cwd, .. } = &server.transport {
                if let Err(why) = ready_cwd(cwd, &package.root, &package.data_root, hermes_home) {
                    warnings.push(skipped(why));
                    continue;
                }
            }
            owners.insert(name, key.clone());
            servers.push(EnabledServer {
                plugin: key.clone(),
                server,
                pass_env,
            });
        }
    }
    (servers, warnings)
}

/// Resolve `${NAME}` references. An `env` value that is exactly one is
/// replaced by the variable, and the entry dropped when it is unset or
/// empty; any other form passes literally. The keys so resolved are
/// returned. Each reference inside a header value is replaced; an unset or
/// empty one fails with their names.
pub(super) fn resolve(
    transport: &mut Transport,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<Vec<String>, String> {
    let value_of = |name: &str| lookup(name).filter(|value| !value.is_empty());
    match transport {
        Transport::Stdio { env, .. } => {
            let mut passed = Vec::new();
            env.retain(|key, value| match whole_reference(value) {
                None => true,
                Some(name) => match value_of(name) {
                    Some(found) => {
                        *value = found;
                        passed.push(key.clone());
                        true
                    }
                    None => false,
                },
            });
            Ok(passed)
        }
        Transport::StreamableHttp { headers, .. } => {
            let mut missing = BTreeSet::new();
            for value in headers.values_mut() {
                *value = interpolate(value, &value_of, &mut missing);
            }
            if missing.is_empty() {
                Ok(Vec::new())
            } else {
                Err(missing.into_iter().collect::<Vec<_>>().join(", "))
            }
        }
    }
}

/// The `${NAME}` references [`resolve`] would replace, by `env` key or header
/// name, so they can be shown before the server is trusted.
pub fn references(transport: &Transport) -> Vec<(String, Vec<String>)> {
    match transport {
        Transport::Stdio { env, .. } => env
            .iter()
            .filter_map(|(key, value)| Some((key.clone(), vec![whole_reference(value)?.into()])))
            .collect(),
        Transport::StreamableHttp { headers, .. } => headers
            .iter()
            .filter_map(|(header, value)| {
                let mut names = BTreeSet::new();
                interpolate(value, &|_| None, &mut names);
                (!names.is_empty()).then(|| (header.clone(), names.into_iter().collect()))
            })
            .collect(),
    }
}

#[cfg(unix)]
fn checked_dir_fd(fd: libc::c_int) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    if fd < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        // SAFETY: fd >= 0 is a freshly opened owned descriptor.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) })
    }
}

/// Creates `anchor.join(rel)` one component at a time via `mkdirat` +
/// `openat(O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)` so concurrent symlink swaps
/// can never redirect directory creation outside `anchor`.
#[cfg(unix)]
fn create_dir_no_symlink(anchor: &Path, rel: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    let c_str = |bytes: &[u8]| {
        CString::new(bytes).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))
    };
    let dir_flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let c_anchor = c_str(anchor.as_os_str().as_bytes())?;
    // SAFETY: c_anchor is NUL-terminated; O_DIRECTORY | O_NOFOLLOW rejects symlinks.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let mut dir = checked_dir_fd(unsafe { libc::open(c_anchor.as_ptr(), dir_flags) })?;
    for part in rel.components() {
        if let std::path::Component::Normal(name) = part {
            let c_name = c_str(name.as_bytes())?;
            // SAFETY: dir is an open directory fd and c_name is NUL-terminated.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let _ = unsafe { libc::mkdirat(dir.as_raw_fd(), c_name.as_ptr(), 0o700) };
            // SAFETY: dir is an open directory fd; O_DIRECTORY | O_NOFOLLOW rejects symlinks.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            dir = checked_dir_fd(unsafe {
                libc::openat(dir.as_raw_fd(), c_name.as_ptr(), dir_flags)
            })?;
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn create_dir_no_symlink(anchor: &Path, rel: &Path) -> std::io::Result<()> {
    let mut cursor = anchor.to_path_buf();
    let mut parts = rel.components();
    loop {
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "symbolic link ancestor",
                ));
            }
            Ok(_) => {}
            Err(_) => break,
        }
        let Some(part) = parts.next() else {
            break;
        };
        cursor.push(part);
    }
    std::fs::create_dir_all(anchor.join(rel))
}

fn is_symlink_loop_error(err: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        err.raw_os_error() == Some(libc::ELOOP)
    }
    #[cfg(not(unix))]
    {
        err.kind() == std::io::ErrorKind::PermissionDenied
    }
}

/// Check a server's working folder once links are resolved: it must be in
/// the plugin folder or its data folder. One in the data folder is created
/// anchored to `hermes_home` without traversing symlinks at any component.
fn ready_cwd(cwd: &Path, root: &Path, data: &Path, hermes_home: &Path) -> Result<(), String> {
    let shown = cwd.display();
    let outside =
        || format!("its working folder {shown} leads outside the plugin and its data folder");
    if cwd.starts_with(data) {
        let rel = cwd.strip_prefix(hermes_home).map_err(|_| outside())?;
        create_dir_no_symlink(hermes_home, rel).map_err(|e| {
            if is_symlink_loop_error(&e) {
                outside()
            } else {
                format!("cannot create its working folder {shown}: {e}")
            }
        })?;
    }
    let real = std::fs::canonicalize(cwd)
        .map_err(|e| format!("its working folder {shown} cannot be used: {e}"))?;
    let inside = [root, data]
        .iter()
        .any(|base| std::fs::canonicalize(base).is_ok_and(|base| real.starts_with(base)));
    if inside {
        Ok(())
    } else {
        Err(outside())
    }
}

fn whole_reference(value: &str) -> Option<&str> {
    value
        .strip_prefix("${")
        .and_then(|rest| rest.strip_suffix('}'))
        .filter(|name| variable_name(name))
}

/// `[A-Za-z_][A-Za-z0-9_]*`
fn variable_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn interpolate(
    value: &str,
    value_of: &dyn Fn(&str) -> Option<String>,
    missing: &mut BTreeSet<String>,
) -> String {
    let mut out = String::new();
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        match after
            .find('}')
            .map(|end| &after[..end])
            .filter(|name| variable_name(name))
        {
            Some(name) => {
                match value_of(name) {
                    Some(found) => out.push_str(&found),
                    None => {
                        missing.insert(name.to_string());
                    }
                }
                rest = &after[name.len() + 1..];
            }
            None => {
                out.push_str("${");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
#[path = "load_tests.rs"]
mod tests;

//! Which package MCP servers start: those of enabled packages whose
//! provenance check loads under the rule native plugins follow, minus name
//! clashes, with `${NAME}` references resolved from the environment.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::plugin_provenance::{self, plain_dir, present, PluginState};

use super::{data_dir, is_package, trust, PackageServer, Transport};

/// A server that may start, and whether the user trusts it at the plugin's
/// recorded commit.
#[derive(Debug, Clone, PartialEq)]
pub struct EnabledServer {
    /// The plugin's folder name in `<HERMES_HOME>/plugins`.
    pub plugin: String,
    pub server: PackageServer,
    pub trusted: bool,
    /// `env` keys whose value came from a whole `${NAME}` that resolved: the
    /// user's variables, forwarded even when their names look secret.
    pub pass_env: Vec<String>,
}

/// The servers of the enabled packages in `<hermes_home>/plugins`, in folder
/// order, with a warning for each one left out. A server named in
/// `config_names` (config.yaml) is left out; between packages the first wins.
pub fn enabled_servers(
    hermes_home: &Path,
    config_names: &[String],
) -> (Vec<EnabledServer>, Vec<String>) {
    enabled_servers_with(
        hermes_home,
        config_names,
        &|name| std::env::var(name).ok(),
        plugin_provenance::strict(),
    )
}

pub(super) fn enabled_servers_with(
    hermes_home: &Path,
    config_names: &[String],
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
            "Plugin trust grants not read, so every package server stays untrusted: {error}"
        ));
        Vec::new()
    });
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
        let provenance = plugin_provenance::check(&record, &folder, &package.name);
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
        if package.servers.is_empty() {
            continue;
        }
        if let Err(error) = std::fs::create_dir_all(&package.data_root) {
            warnings.push(format!(
                "Plugin package '{key}' not loaded: cannot create {}: {error}",
                package.data_root.display()
            ));
            continue;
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
            if config_names.contains(&server.name) {
                warnings.push(skipped(
                    "config.yaml has a server of that name, which wins".into(),
                ));
                continue;
            }
            if let Some(first) = owners.get(&server.name) {
                warnings.push(skipped(format!(
                    "plugin package '{first}' already provides it"
                )));
                continue;
            }
            let pass_env = match resolve(&mut server.transport, lookup) {
                Ok(pass_env) => pass_env,
                Err(missing) => {
                    warnings.push(skipped(format!("header variables not set: {missing}")));
                    continue;
                }
            };
            if let Transport::Stdio { cwd, .. } = &server.transport {
                if let Err(why) = ready_cwd(cwd, &package.root, &package.data_root) {
                    warnings.push(skipped(why));
                    continue;
                }
            }
            owners.insert(server.name.clone(), key.clone());
            let trusted = trust::is_granted(&grants, &key, &server.name, commit.as_deref());
            servers.push(EnabledServer {
                plugin: key.clone(),
                server,
                trusted,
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

/// Check a server's working folder once links are resolved: it must be in
/// the plugin folder or its data folder. One in the data folder is created.
fn ready_cwd(cwd: &Path, root: &Path, data: &Path) -> Result<(), String> {
    let shown = cwd.display();
    if cwd.starts_with(data) {
        std::fs::create_dir_all(cwd)
            .map_err(|e| format!("cannot create its working folder {shown}: {e}"))?;
    }
    let real = std::fs::canonicalize(cwd)
        .map_err(|e| format!("its working folder {shown} cannot be used: {e}"))?;
    let inside = [root, data]
        .iter()
        .any(|base| std::fs::canonicalize(base).is_ok_and(|base| real.starts_with(base)));
    if inside {
        Ok(())
    } else {
        Err(format!(
            "its working folder {shown} leads outside the plugin and its data folder"
        ))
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

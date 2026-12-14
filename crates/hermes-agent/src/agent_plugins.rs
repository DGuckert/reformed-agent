//! Agent Plugins v1 portable packages: a plugin folder holding `plugin.json`,
//! an optional root `mcp.json` and optional `skills/`. Follows upstream's
//! `hermes_cli/agent_plugins.py` (MIT): the same manifest, `mcp.json` and
//! server-entry rules, the Hermes extension at
//! `extensions."com.nousresearch.hermes".servers.<name>` and the
//! `PLUGIN_ROOT`/`PLUGIN_DATA` placeholders. Nothing here runs package code:
//! [`load()`] validates and describes, [`load::enabled_servers`] picks what
//! may start and [`trust`] keeps the user's grants. A package is checked
//! against its record when a session starts; an edit after that takes effect
//! only in a new session and is not checked until then.
//!
//! A bad server entry is skipped at its own boundary with a diagnostic; a
//! fault that makes the whole package unsafe to read fails it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use serde_json::{Map, Value};

use crate::plugin_provenance::{fingerprint, plain_dir, plain_file, present, LITTER};

pub mod load;
mod policy;
pub mod trust;

pub use policy::{ServerPolicy, ToolCost};

/// `$schema` of a v1 `plugin.json`.
pub const PLUGIN_SCHEMA_V1: &str = "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json";
/// `$schema` of a v1 `mcp.json`.
pub const MCP_SCHEMA_V1: &str = "https://agent-plugins.org/schemas/1.0.0/mcp.schema.json";
/// Largest `plugin.json` or `mcp.json` read.
pub const MAX_JSON_BYTES: usize = 1 << 20;

const PLUGIN_FIELDS: [&str; 10] = [
    "$schema",
    "name",
    "version",
    "description",
    "author",
    "homepage",
    "repository",
    "license",
    "keywords",
    "extensions",
];
const STDIO_FIELDS: [&str; 5] = ["type", "command", "args", "env", "cwd"];
const REMOTE_FIELDS: [&str; 3] = ["type", "url", "headers"];

/// A problem confined to one part of a package, which still loads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub scope: String,
    pub message: String,
}

/// How a server is reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transport {
    /// One executable and its arguments, never through a shell.
    Stdio {
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
        /// Working folder, inside the plugin or its data folder; the plugin
        /// folder unless `cwd` names another.
        cwd: PathBuf,
    },
    StreamableHttp {
        url: String,
        headers: BTreeMap<String, String>,
    },
}

impl Transport {
    pub fn label(&self) -> &'static str {
        match self {
            Transport::Stdio { .. } => "stdio",
            Transport::StreamableHttp { .. } => "streamable-http",
        }
    }

    /// The command line or URL, as shown before the user enables or trusts it.
    pub fn target(&self) -> String {
        match self {
            Transport::Stdio { command, args, .. } => std::iter::once(command)
                .chain(args)
                .map(|arg| quoted(arg.as_str()))
                .collect::<Vec<_>>()
                .join(" "),
            Transport::StreamableHttp { url, .. } => url.clone(),
        }
    }
}

/// `arg` in double quotes, with each `"` escaped, when it is empty or holds
/// whitespace or a quote, so the boundaries between arguments stay visible.
fn quoted(arg: &str) -> String {
    if arg.is_empty() || arg.contains(|c: char| c.is_whitespace() || c == '"' || c == '\'') {
        format!("\"{}\"", arg.replace('"', "\\\""))
    } else {
        arg.to_string()
    }
}

/// One valid MCP server of a package.
#[derive(Debug, Clone, PartialEq)]
pub struct PackageServer {
    pub name: String,
    pub transport: Transport,
    pub policy: ServerPolicy,
    /// Why the command may download code each time it starts, if it may.
    pub fetches_code_at_run_time: Option<String>,
}

/// A validated package.
#[derive(Debug, Clone, PartialEq)]
pub struct Package {
    pub name: String,
    pub version: String,
    pub description: String,
    pub root: PathBuf,
    pub data_root: PathBuf,
    pub servers: Vec<PackageServer>,
    pub skill_count: usize,
    pub diagnostics: Vec<Diagnostic>,
    /// The folder's fingerprint, taken before any of its files was read.
    pub fingerprint: String,
}

/// Whether `folder` holds a portable package: a `plugin.json` is there.
pub fn is_package(folder: &Path) -> bool {
    present(&folder.join("plugin.json"))
}

/// `<hermes_home>/plugin-data/agent-plugin-<slug>-<hash>` for the package in
/// the plugins folder `key`: readable, and distinct for keys whose slugs match.
pub fn data_dir(hermes_home: &Path, key: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    let slug: String = key
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches(|c| c == '-' || c == '_');
    let slug = if slug.is_empty() { "plugin" } else { slug };
    let digest = hex::encode(Sha256::digest(key.as_bytes()));
    hermes_home
        .join("plugin-data")
        .join(format!("agent-plugin-{slug}-{}", &digest[..8]))
}

/// Validate the package in `root` and describe its servers. `data_root` is
/// what `PLUGIN_DATA` names; nothing is created. The error says why the
/// whole package is refused.
pub fn load(root: &Path, data_root: &Path) -> Result<Package, String> {
    if !plain_dir(root) {
        return Err("the plugin folder must be a folder, not a link".into());
    }
    // Taken first, so the files validated below are the ones the provenance
    // check compares. Refuses a link or junction anywhere in the folder.
    let fingerprint =
        fingerprint(root).map_err(|e| format!("the plugin folder cannot be read safely: {e}"))?;
    let root = std::path::absolute(root).map_err(|e| e.to_string())?;
    let mut diagnostics = Vec::new();
    let manifest = read_json(&root.join("plugin.json"), "plugin.json")?;
    let (name, version, description, hermes) = validate_manifest(manifest, &mut diagnostics)?;
    let raw_servers = read_mcp(&root, &mut diagnostics);
    let mut policies = policy::server_policies(&hermes, &raw_servers, &mut diagnostics)?;
    let mut servers = Vec::new();
    for (server, entry) in &raw_servers {
        match translate(server, entry, &root, data_root) {
            Ok(transport) => {
                let fetches_code_at_run_time = match &transport {
                    Transport::Stdio { command, args, .. } => run_time_fetch(command, args),
                    Transport::StreamableHttp { .. } => None,
                };
                servers.push(PackageServer {
                    // Trimmed, as config.yaml server names are.
                    name: server.trim().to_string(),
                    transport,
                    policy: policies.remove(server).unwrap_or_default(),
                    fetches_code_at_run_time,
                });
            }
            Err(message) => diagnostics.push(Diagnostic {
                scope: format!("mcp:{server}"),
                message,
            }),
        }
    }
    let skill_count = count_skills(&root, &mut diagnostics);
    Ok(Package {
        name,
        version,
        description,
        root,
        data_root: data_root.to_path_buf(),
        servers,
        skill_count,
        diagnostics,
        fingerprint,
    })
}

fn read_json(path: &Path, label: &str) -> Result<Map<String, Value>, String> {
    if !plain_file(path) {
        return Err(format!(
            "{label} must be a regular file in the plugin folder"
        ));
    }
    let size = std::fs::metadata(path).map_or(0, |meta| meta.len());
    if size > MAX_JSON_BYTES as u64 {
        return Err(format!("{label} is larger than {MAX_JSON_BYTES} bytes"));
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("{label} is not valid readable JSON: {e}"))?;
    match serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err(format!("{label} must contain a JSON object")),
        Err(e) => Err(format!("{label} is not valid readable JSON: {e}")),
    }
}

type Manifest = (String, String, String, Map<String, Value>);

fn validate_manifest(
    mut manifest: Map<String, Value>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Result<Manifest, String> {
    let unknown: BTreeSet<String> = manifest
        .keys()
        .filter(|key| !PLUGIN_FIELDS.contains(&key.as_str()))
        .cloned()
        .collect();
    for field in unknown {
        manifest.remove(&field);
        diagnostics.push(manifest_note(format!(
            "ignored unknown top-level field: {field}"
        )));
    }
    if manifest.get("$schema").and_then(Value::as_str) != Some(PLUGIN_SCHEMA_V1) {
        return Err("plugin.json declares an unsupported or missing Agent Plugins schema".into());
    }
    let name = manifest
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| valid_plugin_name(name))
        .ok_or("plugin.json name does not satisfy v1 constraints")?
        .to_string();
    for field in [
        "version",
        "description",
        "homepage",
        "repository",
        "license",
    ] {
        if manifest.get(field).is_some_and(|value| !value.is_string()) {
            return Err(format!("plugin.json {field} must be a string"));
        }
    }
    let text = |field: &str| {
        manifest
            .get(field)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let (version, description) = (text("version"), text("description"));
    if manifest
        .get("keywords")
        .is_some_and(|keywords| !keywords.as_array().is_some_and(|k| all_strings(k)))
    {
        return Err("plugin.json keywords must be an array of strings".into());
    }
    if let Some(author) = manifest.get("author") {
        let author = author
            .as_object()
            .ok_or("plugin.json author must be an object")?;
        let known = author.iter().all(|(key, value)| {
            ["name", "email", "url"].contains(&key.as_str()) && value.is_string()
        });
        if !known {
            return Err(
                "plugin.json author may contain only string name, email, and url fields".into(),
            );
        }
    }
    let extensions = match manifest.get("extensions") {
        None => Map::new(),
        Some(Value::Object(extensions)) => extensions.clone(),
        Some(_) => {
            diagnostics.push(manifest_note("ignored non-object extensions field".into()));
            Map::new()
        }
    };
    if extensions.values().any(|value| !value.is_object()) {
        return Err("plugin.json extension namespace values must be objects".into());
    }
    let hermes = extensions
        .get(policy::HERMES_EXTENSION)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    Ok((name, version, description, hermes))
}

fn manifest_note(message: String) -> Diagnostic {
    Diagnostic {
        scope: "manifest".into(),
        message,
    }
}

/// 1 to 64 of `a-z`, `0-9`, `.` and `-`, starting and ending with a letter or
/// digit, with no `--` or `..`.
fn valid_plugin_name(name: &str) -> bool {
    let edge = |c: Option<char>| c.is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    (1..=64).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-')
        && edge(name.chars().next())
        && edge(name.chars().last())
        && !name.contains("--")
        && !name.contains("..")
}

fn all_strings(values: &[Value]) -> bool {
    values.iter().all(Value::is_string)
}

/// The server entries of root `mcp.json`, or none with one diagnostic when
/// the file itself is unusable.
fn read_mcp(root: &Path, diagnostics: &mut Vec<Diagnostic>) -> Map<String, Value> {
    let path = root.join("mcp.json");
    if !present(&path) {
        return Map::new();
    }
    let servers = read_json(&path, "mcp.json").and_then(|mut config| {
        let mut keys: Vec<&str> = config.keys().map(String::as_str).collect();
        keys.sort_unstable();
        if keys != ["$schema", "mcpServers"] {
            return Err("mcp.json has an invalid top-level shape".to_string());
        }
        if config.get("$schema").and_then(Value::as_str) != Some(MCP_SCHEMA_V1) {
            return Err("mcp.json declares an unsupported schema".into());
        }
        match config.remove("mcpServers") {
            Some(Value::Object(servers)) => Ok(servers),
            _ => Err("mcpServers must be an object".into()),
        }
    });
    servers.unwrap_or_else(|message| {
        diagnostics.push(Diagnostic {
            scope: "mcp".into(),
            message,
        });
        Map::new()
    })
}

fn translate(name: &str, entry: &Value, root: &Path, data: &Path) -> Result<Transport, String> {
    let entry = entry
        .as_object()
        .filter(|_| !name.trim().is_empty())
        .ok_or("invalid server entry")?;
    match entry.get("type").and_then(Value::as_str) {
        Some("stdio") => translate_stdio(entry, root, data),
        Some("streamable-http") => translate_remote(entry),
        Some("sse") => {
            let url = entry.get("url").and_then(Value::as_str);
            let valid = only(entry, &REMOTE_FIELDS, "remote").is_ok()
                && url.is_some_and(|url| !url.is_empty())
                && headers_of(entry).is_some();
            if valid {
                Err("portable sse transport is not supported".into())
            } else {
                Err("invalid remote entry".into())
            }
        }
        _ => Err("unknown MCP server type".into()),
    }
}

fn only(entry: &Map<String, Value>, fields: &[&str], what: &str) -> Result<(), String> {
    if entry.keys().all(|key| fields.contains(&key.as_str())) {
        Ok(())
    } else {
        Err(format!("unknown {what} field"))
    }
}

fn translate_stdio(
    entry: &Map<String, Value>,
    root: &Path,
    data: &Path,
) -> Result<Transport, String> {
    only(entry, &STDIO_FIELDS, "stdio")?;
    let command = entry
        .get("command")
        .and_then(Value::as_str)
        .filter(|command| !command.is_empty() && !command.contains('\0'))
        .ok_or("command must be a non-empty executable token")?;
    let command = if let Some(relative) = command.strip_prefix("./") {
        fingerprinted(scoped(root, relative)?, root)?
            .to_string_lossy()
            .into_owned()
    } else if command.chars().any(char::is_whitespace) {
        return Err("command must contain one executable token".into());
    } else if command.contains(['/', '\\']) || command == "." || command == ".." {
        return Err("command must be a bare executable or begin with ./".into());
    } else {
        command.to_string()
    };
    let args = match entry.get("args") {
        None => Vec::new(),
        Some(Value::Array(args)) if all_strings(args) => args
            .iter()
            .filter_map(Value::as_str)
            .map(|arg| expand(arg, root, data))
            .collect(),
        Some(_) => return Err("args must be an array of strings".into()),
    };
    let env = string_map(entry.get("env")).ok_or("env must map string keys to string values")?;
    let reserved = |key: &String| {
        let key = if cfg!(windows) {
            key.to_ascii_uppercase()
        } else {
            key.clone()
        };
        key == "PLUGIN_ROOT" || key == "PLUGIN_DATA"
    };
    if env.keys().any(reserved) {
        return Err("PLUGIN_ROOT and PLUGIN_DATA are reserved".into());
    }
    let cwd = match entry.get("cwd") {
        None => root.to_path_buf(),
        Some(Value::String(cwd)) => scoped_cwd(cwd, root, data)?,
        Some(_) => return Err("cwd must be a string".into()),
    };
    let mut env: BTreeMap<String, String> = env
        .into_iter()
        .map(|(key, value)| (key, expand(&value, root, data)))
        .collect();
    env.insert("PLUGIN_ROOT".into(), root.to_string_lossy().into_owned());
    env.insert("PLUGIN_DATA".into(), data.to_string_lossy().into_owned());
    Ok(Transport::Stdio {
        command,
        args,
        env,
        cwd,
    })
}

/// A `cwd` of `./<path>`, `${PLUGIN_ROOT}[/<path>]` or
/// `${PLUGIN_DATA}[/<path>]`, kept inside that folder by name; the loader
/// checks it again once links are resolved.
fn scoped_cwd(value: &str, root: &Path, data: &Path) -> Result<PathBuf, String> {
    let after = |placeholder: &str| {
        value.strip_prefix(placeholder).and_then(|rest| match rest {
            "" => Some(""),
            _ => rest.strip_prefix('/'),
        })
    };
    let (base, rest) = if let Some(rest) = value.strip_prefix("./") {
        (root, rest)
    } else if let Some(rest) = after("${PLUGIN_ROOT}") {
        (root, rest)
    } else if let Some(rest) = after("${PLUGIN_DATA}") {
        (data, rest)
    } else {
        return Err("cwd must start with ./, ${PLUGIN_ROOT} or ${PLUGIN_DATA}".into());
    };
    let path = scoped(base, rest)?;
    if base == root {
        fingerprinted(path, root)
    } else {
        Ok(path)
    }
}

fn string_map(value: Option<&Value>) -> Option<BTreeMap<String, String>> {
    match value {
        None => Some(BTreeMap::new()),
        Some(Value::Object(map)) => map
            .iter()
            .map(|(key, value)| Some((key.clone(), value.as_str()?.to_string())))
            .collect(),
        Some(_) => None,
    }
}

/// `${PLUGIN_ROOT}` and `${PLUGIN_DATA}` replaced wherever they appear.
fn expand(value: &str, root: &Path, data: &Path) -> String {
    value
        .replace("${PLUGIN_ROOT}", &root.to_string_lossy())
        .replace("${PLUGIN_DATA}", &data.to_string_lossy())
}

/// `relative` under `root`, refused when it would leave it.
fn scoped(root: &Path, relative: &str) -> Result<PathBuf, String> {
    let escapes = || "path escapes its resolved root".to_string();
    let mut path = root.to_path_buf();
    let mut depth = 0usize;
    for part in Path::new(relative).components() {
        match part {
            // A part with a drive (`C:x`) would replace the path on Windows.
            Component::Normal(part) if !part.to_string_lossy().contains(':') => {
                path.push(part);
                depth += 1;
            }
            Component::CurDir => {}
            Component::ParentDir if depth > 0 => {
                path.pop();
                depth -= 1;
            }
            _ => return Err(escapes()),
        }
    }
    path.starts_with(root).then_some(path).ok_or_else(escapes)
}

/// `path`, inside `root`, unless the plugin's fingerprint leaves out what it
/// names: git's own files (`.git`, in any letter case), the `.disabled`
/// marker or the litter the fingerprint skips.
fn fingerprinted(path: PathBuf, root: &Path) -> Result<PathBuf, String> {
    let parts: Vec<String> = path
        .strip_prefix(root)
        .unwrap_or(&path)
        .iter()
        .map(|part| part.to_string_lossy().to_lowercase())
        .collect();
    let skipped = parts
        .first()
        .is_some_and(|first| first == ".git" || (first == ".disabled" && parts.len() == 1))
        || parts.last().is_some_and(|last| {
            LITTER
                .iter()
                .any(|litter| litter.eq_ignore_ascii_case(last))
        });
    if skipped {
        Err("path names a file the plugin's fingerprint does not cover".into())
    } else {
        Ok(path)
    }
}

fn translate_remote(entry: &Map<String, Value>) -> Result<Transport, String> {
    only(entry, &REMOTE_FIELDS, "remote")?;
    let url = validate_url(entry.get("url"))?;
    let headers = headers_of(entry).ok_or("invalid headers")?;
    Ok(Transport::StreamableHttp { url, headers })
}

fn headers_of(entry: &Map<String, Value>) -> Option<BTreeMap<String, String>> {
    match entry.get("headers") {
        None | Some(Value::Null) => Some(BTreeMap::new()),
        Some(headers) => valid_headers(headers),
    }
}

/// Absolute http(s), no user information or fragment; plain http only for
/// `localhost` or a loopback address.
fn validate_url(value: Option<&Value>) -> Result<String, String> {
    let text = value
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .ok_or("url must be a non-empty string")?;
    let url = url::Url::parse(text).map_err(|e| format!("url is not parseable: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("url scheme must be http or https".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("url must not contain user information".into());
    }
    if url.fragment().is_some() {
        return Err("url must not contain a fragment".into());
    }
    let loopback = match url.host() {
        Some(url::Host::Domain(host)) => host == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    if url.scheme() == "http" && !loopback {
        return Err("non-loopback url must use https".into());
    }
    Ok(text.to_string())
}

/// Header names are HTTP tokens, distinct ignoring case; values are strings
/// without line breaks.
fn valid_headers(headers: &Value) -> Option<BTreeMap<String, String>> {
    let headers = string_map(Some(headers))?;
    let token = |name: &String| {
        !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c))
    };
    let distinct: BTreeSet<String> = headers.keys().map(|k| k.to_ascii_lowercase()).collect();
    let valid = headers.keys().all(token)
        && distinct.len() == headers.len()
        && headers.values().all(|v| !v.contains(['\r', '\n']));
    valid.then_some(headers)
}

/// Why `command` may download code each time it starts, if it may: package
/// runners, container engines and remote scripts.
pub fn run_time_fetch(command: &str, args: &[String]) -> Option<String> {
    let file = Path::new(command)
        .file_name()?
        .to_string_lossy()
        .to_lowercase();
    let stem = [".exe", ".cmd"]
        .iter()
        .find_map(|suffix| file.strip_suffix(*suffix))
        .unwrap_or(&file);
    let has = |word: &str| args.iter().any(|arg| arg == word);
    let remote = args.iter().any(|arg| {
        ["http://", "https://", "npm:", "jsr:"]
            .iter()
            .any(|prefix| arg.starts_with(prefix))
    });
    let fetches = match stem {
        "npx" | "pnpx" | "bunx" | "uvx" | "pipx" | "docker" | "podman" => true,
        "yarn" | "pnpm" => has("dlx"),
        "npm" => has("exec") || has("x"),
        "bun" => has("x"),
        "deno" => has("run") && remote,
        _ => false,
    };
    fetches.then(|| {
        format!("`{stem}` can download code each time the server starts, so what runs can differ from what you reviewed")
    })
}

/// Skill folders (`skills/<name>/SKILL.md`), counted only: skills from
/// packages are not loaded yet.
fn count_skills(root: &Path, diagnostics: &mut Vec<Diagnostic>) -> usize {
    let skills = root.join("skills");
    if !present(&skills) {
        return 0;
    }
    let Ok(entries) = std::fs::read_dir(&skills) else {
        diagnostics.push(Diagnostic {
            scope: "skills".into(),
            message: "skills must be an in-root folder".into(),
        });
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| plain_dir(&entry.path()) && plain_file(&entry.path().join("SKILL.md")))
        .count()
}

#[cfg(test)]
#[path = "agent_plugins_tests.rs"]
mod tests;

//! Translating `mcp.json` servers and run time fetch checks.

use super::*;

/// The server entries of root `mcp.json`, or none with one diagnostic when
/// the file itself is unusable.
pub(super) fn read_mcp(root: &Path, diagnostics: &mut Vec<Diagnostic>) -> Map<String, Value> {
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

pub(super) fn translate(
    name: &str,
    entry: &Value,
    root: &Path,
    data: &Path,
) -> Result<Transport, String> {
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
    } else if command.contains(['/', '\\', ':']) || command == "." || command == ".." {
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
pub(super) fn scoped(root: &Path, relative: &str) -> Result<PathBuf, String> {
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
pub(super) fn validate_url(value: Option<&Value>) -> Result<String, String> {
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
pub(super) fn valid_headers(headers: &Value) -> Option<BTreeMap<String, String>> {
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

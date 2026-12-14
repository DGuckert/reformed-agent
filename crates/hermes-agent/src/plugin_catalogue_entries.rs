// Reading and validating catalogue entries.
// Split from `plugin_catalogue.rs`; included into the same module.

/// A scalar as text: a string trimmed, or a number or `true`/`false` written
/// out. Nothing for null, a list, a map or blank text.
fn scalar(value: Option<&Value>) -> Option<String> {
    let text = match value? {
        Value::String(text) => text.trim().to_string(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => flag.to_string(),
        _ => return None,
    };
    (!text.is_empty()).then_some(text)
}

/// The strings of a list, or a lone string; anything else is dropped.
fn strings(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::String(text)) => vec![text.clone()],
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// The entry `value` describes, when it can be used.
fn entry_from(value: &Value) -> Option<Entry> {
    let field = |key: &str| value.get(key);
    let subdir = match field("subdir") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.trim())
            .filter(|text| !text.is_empty())
            .map(str::to_string),
        Some(_) => return None,
    };
    let caps = field("capabilities");
    let cap = |key: &str| strings(caps.and_then(|caps| caps.get(key)));
    let entry = Entry {
        name: scalar(field("name"))?,
        repo: scalar(field("repo"))?,
        sha: scalar(field("sha"))?.to_lowercase(),
        description: scalar(field("description")).unwrap_or_default(),
        maintainer: scalar(field("maintainer")).unwrap_or_default(),
        title: scalar(field("title")),
        tier: scalar(field("tier")).unwrap_or_else(|| "community".into()),
        category: scalar(field("category")).unwrap_or_else(|| "desktop".into()),
        version: scalar(field("version")),
        docs_url: scalar(field("docs_url")),
        requires_hermes: scalar(field("requires_hermes")),
        license: scalar(field("license")),
        subdir,
        platforms: strings(field("platforms")),
        capabilities: Capabilities {
            provides_tools: cap("provides_tools"),
            provides_hooks: cap("provides_hooks"),
            provides_middleware: cap("provides_middleware"),
            requires_env: cap("requires_env"),
        },
    };
    valid(&entry).then_some(entry)
}

/// The removed entry `value` describes: it needs a name; the rest is read
/// leniently.
fn removed_from(value: &Value) -> Option<Removed> {
    Some(Removed {
        name: scalar(value.get("name"))?,
        repo: scalar(value.get("repo")),
        reason: scalar(value.get("reason")).unwrap_or_default(),
        date: scalar(value.get("date")).unwrap_or_default(),
    })
}

/// Whether an entry can be used: a plain name, an `https` repository on an
/// allowed git host, a full commit id and a plain relative folder, if any.
fn valid(entry: &Entry) -> bool {
    NAME.is_match(&entry.name)
        && entry.repo.starts_with("https://")
        && git_host_allowed(&entry.repo)
        && canonical_source(&entry.repo).is_ok()
        && SHA.is_match(&entry.sha)
        && entry.subdir.as_deref().is_none_or(plain_subdir)
}

/// A relative folder of plain names joined by `/`: no `.`, `..` or `.git`
/// (in any case), no backslash, no drive and no leading or doubled `/`.
fn plain_subdir(subdir: &str) -> bool {
    !subdir.contains(['\\', ':'])
        && subdir.split('/').all(|part| {
            !part.is_empty() && part != "." && part != ".." && !part.eq_ignore_ascii_case(".git")
        })
}

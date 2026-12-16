//! Upstream Hermes Agent's plugin catalogue, read by Reformed Agent.
//!
//! The catalogue is fetched only when a user runs `hermes plugins refresh`
//! ([`refresh`]): nothing here fetches in the background or on its own. Every
//! other command reads the cached copy ([`load_cached`]) with no network.
//!
//! Each entry names a repository and the commit it is pinned at. Entries that
//! fail validation are skipped and counted, so one bad entry never hides the
//! rest; only the name, repository, commit and folder decide that, and the
//! fields that are only shown are read leniently, as upstream reads them.
//! [`runnable`] guesses from the catalogue whether Reformed Agent can run an
//! entry: it runs no Python (decision 0002), so a native Python plugin cannot
//! be installed, whilst an Agent Plugins v1 portable package
//! ([`package_format`]) can be. The install decides from the files.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use hermes_core::AgentError;
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;

use crate::plugin_provenance::{canonical_source, plain_dir, plain_file};

mod built_in;
mod cache_fetch;
mod entries;

use built_in::BUILT_IN;
#[cfg(test)]
use cache_fetch::allowed;
pub use cache_fetch::{
    cache_path, load_cached, refresh, refresh_from, Origin, Refreshed, OFFICIAL,
};
use entries::{entry_from, removed_from};

/// Where the catalogue is published.
pub const CATALOGUE_URL: &str =
    "https://hermes-agent.nousresearch.com/docs/api/plugin-catalog.json";
/// The only hosts the catalogue, or a redirect for it, may come from.
pub const CATALOGUE_HOSTS: &[&str] = &["hermes-agent.nousresearch.com", "nousresearch.github.io"];
/// The largest catalogue body accepted.
pub const MAX_BYTES: usize = 16 * 1024 * 1024;
/// The most redirects followed for one fetch.
pub const MAX_REDIRECTS: usize = 5;
const TIMEOUT: Duration = Duration::from_secs(30);

/// Why a native Python plugin is refused.
pub const NO_PYTHON: &str = "native Python plugin; Reformed Agent runs no Python (decision 0002)";
const PORTABLE_REASON: &str = "portable package; checked at install";
const UNKNOWN_REASON: &str = "format checked at install";
const NO_LICENCE: &str = "not stated in the catalogue";
/// Categories whose plugins upstream ships as Python providers.
const PYTHON_CATEGORIES: &[&str] = &["models", "platform", "voice", "memory"];

/// Git hosts plugins may be installed from without
/// `--allow-untrusted-git-host`; `HERMES_PLUGIN_GIT_EXTRA_HOSTS` adds more.
pub const DEFAULT_GIT_HOSTS: &[&str] = &[
    "github.com",
    "www.github.com",
    "raw.githubusercontent.com",
    "gitlab.com",
    "www.gitlab.com",
    "codeberg.org",
    "www.codeberg.org",
    "gitea.com",
    "bitbucket.org",
];

static NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9_-]{0,63}$").expect("valid name pattern"));
static SHA: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9a-f]{40}$").expect("valid commit pattern"));
static PORTABLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)agent plugins v1|portable|mcp\.json").expect("valid portable pattern")
});
/// `[user@]host:path`, git's short form for an SSH repository.
static SCP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:[^@/\s]+@)?([^:/\s]+):(.+)$").expect("valid scp pattern"));

/// Whether `url` is on a git host plugins may come from: one of
/// [`DEFAULT_GIT_HOSTS`], one listed in `HERMES_PLUGIN_GIT_EXTRA_HOSTS`, or a
/// subdomain of either. Only `scheme://host/...` and `git@host:...` name a host.
pub fn git_host_allowed(url: &str) -> bool {
    let extra = std::env::var("HERMES_PLUGIN_GIT_EXTRA_HOSTS").unwrap_or_default();
    git_host_allowed_with(url, &extra)
}

fn git_host_allowed_with(url: &str, extra: &str) -> bool {
    let mut hosts: Vec<String> = DEFAULT_GIT_HOSTS.iter().map(|s| s.to_string()).collect();
    for part in extra.split(',') {
        let p = part.trim();
        if !p.is_empty() {
            hosts.push(p.to_lowercase());
        }
    }
    let lower = url.to_lowercase();
    let host_part = if lower.contains("://") {
        lower.split("://").nth(1).unwrap_or("")
    } else if lower.starts_with("git@") {
        lower
            .trim_start_matches("git@")
            .split(':')
            .next()
            .unwrap_or("")
    } else {
        return false;
    };
    let host = host_part
        .split('/')
        .next()
        .unwrap_or(host_part)
        .split('@')
        .next_back()
        .unwrap_or(host_part);
    let host = host.split(':').next().unwrap_or(host).to_lowercase();
    hosts
        .iter()
        .any(|h| host == *h || host.ends_with(&format!(".{}", h)))
}

/// What an entry says it provides and needs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub provides_tools: Vec<String>,
    pub provides_hooks: Vec<String>,
    pub provides_middleware: Vec<String>,
    pub requires_env: Vec<String>,
}

/// One catalogue entry. Keys this does not name are ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub repo: String,
    /// The commit the entry is pinned at.
    pub sha: String,
    pub description: String,
    pub maintainer: String,
    pub title: Option<String>,
    /// `community` when the catalogue gives none, as upstream reads it.
    pub tier: String,
    /// `desktop` when the catalogue gives none, as upstream reads it.
    pub category: String,
    pub version: Option<String>,
    pub docs_url: Option<String>,
    pub requires_hermes: Option<String>,
    pub license: Option<String>,
    /// Folder inside the repository that holds the plugin.
    pub subdir: Option<String>,
    pub platforms: Vec<String>,
    pub capabilities: Capabilities,
}

impl Entry {
    /// The catalogue's licence, when it states one.
    pub fn stated_licence(&self) -> Option<&str> {
        self.license
            .as_deref()
            .filter(|licence| !licence.trim().is_empty())
    }

    /// The catalogue's licence, or that it states none.
    pub fn licence(&self) -> &str {
        self.stated_licence().unwrap_or(NO_LICENCE)
    }
}

/// An entry taken out of the catalogue, and why.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Removed {
    pub name: String,
    pub repo: Option<String>,
    pub reason: String,
    pub date: String,
}

/// The catalogue as read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Catalogue {
    pub generated_at: String,
    /// Valid entries, in name order.
    pub entries: Vec<Entry>,
    pub removed: Vec<Removed>,
    /// Entries and removed entries skipped as unusable.
    pub skipped: usize,
}

impl Catalogue {
    /// Parse a catalogue body. Only a body that is not a JSON object with an
    /// `entries` list fails; each entry that cannot be used is skipped.
    pub fn parse(text: &str) -> Result<Catalogue, String> {
        #[derive(Deserialize)]
        struct Raw {
            #[serde(default)]
            generated_at: Option<String>,
            entries: Vec<Value>,
            #[serde(default)]
            removed: Vec<Value>,
        }
        let raw: Raw = serde_json::from_str(text)
            .map_err(|error| format!("not a plugin catalogue: {error}"))?;
        let mut skipped = 0;
        let mut by_name: std::collections::BTreeMap<String, Option<Entry>> =
            std::collections::BTreeMap::new();
        for value in &raw.entries {
            let Some(entry) = entry_from(value) else {
                skipped += 1;
                continue;
            };
            let key = entry.name.to_ascii_lowercase();
            match by_name.get_mut(&key) {
                None => {
                    by_name.insert(key, Some(entry));
                }
                Some(slot) if slot.as_ref() == Some(&entry) => {}
                Some(slot) => {
                    if slot.take().is_some() {
                        skipped += 1;
                    }
                    skipped += 1;
                }
            }
        }
        let entries: Vec<Entry> = by_name.into_values().flatten().collect();
        let removed = raw
            .removed
            .iter()
            .filter_map(|value| {
                let removed = removed_from(value);
                skipped += usize::from(removed.is_none());
                removed
            })
            .collect();
        Ok(Catalogue {
            generated_at: raw.generated_at.unwrap_or_default(),
            entries,
            removed,
            skipped,
        })
    }

    /// The entry called `name`, ignoring ASCII case.
    pub fn find(&self, name: &str) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(name))
    }

    /// The removed entry called `name`, ignoring ASCII case, or naming the
    /// repository `repo` however it is spelt ([`normalise_repo`]).
    pub fn removed_match(&self, name: &str, repo: Option<&str>) -> Option<&Removed> {
        let repo = repo.map(normalise_repo);
        self.removed.iter().find(|removed| {
            removed.name.eq_ignore_ascii_case(name)
                || removed
                    .repo
                    .as_deref()
                    .is_some_and(|gone| repo.as_deref() == Some(normalise_repo(gone).as_str()))
        })
    }

    /// Entries whose name, title, description or a declared tool name holds
    /// `term`, ignoring case, in the catalogue's (name) order; every entry for
    /// a blank term.
    pub fn search(&self, term: &str) -> Vec<&Entry> {
        let term = term.trim().to_lowercase();
        let holds = |text: &str| text.to_lowercase().contains(&term);
        self.entries
            .iter()
            .filter(|entry| {
                holds(&entry.name)
                    || entry.title.as_deref().is_some_and(holds)
                    || holds(&entry.description)
                    || entry
                        .capabilities
                        .provides_tools
                        .iter()
                        .any(|tool| holds(tool))
            })
            .collect()
    }
}

/// A repository URL as `host/path`, lower-cased, whatever its scheme, user,
/// `www.`, port, `.git` or trailing `/`; the path alone when it names no host.
pub fn normalise_repo(url: &str) -> String {
    let text = url.trim();
    let (host, path) = match text.split_once("://") {
        Some((_, rest)) => {
            let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
            let host = authority.rsplit('@').next().unwrap_or(authority);
            (host.split(':').next().unwrap_or(host), path)
        }
        None => SCP.captures(text).map_or(("", text), |parts| {
            (
                parts.get(1).map_or("", |part| part.as_str()),
                parts.get(2).map_or("", |part| part.as_str()),
            )
        }),
    };
    let host = host.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let path = path.trim_matches('/');
    let path = path
        .strip_suffix(".git")
        .unwrap_or(path)
        .trim_end_matches('/')
        .to_lowercase();
    if host.is_empty() {
        path
    } else {
        format!("{host}/{path}")
    }
}

/// Whether Reformed Agent can run a catalogue entry, and why. Only the
/// install, which reads the files, decides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Runnable {
    /// Reformed Agent has this built in; the text says what.
    BuiltIn(&'static str),
    /// It declares tools, hooks or middleware, which upstream plugins provide
    /// in Python.
    DeclaresCode,
    /// Its category's plugins are Python providers upstream.
    PythonCategory(&'static str),
    /// The description says it is an Agent Plugins v1 portable package.
    Portable,
    Unknown,
}

impl Runnable {
    /// The 'RA can run' column.
    pub fn label(&self) -> &'static str {
        match self {
            Runnable::BuiltIn(_) => "built in",
            Runnable::DeclaresCode | Runnable::PythonCategory(_) => "unlikely",
            Runnable::Portable | Runnable::Unknown => "at install",
        }
    }

    /// Why, for a user to read.
    pub fn reason(&self) -> String {
        match self {
            Runnable::BuiltIn(feature) => format!("Reformed Agent has {feature} built in"),
            Runnable::DeclaresCode => "declares Python tools, hooks or middleware; Reformed Agent runs no Python (decision 0002)".to_string(),
            Runnable::PythonCategory(category) => format!(
                "{category} plugins are Python providers; Reformed Agent runs no Python (decision 0002)"
            ),
            Runnable::Portable => PORTABLE_REASON.to_string(),
            Runnable::Unknown => UNKNOWN_REASON.to_string(),
        }
    }
}

/// What the catalogue alone suggests about whether Reformed Agent can run
/// `entry`; the install checks the files themselves.
pub fn runnable(entry: &Entry) -> Runnable {
    if let Some((_, feature, _)) = BUILT_IN.iter().find(|(name, ..)| *name == entry.name) {
        return Runnable::BuiltIn(feature);
    }
    if PORTABLE.is_match(&entry.description) {
        return Runnable::Portable;
    }
    let caps = &entry.capabilities;
    if !caps.provides_tools.is_empty()
        || !caps.provides_hooks.is_empty()
        || !caps.provides_middleware.is_empty()
    {
        return Runnable::DeclaresCode;
    }
    match PYTHON_CATEGORIES
        .iter()
        .find(|category| entry.category == **category)
    {
        Some(category) => Runnable::PythonCategory(category),
        None => Runnable::Unknown,
    }
}

/// The page comparing 2 commits of a GitHub repository.
pub fn compare_url(repo: &str, old: &str, new: &str) -> Option<String> {
    repo.starts_with("https://github.com/").then(|| {
        let repo = repo.trim_end_matches('/').trim_end_matches(".git");
        format!("{repo}/compare/{old}...{new}")
    })
}

/// What a fetched plugin tree is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackageFormat {
    /// Valid `plugin.json` at its root: an Agent Plugins v1 portable package.
    Portable,
    /// `plugin.json` is present but not a valid Agent Plugins v1 manifest.
    InvalidManifest(String),
    /// `plugin.yaml` and Python files, and no `plugin.json`.
    NativePython,
    /// Neither; the names at its root, sorted, `.git` left out.
    Other(Vec<String>),
}

/// Check the portable manifest before publishing a downloaded package.
fn validate_portable_manifest_text(text: &str) -> Result<(), String> {
    let value: Value = serde_json::from_str(text)
        .map_err(|error| format!("plugin.json is not valid JSON: {error}"))?;
    let valid_name = value
        .as_object()
        .and_then(|obj| obj.get("name"))
        .and_then(Value::as_str)
        .is_some_and(|name| !name.trim().is_empty());
    if !valid_name {
        return Err("plugin.json must be a JSON object with a non-empty \"name\"".into());
    }
    if value["$schema"] != "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json" {
        return Err("plugin.json declares an unsupported or missing Agent Plugins schema".into());
    }
    for key in [
        "version",
        "description",
        "homepage",
        "repository",
        "license",
    ] {
        if value.get(key).is_some_and(|v| !v.is_string()) {
            return Err(format!("plugin.json {key} must be a string"));
        }
    }
    if value.get("keywords").is_some_and(|v| {
        !v.as_array()
            .is_some_and(|items| items.iter().all(Value::is_string))
    }) {
        return Err("plugin.json keywords must be an array of strings".into());
    }
    for key in ["author", "extensions"] {
        if value.get(key).is_some_and(|v| !v.is_object()) {
            return Err(format!("plugin.json {key} must be an object"));
        }
    }
    Ok(())
}

/// What the plugin tree in `dir` is, read without following links.
pub fn package_format(dir: &Path) -> PackageFormat {
    let manifest = dir.join("plugin.json");
    if plain_file(&manifest) {
        let text = std::fs::read_to_string(&manifest).unwrap_or_default();
        return match validate_portable_manifest_text(&text) {
            Ok(()) => PackageFormat::Portable,
            Err(why) => PackageFormat::InvalidManifest(why),
        };
    }
    if plain_file(&dir.join("plugin.yaml")) && holds_python(dir) {
        return PackageFormat::NativePython;
    }
    let mut found: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name != ".git")
        .collect();
    found.sort();
    PackageFormat::Other(found)
}

/// Whether a `.py` file is anywhere under `dir`, outside `.git`, through
/// plain folders only.
fn holds_python(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            let path = entry.path();
            if entry.file_name() == ".git" {
                false
            } else if plain_dir(&path) {
                holds_python(&path)
            } else {
                plain_file(&path) && path.extension().is_some_and(|ext| ext == "py")
            }
        })
}

#[cfg(test)]
#[path = "plugin_catalogue_tests.rs"]
mod tests;

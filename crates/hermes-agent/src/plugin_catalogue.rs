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

/// Catalogue plugins Reformed Agent already has built in: the catalogue's
/// name, what Reformed Agent has, and the source file that has it, from the
/// workspace root.
const BUILT_IN: &[(&str, &str, &str)] = &[
    (
        "byterover",
        "the ByteRover memory provider",
        "crates/hermes-agent/src/memory_plugins/byterover.rs",
    ),
    (
        "dingtalk",
        "the DingTalk gateway platform",
        "crates/hermes-gateway/src/platforms/dingtalk.rs",
    ),
    (
        "feishu",
        "the Feishu / Lark gateway platform",
        "crates/hermes-gateway/src/platforms/feishu.rs",
    ),
    (
        "hindsight",
        "the Hindsight memory provider",
        "crates/hermes-agent/src/memory_plugins/hindsight.rs",
    ),
    (
        "holographic",
        "its own holographic memory provider",
        "crates/hermes-agent/src/memory_plugins/holographic.rs",
    ),
    (
        "homeassistant",
        "the Home Assistant gateway platform",
        "crates/hermes-gateway/src/platforms/homeassistant.rs",
    ),
    (
        "honcho",
        "the Honcho memory provider",
        "crates/hermes-agent/src/memory_plugins/honcho.rs",
    ),
    (
        "mem0",
        "the Mem0 memory provider",
        "crates/hermes-agent/src/memory_plugins/mem0.rs",
    ),
    (
        "openviking",
        "the OpenViking memory provider",
        "crates/hermes-agent/src/memory_plugins/openviking.rs",
    ),
    (
        "qqbot",
        "the QQ Bot gateway platform",
        "crates/hermes-gateway/src/platforms/qqbot.rs",
    ),
    (
        "retaindb",
        "the RetainDB memory provider",
        "crates/hermes-agent/src/memory_plugins/retaindb.rs",
    ),
    (
        "singularity",
        "the Singularity/Apptainer terminal backend",
        "crates/hermes-environments/src/singularity.rs",
    ),
    (
        "spotify",
        "the Spotify tools",
        "crates/hermes-tools/src/tools/spotify.rs",
    ),
    (
        "supermemory",
        "the Supermemory memory provider",
        "crates/hermes-agent/src/memory_plugins/supermemory.rs",
    ),
    (
        "wecom",
        "the WeCom gateway platform",
        "crates/hermes-gateway/src/platforms/wecom.rs",
    ),
    (
        "weixin",
        "the Weixin gateway platform",
        "crates/hermes-gateway/src/platforms/weixin.rs",
    ),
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
        let mut entries: Vec<Entry> = raw
            .entries
            .iter()
            .filter_map(|value| {
                let entry = entry_from(value);
                skipped += usize::from(entry.is_none());
                entry
            })
            .collect();
        entries.sort_by(|a, b| a.name.cmp(&b.name));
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

/// What the catalogue suggests about whether Reformed Agent can run an
/// entry, and why. Only the install, which reads the files, decides.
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
    /// `plugin.json` at its root: an Agent Plugins v1 portable package.
    Portable,
    /// `plugin.yaml` and Python files, and no `plugin.json`.
    NativePython,
    /// Neither; the names at its root, sorted, `.git` left out.
    Other(Vec<String>),
}

/// What the plugin tree in `dir` is, read without following links.
pub fn package_format(dir: &Path) -> PackageFormat {
    if plain_file(&dir.join("plugin.json")) {
        return PackageFormat::Portable;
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

/// Where the cached catalogue is kept in a Hermes home.
pub fn cache_path(hermes_home: &Path) -> PathBuf {
    hermes_home.join("cache").join("plugin-catalog.json")
}

/// The cached catalogue, read with no network; `None` when there is none.
pub fn load_cached(cache_path: &Path) -> Result<Option<Catalogue>, String> {
    match std::fs::read_to_string(cache_path) {
        Ok(text) => Catalogue::parse(&text)
            .map(Some)
            .map_err(|error| format!("{}: {error}", cache_path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("cannot read {}: {error}", cache_path.display())),
    }
}

/// Where a catalogue is fetched from.
#[derive(Debug, Clone, Copy)]
pub struct Origin<'a> {
    pub url: &'a str,
    /// Hosts the fetch and every redirect must stay on.
    pub hosts: &'a [&'a str],
    /// Also allow plain `http` to a loopback address, for a local test
    /// server. [`OFFICIAL`] never does.
    pub loopback_http: bool,
}

/// The published catalogue: HTTPS on [`CATALOGUE_HOSTS`] only.
pub const OFFICIAL: Origin<'static> = Origin {
    url: CATALOGUE_URL,
    hosts: CATALOGUE_HOSTS,
    loopback_http: false,
};

/// A catalogue fetched and cached, and the host it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refreshed {
    pub catalogue: Catalogue,
    pub host: String,
}

/// Fetch the published catalogue into `cache_path`. Only
/// `hermes plugins refresh` calls this.
pub async fn refresh(cache_path: &Path) -> Result<Refreshed, AgentError> {
    refresh_from(cache_path, &OFFICIAL).await
}

/// Fetch the catalogue from `origin` and, once it parses, replace the cache
/// at `cache_path` with it atomically. On any failure the cache is unchanged.
pub async fn refresh_from(cache_path: &Path, origin: &Origin<'_>) -> Result<Refreshed, AgentError> {
    let (body, host) = fetch(origin).await?;
    let text = String::from_utf8(body)
        .map_err(|_| AgentError::Config("the plugin catalogue is not UTF-8 text".into()))?;
    let catalogue = Catalogue::parse(&text).map_err(AgentError::Config)?;
    if catalogue.entries.is_empty() {
        return Err(AgentError::Config(format!(
            "the plugin catalogue has no usable entries ({} skipped); the cached copy is unchanged",
            catalogue.skipped
        )));
    }
    hermes_config::atomic_write_owner_only(cache_path, text.as_bytes()).map_err(|error| {
        AgentError::Io(format!("cannot write {}: {error}", cache_path.display()))
    })?;
    tracing::info!(host = %host, entries = catalogue.entries.len(), "plugin catalogue refreshed");
    Ok(Refreshed { catalogue, host })
}

/// The body at `origin`, following at most [`MAX_REDIRECTS`] redirects, each
/// checked by [`allowed`], and refusing a body over [`MAX_BYTES`]; with the
/// host it came from.
async fn fetch(origin: &Origin<'_>) -> Result<(Vec<u8>, String), AgentError> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(TIMEOUT)
        .build()
        .map_err(|error| AgentError::Io(format!("cannot start an HTTP client: {error}")))?;
    let mut url = reqwest::Url::parse(origin.url).map_err(|error| {
        AgentError::Config(format!("bad catalogue URL {}: {error}", origin.url))
    })?;
    let mut redirects = 0;
    loop {
        let host = allowed(&url, origin)?;
        let mut response = client
            .get(url.clone())
            .send()
            .await
            .map_err(|error| AgentError::Io(format!("cannot fetch {url}: {error}")))?;
        let status = response.status();
        if status.is_redirection() {
            if redirects == MAX_REDIRECTS {
                return Err(AgentError::Config(format!(
                    "refused {url}: more than {MAX_REDIRECTS} redirects"
                )));
            }
            redirects += 1;
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| {
                    AgentError::Io(format!("{url} answered {status} with no usable Location"))
                })?;
            url = url.join(location).map_err(|error| {
                AgentError::Io(format!("{url} redirected to a bad URL: {error}"))
            })?;
            continue;
        }
        if !status.is_success() {
            return Err(AgentError::Io(format!("{url} answered {status}")));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| AgentError::Io(format!("cannot read {url}: {error}")))?
        {
            if body.len() + chunk.len() > MAX_BYTES {
                return Err(AgentError::Config(format!(
                    "refused {url}: the body is over {MAX_BYTES} bytes"
                )));
            }
            body.extend_from_slice(&chunk);
        }
        return Ok((body, host));
    }
}

/// The host of `target` when it may be fetched for `origin`: `https` (or plain
/// `http` to a loopback address, when the origin allows that) on one of its
/// hosts.
fn allowed(target: &reqwest::Url, origin: &Origin<'_>) -> Result<String, AgentError> {
    let loopback = match target.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    let scheme = target.scheme() == "https"
        || (origin.loopback_http && loopback && target.scheme() == "http");
    if !scheme {
        return Err(AgentError::Config(format!(
            "refused {target}: the plugin catalogue is fetched over HTTPS only"
        )));
    }
    let host = target.host_str().unwrap_or_default().to_ascii_lowercase();
    if !origin
        .hosts
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(&host))
    {
        return Err(AgentError::Config(format!(
            "refused {target}: {host} is not a plugin catalogue host"
        )));
    }
    Ok(host)
}

#[cfg(test)]
#[path = "plugin_catalogue_tests.rs"]
mod tests;

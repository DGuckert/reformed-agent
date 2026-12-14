// The cached catalogue and its refresh.
// Split from `plugin_catalogue.rs`; included into the same module.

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

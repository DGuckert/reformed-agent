//! HTTPS downloads limited in size and to a list of hosts: held in memory for releases,
//! or streamed to a file and checked against a pinned size and SHA-256.

use std::path::{Path, PathBuf};
use std::time::Duration;

use hermes_core::AgentError;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use super::{refused, MAX_REDIRECTS};

/// A builder that attaches no token, cookie or credential and follows redirects only to
/// `hosts`, over HTTPS unless `https_only` is off (tests serve plain HTTP).
fn builder(hosts: &[String], https_only: bool) -> reqwest::ClientBuilder {
    let hosts = hosts.to_vec();
    reqwest::Client::builder()
        .user_agent(format!("reformed-agent/{}", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() < MAX_REDIRECTS
                && allowed(&hosts, https_only, attempt.url())
            {
                attempt.follow()
            } else {
                attempt.error("redirect refused")
            }
        }))
}

/// A client for small release files, each finished within 10 minutes.
pub(super) fn client(hosts: &[String], https_only: bool) -> Result<reqwest::Client, AgentError> {
    builder(hosts, https_only)
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(600))
        .build()
        .map_err(|e| AgentError::Io(e.to_string()))
}

/// A client for files of up to gigabytes: no overall limit, but a connection must open
/// within 30 s and no read may wait more than 60 s.
pub(crate) fn streaming_client(
    hosts: &[String],
    https_only: bool,
) -> Result<reqwest::Client, AgentError> {
    builder(hosts, https_only)
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| AgentError::Io(e.to_string()))
}

/// Whether `url` may be fetched: HTTPS (or HTTP when `https_only` is off) to a host in
/// `hosts`. An entry starting with `.` admits any subdomain of what follows.
pub(crate) fn allowed(hosts: &[String], https_only: bool, url: &reqwest::Url) -> bool {
    (url.scheme() == "https" || (!https_only && url.scheme() == "http"))
        && url.host_str().is_some_and(|host| {
            hosts.iter().any(|allowed| {
                allowed == host || (allowed.starts_with('.') && host.ends_with(allowed.as_str()))
            })
        })
}

/// Deletes a partial download when dropped, however the download ended. After a
/// successful rename there is nothing left at the path.
struct PartFile(PathBuf);

impl Drop for PartFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Streams `url` into `dest` through `.<name>.part` beside it, hashing as it goes. A
/// `Content-Length` other than `size`, a body longer or shorter than `size`, or a SHA-256
/// other than `sha256` refuses and deletes the part file; `dest` appears only once all
/// match. `progress` gets the bytes received so far.
pub(crate) async fn fetch_to_file(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    (size, sha256): (u64, &str),
    progress: &mut dyn FnMut(u64),
) -> Result<(), AgentError> {
    let name = dest
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let refuse = |why: String| refuse_file(&name, why);
    let part = PartFile(dest.with_file_name(format!(".{name}.part")));
    let write_error =
        |e: std::io::Error| AgentError::Io(format!("cannot write {} ({e})", part.0.display()));
    let read_error = |e: reqwest::Error| download_error(&name, e);
    let mut response = open_pinned(client, url, &name, size).await?;
    let mut file = tokio::fs::File::create(&part.0)
        .await
        .map_err(write_error)?;
    let mut hasher = Sha256::new();
    let mut received: u64 = 0;
    while let Some(chunk) = response.chunk().await.map_err(read_error)? {
        received += chunk.len() as u64;
        if received > size {
            return Err(refuse(format!("more than the pinned {size} bytes arrived")));
        }
        hasher.update(&chunk);
        file.write_all(&chunk).await.map_err(write_error)?;
        progress(received);
    }
    file.sync_all().await.map_err(write_error)?;
    drop(file);
    if received != size {
        return Err(refuse(format!(
            "only {received} of the pinned {size} bytes arrived"
        )));
    }
    let actual = hex::encode(hasher.finalize());
    if actual != sha256 {
        return Err(refuse(format!(
            "its SHA-256 is {actual}, not the pinned {sha256}"
        )));
    }
    tokio::fs::rename(&part.0, dest).await.map_err(write_error)
}

fn refuse_file(name: &str, why: String) -> AgentError {
    AgentError::Io(format!("Refusing {name}: {why}"))
}

fn download_error(name: &str, e: reqwest::Error) -> AgentError {
    AgentError::Io(format!("could not download {name}: {e}"))
}

/// Requests `url`, refusing a redirect off the allowed hosts, a failure status or a
/// `Content-Length` other than `size`.
async fn open_pinned(
    client: &reqwest::Client,
    url: &str,
    name: &str,
    size: u64,
) -> Result<reqwest::Response, AgentError> {
    let response = client.get(url).send().await.map_err(|e| {
        if e.is_redirect() {
            refuse_file(
                name,
                format!("a redirect left the allowed hosts or went past {MAX_REDIRECTS} hops"),
            )
        } else {
            download_error(name, e)
        }
    })?;
    let status = response.status();
    if !status.is_success() {
        return Err(refuse_file(name, format!("{url} answered {status}")));
    }
    if let Some(length) = response.content_length().filter(|length| *length != size) {
        return Err(refuse_file(
            name,
            format!("the server offers {length} bytes, not the pinned {size}"),
        ));
    }
    Ok(response)
}

/// Reads at most `limit` bytes; any status but success refuses.
pub(super) async fn fetch(
    client: &reqwest::Client,
    url: &str,
    what: &str,
    limit: usize,
) -> Result<Vec<u8>, AgentError> {
    let mut response = client.get(url).send().await.map_err(|e| {
        if e.is_redirect() {
            refused(format!(
                "a redirect for {what} left the GitHub release hosts or went past {MAX_REDIRECTS} hops"
            ))
        } else {
            AgentError::Io(format!("could not download {what}: {e}"))
        }
    })?;
    let status = response.status();
    if !status.is_success() {
        let hint = if matches!(status.as_u16(), 403 | 429) {
            "; GitHub may be limiting requests without a sign-in, so try again later"
        } else {
            ""
        };
        return Err(refused(format!("{what} is not available ({status}){hint}")));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| AgentError::Io(format!("could not download {what}: {e}")))?
    {
        if chunk.len() > limit - body.len() {
            return Err(refused(format!("{what} is larger than {limit} bytes")));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests;

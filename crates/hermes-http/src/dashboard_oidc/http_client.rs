//! Owned hardened async HTTP transport for dashboard OIDC requests.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use serde::de::DeserializeOwned;
use tokio::time::Instant;

use super::validate::ValidatedEndpoint;

pub(super) const DEFAULT_TOTAL_TIMEOUT: Duration = Duration::from_secs(15);
pub(super) const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub(super) const MAX_DISCOVERY_BODY_BYTES: usize = 256 * 1024;
pub(super) const MAX_TOKEN_BODY_BYTES: usize = 256 * 1024;
pub(super) const MAX_JWKS_BODY_BYTES: usize = 512 * 1024;

#[cfg(test)]
struct SharedDnsResolver(std::sync::Arc<dyn reqwest::dns::Resolve>);

#[cfg(test)]
impl reqwest::dns::Resolve for SharedDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        self.0.resolve(name)
    }
}

pub(super) struct OidcHttpPolicy {
    pub(super) total_timeout: Duration,
    pub(super) connect_timeout: Duration,
    pub(super) max_discovery_bytes: usize,
    pub(super) max_token_bytes: usize,
    pub(super) max_jwks_bytes: usize,
    #[cfg(test)]
    pub(super) dns_resolver: Option<std::sync::Arc<dyn reqwest::dns::Resolve>>,
    #[cfg(test)]
    pub(super) force_no_proxy: bool,
    #[cfg(test)]
    pub(super) post_eof_pause: Option<Duration>,
    #[cfg(test)]
    pub(super) first_chunk_seen: Option<std::sync::Arc<tokio::sync::Notify>>,
    #[cfg(test)]
    pub(super) eof_reached: Option<std::sync::Arc<tokio::sync::Notify>>,
}

impl Default for OidcHttpPolicy {
    fn default() -> Self {
        Self {
            total_timeout: DEFAULT_TOTAL_TIMEOUT,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            max_discovery_bytes: MAX_DISCOVERY_BODY_BYTES,
            max_token_bytes: MAX_TOKEN_BODY_BYTES,
            max_jwks_bytes: MAX_JWKS_BODY_BYTES,
            #[cfg(test)]
            dns_resolver: None,
            #[cfg(test)]
            force_no_proxy: false,
            #[cfg(test)]
            post_eof_pause: None,
            #[cfg(test)]
            first_chunk_seen: None,
            #[cfg(test)]
            eof_reached: None,
        }
    }
}

pub(super) fn compute_deadline(timeout: Duration) -> Result<Instant, String> {
    Instant::now()
        .checked_add(timeout)
        .ok_or_else(|| "OIDC request deadline overflow".to_string())
}

pub(super) fn remaining_budget(deadline: Instant, op: &str) -> Result<Duration, String> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(format!("OIDC {op} timed out"));
    }
    Ok(remaining)
}

pub(super) fn client_build_error(_: reqwest::Error) -> String {
    "OIDC HTTP client initialization failed".to_string()
}

fn classify_transport_error(op: &str, err: &reqwest::Error) -> String {
    if err.is_timeout() {
        format!("OIDC {op} timed out")
    } else {
        format!("OIDC {op} request failed")
    }
}

fn build_oidc_client(
    endpoint: &ValidatedEndpoint,
    policy: &OidcHttpPolicy,
    deadline: Instant,
    op: &str,
) -> Result<reqwest::Client, String> {
    let remaining = remaining_budget(deadline, op)?;
    let connect_limit = policy.connect_timeout.min(remaining);
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .connect_timeout(connect_limit);
    if endpoint.is_loopback {
        builder = builder.no_proxy();
    }
    if endpoint.is_localhost_domain {
        let addrs = [
            SocketAddr::from((Ipv4Addr::LOCALHOST, endpoint.port)),
            SocketAddr::from((Ipv6Addr::LOCALHOST, endpoint.port)),
        ];
        builder = builder.resolve_to_addrs("localhost", &addrs);
    }
    #[cfg(test)]
    {
        if policy.force_no_proxy {
            builder = builder.no_proxy();
        }
        if let Some(resolver) = policy.dns_resolver.as_ref() {
            builder = builder.dns_resolver(std::sync::Arc::new(SharedDnsResolver(
                std::sync::Arc::clone(resolver),
            )));
        }
    }
    builder.build().map_err(client_build_error)
}

#[tracing::instrument(skip_all)]
pub(super) async fn get_bounded_json<T: DeserializeOwned>(
    endpoint: &ValidatedEndpoint,
    op: &str,
    max_bytes: usize,
    policy: &OidcHttpPolicy,
    deadline: Instant,
) -> Result<T, String> {
    let client = build_oidc_client(endpoint, policy, deadline, op)?;
    let request = client
        .get(endpoint.url.clone())
        .header("Accept", "application/json")
        .header("User-Agent", "reformed-agent");
    execute_bounded_json(request, op, max_bytes, policy, deadline).await
}

#[tracing::instrument(skip_all)]
pub(super) async fn post_form_bounded_json<T: DeserializeOwned>(
    endpoint: &ValidatedEndpoint,
    form: &[(&str, String)],
    op: &str,
    max_bytes: usize,
    policy: &OidcHttpPolicy,
    deadline: Instant,
) -> Result<T, String> {
    let client = build_oidc_client(endpoint, policy, deadline, op)?;
    let request = client
        .post(endpoint.url.clone())
        .header("Accept", "application/json")
        .header("User-Agent", "reformed-agent")
        .form(form);
    execute_bounded_json(request, op, max_bytes, policy, deadline).await
}

#[tracing::instrument(skip_all)]
async fn execute_bounded_json<T: DeserializeOwned>(
    request: reqwest::RequestBuilder,
    op: &str,
    max_bytes: usize,
    #[allow(unused_variables)] policy: &OidcHttpPolicy,
    deadline: Instant,
) -> Result<T, String> {
    let result = tokio::time::timeout_at(deadline, request.send())
        .await
        .map_err(|_| format!("OIDC {op} timed out"))?;
    remaining_budget(deadline, op)?;
    let mut response = result.map_err(|err| classify_transport_error(op, &err))?;
    let status = response.status();
    if status.is_redirection() {
        return Err(format!(
            "OIDC {op} redirect rejected (HTTP {})",
            status.as_u16()
        ));
    }
    if !status.is_success() {
        return Err(format!("OIDC {op} rejected (HTTP {})", status.as_u16()));
    }
    if response
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(format!("OIDC {op} response exceeded size limit"));
    }
    let body = read_bounded_body(&mut response, op, max_bytes, policy, deadline).await?;
    serde_json::from_slice::<T>(&body).map_err(|_| format!("OIDC {op} response invalid"))
}

async fn read_bounded_body(
    response: &mut reqwest::Response,
    op: &str,
    max_bytes: usize,
    #[allow(unused_variables)] policy: &OidcHttpPolicy,
    deadline: Instant,
) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    let mut total: usize = 0;
    loop {
        let result = tokio::time::timeout_at(deadline, response.chunk())
            .await
            .map_err(|_| format!("OIDC {op} timed out"))?;
        #[cfg(test)]
        if matches!(&result, Ok(None)) {
            if let Some(eof) = policy.eof_reached.as_ref() {
                eof.notify_one();
            }
            if let Some(pause) = policy.post_eof_pause {
                tokio::time::sleep(pause).await;
            }
        }
        remaining_budget(deadline, op)?;
        let Some(chunk) = result.map_err(|err| classify_transport_error(op, &err))? else {
            return Ok(body);
        };
        #[cfg(test)]
        if let Some(seen) = policy.first_chunk_seen.as_ref() {
            seen.notify_one();
        }
        let next = total
            .checked_add(chunk.len())
            .filter(|&len| len <= max_bytes)
            .ok_or_else(|| format!("OIDC {op} response exceeded size limit"))?;
        body.extend_from_slice(&chunk);
        total = next;
    }
}

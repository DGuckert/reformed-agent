//! Hardened async HTTP client and raw endpoint validation shared across
//! CLI credential-bearing authentication and live model-catalog paths.

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use serde::de::DeserializeOwned;
use tokio::time::Instant;

mod validate;

pub use validate::{
    host_matches_allowlist, join_endpoint_path, validate_display_url, validate_http_url,
    validate_https_host, validate_relative_path, validate_terminal_text, ValidatedHttpEndpoint,
};

const PREALLOC_CAP_BYTES: usize = 64 * 1024;

#[cfg(test)]
struct SharedDnsResolver(std::sync::Arc<dyn reqwest::dns::Resolve>);

#[cfg(test)]
impl reqwest::dns::Resolve for SharedDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        self.0.resolve(name)
    }
}

#[cfg(test)]
#[derive(Clone)]
pub(crate) struct AuthHttpTestHooks {
    pub(crate) dns_resolver: Option<std::sync::Arc<dyn reqwest::dns::Resolve>>,
    pub(crate) disable_proxy: bool,
    pub(crate) first_chunk_notify: Option<std::sync::Arc<tokio::sync::Notify>>,
    pub(crate) post_eof_gate: Option<(
        std::sync::Arc<tokio::sync::Notify>,
        std::sync::Arc<tokio::sync::Notify>,
    )>,
    pub(crate) eof_reached: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

/// Fixed, secret-free error categories for hardened CLI HTTP operations.
#[derive(Debug, PartialEq, Eq)]
pub enum AuthHttpError {
    InvalidUrl(&'static str),
    InvalidHost(&'static str),
    InvalidPath(&'static str),
    InvalidText(&'static str),
    ClientBuild,
    TimedOut,
    RedirectBlocked(u16),
    HttpStatus(u16),
    Transport,
    BodyTooLarge(usize),
    InvalidJson,
}

impl AuthHttpError {
    /// Returns `true` only for transient transport, timeout, 429, or 5xx errors
    /// that may be retried within an enclosing monotonic deadline.
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            Self::Transport | Self::TimedOut | Self::HttpStatus(429 | 500..=599)
        )
    }
}

impl fmt::Display for AuthHttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(reason) => write!(f, "invalid endpoint URL: {reason}"),
            Self::InvalidHost(reason) => write!(f, "invalid endpoint host: {reason}"),
            Self::InvalidPath(reason) => write!(f, "invalid endpoint path: {reason}"),
            Self::InvalidText(field) => write!(f, "invalid {field} value"),
            Self::ClientBuild => write!(f, "HTTP client initialization failed"),
            Self::TimedOut => write!(f, "HTTP request timed out"),
            Self::RedirectBlocked(code) => write!(f, "HTTP redirect blocked (status {code})"),
            Self::HttpStatus(code) => write!(f, "HTTP request failed (status {code})"),
            Self::Transport => write!(f, "HTTP transport error"),
            Self::BodyTooLarge(limit) => {
                write!(f, "HTTP response exceeded byte limit ({limit})")
            }
            Self::InvalidJson => write!(f, "HTTP response was not valid JSON"),
        }
    }
}

impl std::error::Error for AuthHttpError {}

/// Owned HTTP client policy applied to every request sent through [`send_bounded_bytes`].
#[derive(Clone)]
pub struct AuthHttpPolicy {
    pub connect_timeout: Duration,
    pub total_timeout: Duration,
    pub max_response_bytes: usize,
    pub user_agent: &'static str,
    #[cfg(test)]
    pub(crate) test_hooks: AuthHttpTestHooks,
}

impl AuthHttpPolicy {
    pub const fn new(
        connect_timeout: Duration,
        total_timeout: Duration,
        max_response_bytes: usize,
        user_agent: &'static str,
    ) -> Self {
        Self {
            connect_timeout,
            total_timeout,
            max_response_bytes,
            user_agent,
            #[cfg(test)]
            test_hooks: AuthHttpTestHooks {
                dns_resolver: None,
                disable_proxy: false,
                first_chunk_notify: None,
                post_eof_gate: None,
                eof_reached: None,
            },
        }
    }
}

/// Computes a checked monotonic deadline from `timeout`.
pub fn compute_deadline(timeout: Duration) -> Result<Instant, AuthHttpError> {
    Instant::now()
        .checked_add(timeout)
        .ok_or(AuthHttpError::TimedOut)
}

/// Computes a checked monotonic deadline from an explicit start instant and `timeout`.
pub fn compute_deadline_from(start: Instant, timeout: Duration) -> Result<Instant, AuthHttpError> {
    start.checked_add(timeout).ok_or(AuthHttpError::TimedOut)
}

/// Returns the remaining non-zero monotonic budget until `deadline`.
pub fn remaining_budget(deadline: Instant) -> Result<Duration, AuthHttpError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        Err(AuthHttpError::TimedOut)
    } else {
        Ok(remaining)
    }
}

/// Sleeps for `delay` only if it fits strictly inside `deadline`; otherwise fails immediately.
pub async fn sleep_bounded(delay: Duration, deadline: Instant) -> Result<(), AuthHttpError> {
    let remaining = remaining_budget(deadline)?;
    if delay.is_zero() {
        return Ok(());
    }
    if delay >= remaining {
        return Err(AuthHttpError::TimedOut);
    }
    tokio::time::sleep(delay).await;
    remaining_budget(deadline).map(|_| ())
}

fn checked_next_len(
    current: usize,
    chunk_len: usize,
    limit: usize,
) -> Result<usize, AuthHttpError> {
    let next = current
        .checked_add(chunk_len)
        .ok_or(AuthHttpError::BodyTooLarge(limit))?;
    if next > limit {
        return Err(AuthHttpError::BodyTooLarge(limit));
    }
    Ok(next)
}

fn build_client(
    endpoint: &ValidatedHttpEndpoint,
    policy: &AuthHttpPolicy,
    remaining: Duration,
) -> Result<reqwest::Client, AuthHttpError> {
    let connect_limit = policy.connect_timeout.min(remaining);
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .connect_timeout(connect_limit)
        .user_agent(policy.user_agent);
    if endpoint.is_loopback() {
        builder = builder.no_proxy();
        if let Some(port) = endpoint.pinned_localhost_port() {
            let addrs = [
                SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
                SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
            ];
            builder = builder.resolve_to_addrs("localhost", &addrs);
        }
    }
    #[cfg(test)]
    if policy.test_hooks.disable_proxy {
        builder = builder.no_proxy();
    }
    #[cfg(test)]
    if let Some(resolver) = &policy.test_hooks.dns_resolver {
        builder = builder.dns_resolver(std::sync::Arc::new(SharedDnsResolver(
            std::sync::Arc::clone(resolver),
        )));
    }
    builder.build().map_err(|_| AuthHttpError::ClientBuild)
}

fn classify_send_error(err: &reqwest::Error, deadline: Instant) -> AuthHttpError {
    if remaining_budget(deadline).is_err() || err.is_timeout() {
        AuthHttpError::TimedOut
    } else {
        AuthHttpError::Transport
    }
}

#[cfg(test)]
async fn run_post_eof_hooks(policy: &AuthHttpPolicy) {
    if let Some(flag) = &policy.test_hooks.eof_reached {
        flag.store(true, std::sync::atomic::Ordering::Release);
    }
    if let Some((entered, release)) = &policy.test_hooks.post_eof_gate {
        entered.notify_one();
        release.notified().await;
    }
}

async fn read_bounded_body(
    mut response: reqwest::Response,
    policy: &AuthHttpPolicy,
    deadline: Instant,
) -> Result<Vec<u8>, AuthHttpError> {
    let limit = policy.max_response_bytes;
    if response
        .content_length()
        .is_some_and(|declared| declared > limit as u64)
    {
        return Err(AuthHttpError::BodyTooLarge(limit));
    }
    let prealloc = response
        .content_length()
        .map_or(0, |n| (n as usize).min(limit).min(PREALLOC_CAP_BYTES));
    let mut buf = Vec::with_capacity(prealloc);
    loop {
        let chunk = match tokio::time::timeout_at(deadline, response.chunk()).await {
            Err(_) => return Err(AuthHttpError::TimedOut),
            Ok(Err(_)) => {
                remaining_budget(deadline)?;
                return Err(AuthHttpError::Transport);
            }
            Ok(Ok(None)) => break,
            Ok(Ok(Some(c))) => c,
        };
        #[cfg(test)]
        if let Some(notify) = &policy.test_hooks.first_chunk_notify {
            notify.notify_one();
        }
        let _ = checked_next_len(buf.len(), chunk.len(), limit)?;
        buf.extend_from_slice(&chunk);
    }
    #[cfg(test)]
    run_post_eof_hooks(policy).await;
    remaining_budget(deadline)?;
    Ok(buf)
}

/// Sends one HTTP request through an owned hardened client and reads a bounded body
/// for 2xx responses or one explicitly allowed status code (e.g. RFC 8628 HTTP 400).
pub async fn send_bounded_bytes_with_status(
    endpoint: &ValidatedHttpEndpoint,
    policy: &AuthHttpPolicy,
    deadline: Instant,
    extra_status: Option<u16>,
    build_request: impl FnOnce(&reqwest::Client, &str) -> reqwest::RequestBuilder,
) -> Result<(u16, Vec<u8>), AuthHttpError> {
    let rem = remaining_budget(deadline)?;
    let client = build_client(endpoint, policy, rem)?;
    let request = build_request(&client, endpoint.as_str());
    let response = match tokio::time::timeout_at(deadline, request.send()).await {
        Err(_) => return Err(AuthHttpError::TimedOut),
        Ok(Err(err)) => return Err(classify_send_error(&err, deadline)),
        Ok(Ok(resp)) => resp,
    };
    let status = response.status();
    let code = status.as_u16();
    if status.is_redirection() {
        return Err(AuthHttpError::RedirectBlocked(code));
    }
    if !status.is_success() && extra_status != Some(code) {
        return Err(AuthHttpError::HttpStatus(code));
    }
    remaining_budget(deadline)?;
    let body = read_bounded_body(response, policy, deadline).await?;
    Ok((code, body))
}

/// Sends one HTTP request through an owned hardened client and reads a bounded 2xx body.
pub async fn send_bounded_bytes(
    endpoint: &ValidatedHttpEndpoint,
    policy: &AuthHttpPolicy,
    deadline: Instant,
    build_request: impl FnOnce(&reqwest::Client, &str) -> reqwest::RequestBuilder,
) -> Result<Vec<u8>, AuthHttpError> {
    send_bounded_bytes_with_status(endpoint, policy, deadline, None, build_request)
        .await
        .map(|(_, body)| body)
}

/// Sends one HTTP request through an owned hardened client and deserializes a bounded 2xx JSON body.
pub async fn send_bounded_json<T: DeserializeOwned>(
    endpoint: &ValidatedHttpEndpoint,
    policy: &AuthHttpPolicy,
    deadline: Instant,
    build_request: impl FnOnce(&reqwest::Client, &str) -> reqwest::RequestBuilder,
) -> Result<T, AuthHttpError> {
    let bytes = send_bounded_bytes(endpoint, policy, deadline, build_request).await?;
    serde_json::from_slice(&bytes).map_err(|_| AuthHttpError::InvalidJson)
}

#[cfg(test)]
#[path = "auth_http/validate_tests.rs"]
mod validate_tests;

#[cfg(test)]
#[path = "auth_http/transport_tests.rs"]
mod transport_tests;

//! GitHub OAuth device flow — obtain a token suitable for `GITHUB_COPILOT_TOKEN`.
//!
//! Uses the same public OAuth application as [GitHub CLI](https://cli.github.com/)
//! unless overridden with `HERMES_GITHUB_DEVICE_CLIENT_ID`.
//!
//! After authorization, set `GITHUB_COPILOT_TOKEN` (or add to `$HERMES_HOME/.env`).

use std::borrow::Cow;
use std::time::Duration;

use hermes_core::AgentError;
use serde::Deserialize;
use tokio::time::Instant;

use crate::auth_http::{
    compute_deadline, compute_deadline_from, join_endpoint_path, remaining_budget,
    send_bounded_json, sleep_bounded, validate_display_url, validate_http_url,
    validate_terminal_text, AuthHttpError, AuthHttpPolicy, ValidatedHttpEndpoint,
};

/// Default: GitHub CLI OAuth app id (public; used by `gh auth login` device flow).
const DEFAULT_DEVICE_CLIENT_ID: &str = "Iv23liCLQ87g8RVSjNGp";
const COPILOT_USER_AGENT: &str = concat!("hermes-agent/", env!("CARGO_PKG_VERSION"));
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_OAUTH_BODY_BYTES: usize = 64 * 1024;
const DEFAULT_MIN_POLL_INTERVAL: Duration = Duration::from_secs(5);
const DEFAULT_SLOW_DOWN_STEP: Duration = Duration::from_secs(5);
const DEFAULT_MAX_EXPIRES_IN: Duration = Duration::from_secs(1800);
const GITHUB_ALLOWED_DISPLAY_HOSTS: &[&str] = &["github.com", ".github.com"];
const KNOWN_OAUTH_ERRORS: &[&str] = &[
    "access_denied",
    "expired_token",
    "incorrect_device_code",
    "incorrect_client_credentials",
    "invalid_client",
    "invalid_request",
    "unsupported_grant_type",
    "device_flow_disabled",
];

#[derive(Deserialize)]
struct DeviceCodeResponse {
    error: Option<String>,
    device_code: Option<String>,
    user_code: Option<String>,
    verification_uri: Option<String>,
    expires_in: Option<u64>,
    interval: Option<u64>,
}

fn deserialize_present_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    String::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
struct AccessTokenResponse {
    #[serde(default, deserialize_with = "deserialize_present_string")]
    access_token: Option<String>,
    scope: Option<String>,
    #[serde(default, deserialize_with = "deserialize_present_string")]
    error: Option<String>,
}

#[derive(Clone)]
struct DeviceFlowConfig {
    github_base: Cow<'static, str>,
    client_id: String,
    scope: String,
    policy: AuthHttpPolicy,
    min_poll_interval: Duration,
    slow_down_step: Duration,
    max_expires_in: Duration,
}

impl DeviceFlowConfig {
    fn from_env() -> Self {
        let client_id = std::env::var("HERMES_GITHUB_DEVICE_CLIENT_ID")
            .unwrap_or_else(|_| DEFAULT_DEVICE_CLIENT_ID.to_string());
        let scope = std::env::var("HERMES_GITHUB_DEVICE_SCOPE")
            .unwrap_or_else(|_| "read:org read:user repo".to_string());
        Self {
            github_base: Cow::Borrowed("https://github.com"),
            client_id,
            scope,
            policy: AuthHttpPolicy::new(
                DEFAULT_CONNECT_TIMEOUT,
                DEFAULT_REQUEST_TIMEOUT,
                MAX_OAUTH_BODY_BYTES,
                COPILOT_USER_AGENT,
            ),
            min_poll_interval: DEFAULT_MIN_POLL_INTERVAL,
            slow_down_step: DEFAULT_SLOW_DOWN_STEP,
            max_expires_in: DEFAULT_MAX_EXPIRES_IN,
        }
    }
}

fn form_body(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| {
            format!(
                "{}={}",
                urlencoding::encode_query_component(k),
                urlencoding::encode_query_component(v)
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

mod urlencoding {
    pub fn encode_query_component(s: &str) -> String {
        let mut out = String::new();
        for b in s.as_bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    out.push(char::from(*b))
                }
                _ => out.push_str(&format!("%{:02X}", b)),
            }
        }
        out
    }
}

fn classify_oauth_error(code: &str) -> &'static str {
    KNOWN_OAUTH_ERRORS
        .iter()
        .copied()
        .find(|known| *known == code)
        .unwrap_or("unknown_error")
}

fn map_oauth_http_error(stage: &'static str, err: AuthHttpError) -> AgentError {
    AgentError::AuthFailed(format!("GitHub {stage}: {err}"))
}

fn initial_poll_interval(server_interval: Option<u64>, cfg: &DeviceFlowConfig) -> Duration {
    let clamped = server_interval
        .unwrap_or(0)
        .min(cfg.max_expires_in.as_secs());
    Duration::from_secs(clamped).max(cfg.min_poll_interval)
}

fn next_slow_down_interval(current: Duration, step: Duration) -> Duration {
    current.saturating_add(step)
}

fn sanitize_scope_for_display(scope: Option<&str>) -> &str {
    scope
        .filter(|s| {
            !s.is_empty() && s.len() <= 256 && s.bytes().all(|b| (0x20..=0x7e).contains(&b))
        })
        .unwrap_or("(unknown)")
}

fn build_device_flow_endpoints(
    github_base: &str,
) -> Result<
    (
        ValidatedHttpEndpoint,
        ValidatedHttpEndpoint,
        ValidatedHttpEndpoint,
    ),
    AuthHttpError,
> {
    let base = validate_http_url(github_base, false)?;
    let device_ep = join_endpoint_path(&base, "/login/device/code", &[])?;
    let poll_ep = join_endpoint_path(&base, "/login/oauth/access_token", &[])?;
    Ok((base, device_ep, poll_ep))
}

struct ValidatedDeviceStart {
    device_code: String,
    expires_in: u64,
    poll_interval: Duration,
}

fn print_device_authorization_prompt(uri: &str, user_code: &str, bounded_secs: u64) {
    println!("\nGitHub device authorization");
    println!("===========================");
    println!("Open: {uri}");
    println!("Enter code: {user_code}");
    println!("\nWaiting for authorization (timeout {bounded_secs}s)…");
}

fn validate_device_code_response(
    dcr: DeviceCodeResponse,
    base_ep: &ValidatedHttpEndpoint,
    cfg: &DeviceFlowConfig,
) -> Result<ValidatedDeviceStart, AgentError> {
    if let Some(err) = dcr.error.as_deref().filter(|s| !s.trim().is_empty()) {
        return Err(AgentError::AuthFailed(format!(
            "GitHub device/code: {}",
            classify_oauth_error(err.trim())
        )));
    }
    let device_code = dcr
        .device_code
        .ok_or_else(|| AgentError::AuthFailed("GitHub device/code: missing device_code".into()))?;
    validate_terminal_text(&device_code, "device_code", 256)
        .map_err(|e| map_oauth_http_error("device/code", e))?;
    let user_code = dcr
        .user_code
        .ok_or_else(|| AgentError::AuthFailed("GitHub device/code: missing user_code".into()))?;
    validate_terminal_text(&user_code, "user_code", 64)
        .map_err(|e| map_oauth_http_error("device/code", e))?;
    let raw_uri = dcr.verification_uri.ok_or_else(|| {
        AgentError::AuthFailed("GitHub device/code: missing verification_uri".into())
    })?;
    let verification_uri =
        validate_display_url(&raw_uri, GITHUB_ALLOWED_DISPLAY_HOSTS, Some(base_ep))
            .map_err(|e| map_oauth_http_error("device/code", e))?;
    let expires_in = dcr.expires_in.unwrap_or(900);
    if expires_in == 0 {
        return Err(AgentError::AuthFailed(
            "Device authorization timed out".into(),
        ));
    }
    let bounded_secs = expires_in.min(cfg.max_expires_in.as_secs());
    print_device_authorization_prompt(&verification_uri, &user_code, bounded_secs);
    Ok(ValidatedDeviceStart {
        device_code,
        expires_in: bounded_secs,
        poll_interval: initial_poll_interval(dcr.interval, cfg),
    })
}

/// Run GitHub device flow and return the OAuth access token (store as `GITHUB_COPILOT_TOKEN`).
pub async fn start_copilot_device_flow() -> Result<String, AgentError> {
    let cfg = DeviceFlowConfig::from_env();
    #[cfg(all(test, any(coverage, feature = "coverage-gen")))]
    let cfg = coverage_gen_copilot_auth::device_fixture_or(cfg);
    complete_device_flow(&cfg).await
}

async fn complete_device_flow(cfg: &DeviceFlowConfig) -> Result<String, AgentError> {
    let flow_started = Instant::now();
    let (base_ep, device_ep, poll_ep) = build_device_flow_endpoints(&cfg.github_base)
        .map_err(|e| map_oauth_http_error("device/code", e))?;
    let init_deadline = compute_deadline_from(flow_started, cfg.policy.total_timeout)
        .map_err(|e| map_oauth_http_error("device/code", e))?;
    let body = form_body(&[("client_id", &cfg.client_id), ("scope", &cfg.scope)]);
    let dcr: DeviceCodeResponse =
        send_bounded_json(&device_ep, &cfg.policy, init_deadline, |client, url| {
            client
                .post(url)
                .header("Accept", "application/json")
                .header("Content-Type", "application/x-www-form-urlencoded")
                .body(body)
        })
        .await
        .map_err(|e| map_oauth_http_error("device/code", e))?;

    let start = validate_device_code_response(dcr, &base_ep, cfg)?;
    let flow_deadline = compute_deadline_from(flow_started, Duration::from_secs(start.expires_in))
        .map_err(|_| AgentError::AuthFailed("Device authorization timed out".into()))?;
    poll_device_token(
        &poll_ep,
        cfg,
        &start.device_code,
        start.poll_interval,
        flow_deadline,
    )
    .await
}

enum PollOutcome {
    Pending,
    SlowDown,
    Approved(String),
}

fn evaluate_poll_http_400(token_resp: AccessTokenResponse) -> Result<PollOutcome, AgentError> {
    if token_resp.access_token.is_some() {
        return Err(AgentError::AuthFailed(
            "GitHub OAuth error: access_token rejected on HTTP 400".into(),
        ));
    }
    match token_resp.error.as_deref() {
        Some("authorization_pending") => Ok(PollOutcome::Pending),
        Some("slow_down") => Ok(PollOutcome::SlowDown),
        Some(other) => Err(AgentError::AuthFailed(format!(
            "GitHub OAuth error: {}",
            classify_oauth_error(other.trim())
        ))),
        None => Err(map_oauth_http_error(
            "access_token",
            AuthHttpError::HttpStatus(400),
        )),
    }
}

fn evaluate_poll_response(
    status: u16,
    token_resp: AccessTokenResponse,
) -> Result<PollOutcome, AgentError> {
    if token_resp.error.is_some() && token_resp.access_token.is_some() {
        return Err(AgentError::AuthFailed(
            "GitHub OAuth error: ambiguous response containing both error and access_token".into(),
        ));
    }
    if status == 400 {
        return evaluate_poll_http_400(token_resp);
    }
    if let Some(raw_err) = token_resp.error.as_deref() {
        return match raw_err.trim() {
            "authorization_pending" => Ok(PollOutcome::Pending),
            "slow_down" => Ok(PollOutcome::SlowDown),
            other => Err(AgentError::AuthFailed(format!(
                "GitHub OAuth error: {}",
                classify_oauth_error(other)
            ))),
        };
    }
    let tok = token_resp
        .access_token
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            AgentError::AuthFailed("GitHub OAuth: empty response without error field".into())
        })?;
    validate_terminal_text(tok, "access_token", 4096)
        .map_err(|e| map_oauth_http_error("access_token", e))?;
    println!("\nAuthorization succeeded.");
    println!("Add to your environment or `$HERMES_HOME/.env`:");
    println!("  GITHUB_COPILOT_TOKEN=<token>");
    println!(
        "\nScopes granted: {}",
        sanitize_scope_for_display(token_resp.scope.as_deref())
    );
    Ok(PollOutcome::Approved(tok.to_string()))
}

fn decode_device_poll_response(
    status: u16,
    bytes: &[u8],
) -> Result<(u16, AccessTokenResponse), AgentError> {
    let parsed = serde_json::from_slice::<AccessTokenResponse>(bytes).map_err(|_| {
        let err = if status == 400 {
            AuthHttpError::HttpStatus(400)
        } else {
            AuthHttpError::InvalidJson
        };
        map_oauth_http_error("access_token", err)
    })?;
    Ok((status, parsed))
}

async fn send_device_poll(
    poll_ep: &ValidatedHttpEndpoint,
    cfg: &DeviceFlowConfig,
    device_code: &str,
    flow_deadline: Instant,
) -> Result<Option<(u16, AccessTokenResponse)>, AgentError> {
    let req_deadline = compute_deadline(cfg.policy.total_timeout)
        .map_or(flow_deadline, |cap| cap.min(flow_deadline));
    let poll_body = form_body(&[
        ("client_id", &cfg.client_id),
        ("device_code", device_code),
        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
    ]);
    let res = crate::auth_http::send_bounded_bytes_with_status(
        poll_ep,
        &cfg.policy,
        req_deadline,
        Some(400),
        |client, url| {
            client
                .post(url)
                .header("Accept", "application/json")
                .header("Content-Type", "application/x-www-form-urlencoded")
                .body(poll_body)
        },
    )
    .await;
    match res {
        Ok((status, bytes)) => decode_device_poll_response(status, &bytes).map(Some),
        Err(err) => {
            if remaining_budget(flow_deadline).is_err() {
                return Err(AgentError::AuthFailed(
                    "Device authorization timed out".into(),
                ));
            }
            if err.is_transient() {
                return Ok(None);
            }
            Err(map_oauth_http_error("access_token", err))
        }
    }
}

async fn poll_device_token(
    poll_ep: &ValidatedHttpEndpoint,
    cfg: &DeviceFlowConfig,
    device_code: &str,
    initial_interval: Duration,
    flow_deadline: Instant,
) -> Result<String, AgentError> {
    let mut poll_interval = initial_interval;
    loop {
        if sleep_bounded(poll_interval, flow_deadline).await.is_err() {
            return Err(AgentError::AuthFailed(
                "Device authorization timed out".into(),
            ));
        }
        let Some((status, poll_resp)) =
            send_device_poll(poll_ep, cfg, device_code, flow_deadline).await?
        else {
            continue;
        };
        match evaluate_poll_response(status, poll_resp)? {
            PollOutcome::Pending => continue,
            PollOutcome::SlowDown => {
                poll_interval = next_slow_down_interval(poll_interval, cfg.slow_down_step);
            }
            PollOutcome::Approved(tok) => return Ok(tok),
        }
    }
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "copilot_auth_coverage_gen.rs"]
mod coverage_gen_copilot_auth;

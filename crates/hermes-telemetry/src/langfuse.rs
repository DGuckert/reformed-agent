//! Langfuse credentials and options read from the environment.

use super::*;

/// Remainders after the key prefix that mark a template, not an issued key
/// (issued remainders are UUID-shaped hex): whole-value matches, then fragments.
const LANGFUSE_PLACEHOLDER_REMAINDERS: [&str; 3] = ["", "...", "***"];
const LANGFUSE_PLACEHOLDER_FRAGMENTS: [&str; 10] = [
    "placeholder",
    "your-",
    "your_",
    "changeme",
    "change-me",
    "test-key",
    "example",
    "unset",
    "dummy",
    "xxx",
];

pub fn langfuse_trace_config_from_env() -> Result<Option<LangfuseTraceConfig>, LangfuseConfigError>
{
    resolve_langfuse_trace_config(|name| std::env::var(name).ok())
}

pub(super) fn resolve_langfuse_trace_config<F>(
    mut get_env: F,
) -> Result<Option<LangfuseTraceConfig>, LangfuseConfigError>
where
    F: FnMut(&str) -> Option<String>,
{
    let public_key = first_env_from(
        &mut get_env,
        ["HERMES_LANGFUSE_PUBLIC_KEY", "LANGFUSE_PUBLIC_KEY"],
    );
    let secret_key = first_env_from(
        &mut get_env,
        ["HERMES_LANGFUSE_SECRET_KEY", "LANGFUSE_SECRET_KEY"],
    );

    let (public_key, secret_key) = match (public_key, secret_key) {
        (None, None) => return Ok(None),
        (Some(public_key), Some(secret_key)) => (public_key, secret_key),
        (Some(_), None) => {
            return Err(LangfuseConfigError {
                issues: vec!["missing HERMES_LANGFUSE_SECRET_KEY/LANGFUSE_SECRET_KEY".into()],
            })
        }
        (None, Some(_)) => {
            return Err(LangfuseConfigError {
                issues: vec!["missing HERMES_LANGFUSE_PUBLIC_KEY/LANGFUSE_PUBLIC_KEY".into()],
            })
        }
    };

    let base_url = first_env_from(
        &mut get_env,
        [
            "HERMES_LANGFUSE_BASE_URL",
            "LANGFUSE_BASE_URL",
            "LANGFUSE_HOST",
        ],
    )
    .unwrap_or_else(|| DEFAULT_LANGFUSE_BASE_URL.to_string());
    // Only Langfuse Cloud guarantees the pk-lf-/sk-lf- format; another endpoint
    // may issue its own keys, so there a wrong prefix only warns. A template
    // value is refused everywhere.
    let host = url_host(&base_url);
    let cloud = host == "langfuse.com" || host.ends_with(".langfuse.com");
    let keys = [
        (
            "HERMES_LANGFUSE_PUBLIC_KEY",
            public_key.as_str(),
            LANGFUSE_PUBLIC_KEY_PREFIX,
        ),
        (
            "HERMES_LANGFUSE_SECRET_KEY",
            secret_key.as_str(),
            LANGFUSE_SECRET_KEY_PREFIX,
        ),
    ];
    let key_issues = |require_prefix: bool| -> Vec<String> {
        keys.iter()
            .filter_map(|(name, value, prefix)| {
                langfuse_key_issue(name, value, prefix, require_prefix)
            })
            .collect()
    };
    let issues = key_issues(cloud);
    if !issues.is_empty() {
        return Err(LangfuseConfigError { issues });
    }
    let mut warnings: Vec<String> = key_issues(true)
        .into_iter()
        .map(|issue| {
            format!(
                "{issue}: fine for an endpoint that issues its own keys; otherwise every \
                 trace is rejected (check for swapped public and secret keys)"
            )
        })
        .collect();

    let endpoint = langfuse_otlp_traces_endpoint(&base_url);
    let environment = first_env_from(
        &mut get_env,
        [
            "HERMES_LANGFUSE_ENV",
            "LANGFUSE_ENV",
            "LANGFUSE_TRACING_ENVIRONMENT",
        ],
    );
    let release = first_env_from(
        &mut get_env,
        ["HERMES_LANGFUSE_RELEASE", "LANGFUSE_RELEASE"],
    );
    let raw_sample_rate = ["HERMES_LANGFUSE_SAMPLE_RATE", "LANGFUSE_SAMPLE_RATE"]
        .into_iter()
        .find_map(|name| first_env_from(&mut get_env, [name]).map(|raw| (name, raw)));
    let sample_rate = raw_sample_rate
        .as_ref()
        .and_then(|(_, raw)| parse_sample_rate(raw));
    if let (Some((name, raw)), None) = (&raw_sample_rate, sample_rate) {
        let what = if raw.parse::<f64>().is_ok() {
            "not a finite number"
        } else {
            "not a number"
        };
        warnings.push(format!("{name}={raw:?} is {what}; every trace is sent"));
    }

    Ok(Some(LangfuseTraceConfig {
        public_key,
        secret_key,
        base_url,
        endpoint,
        environment,
        release,
        sample_rate,
        warnings,
    }))
}

/// Why `value` cannot be the Langfuse key named `name`, if it cannot: a missing
/// `prefix` (checked only when `require_prefix`) or a template value. A Langfuse
/// Cloud project ID (`c` and 24 lowercase letters or digits) is accepted as the
/// public key.
pub(super) fn langfuse_key_issue(
    name: &str,
    value: &str,
    prefix: &str,
    require_prefix: bool,
) -> Option<String> {
    let project_id = value.len() == 25
        && value.starts_with('c')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit());
    if prefix == LANGFUSE_PUBLIC_KEY_PREFIX && project_id {
        return None;
    }
    // Never show any part of the secret key, even in a warning.
    let preview = if prefix == LANGFUSE_SECRET_KEY_PREFIX {
        "<redacted>".to_string()
    } else {
        redact_key_preview(value)
    };
    if require_prefix && !value.starts_with(prefix) {
        let hint = if prefix == LANGFUSE_PUBLIC_KEY_PREFIX {
            " or project ID"
        } else {
            ""
        };
        return Some(format!(
            "{name}={preview} (expected {prefix:?} prefix{hint})"
        ));
    }
    let remainder = value.strip_prefix(prefix).unwrap_or(value).to_lowercase();
    let placeholder = LANGFUSE_PLACEHOLDER_REMAINDERS.contains(&remainder.as_str())
        || LANGFUSE_PLACEHOLDER_FRAGMENTS
            .iter()
            .any(|fragment| remainder.contains(fragment));
    placeholder
        .then(|| format!("{name}={preview} (looks like a template value, not an issued key)"))
}

/// The lowercased host of `url`, without userinfo, port or a trailing dot.
pub(super) fn url_host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = host_port.split(':').next().unwrap_or(host_port);
    host.trim_end_matches('.').to_ascii_lowercase()
}

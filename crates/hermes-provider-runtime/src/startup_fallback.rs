//! Fallback route walk when primary model client startup fails.
//!
//! [`select_startup_model_with_policy`] selects a fallback when credentials are
//! missing before client construction. This module covers the complementary
//! startup-initialization path: when constructing or probing the primary model
//! client fails (for example due to invalid endpoint settings, transport init
//! failure, or backend refusal), walk the configured fallback route chain in
//! order instead of failing fast on the primary route alone.

use std::fmt;
use std::future::Future;

use hermes_config::GatewayConfig;

use crate::configured_model_fallback_chain;

const DEFAULT_PRIMARY_MODEL: &str = "gpt-5.5";

/// One failed startup attempt for a candidate model route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupRouteFailure<E> {
    pub model: String,
    pub error: E,
}

/// Successful client initialization result, including any skipped failed routes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupClientSelection<T, E> {
    pub requested_model: String,
    pub selected_model: String,
    pub client: T,
    pub fallback_used: bool,
    pub failed_routes: Vec<StartupRouteFailure<E>>,
}

/// Error returned when every candidate startup route fails to initialize.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupFallbackError<E> {
    pub requested_model: String,
    pub attempts: Vec<StartupRouteFailure<E>>,
}

impl<E: fmt::Display> fmt::Display for StartupFallbackError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "all {} startup route(s) failed for '{}'",
            self.attempts.len(),
            self.requested_model
        )?;
        for attempt in &self.attempts {
            write!(f, "; {}: {}", attempt.model, attempt.error)?;
        }
        Ok(())
    }
}

impl<E: fmt::Debug + fmt::Display> std::error::Error for StartupFallbackError<E> {}

fn normalize_requested_model(requested_model: &str) -> String {
    let trimmed = requested_model.trim();
    if trimmed.is_empty() {
        DEFAULT_PRIMARY_MODEL.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Build the deduplicated startup route order: `[primary, ...fallback_chain]`.
pub fn candidate_startup_routes(requested_model: &str, config: &GatewayConfig) -> Vec<String> {
    let primary = normalize_requested_model(requested_model);
    let mut routes = vec![primary];
    for fallback in configured_model_fallback_chain(config) {
        if !routes
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&fallback))
        {
            routes.push(fallback);
        }
    }
    routes
}

/// Initialize a client by walking `requested_model` followed by configured
/// fallback routes until one succeeds.
pub fn init_client_with_fallback_routes<T, E, F>(
    requested_model: &str,
    config: &GatewayConfig,
    mut init: F,
) -> Result<StartupClientSelection<T, E>, StartupFallbackError<E>>
where
    F: FnMut(&str) -> Result<T, E>,
{
    let routes = candidate_startup_routes(requested_model, config);
    let requested = routes[0].clone();
    let mut failed_routes = Vec::new();
    for (idx, model) in routes.into_iter().enumerate() {
        match init(&model) {
            Ok(client) => {
                return Ok(StartupClientSelection {
                    requested_model: requested,
                    selected_model: model,
                    client,
                    fallback_used: idx > 0,
                    failed_routes,
                });
            }
            Err(error) => failed_routes.push(StartupRouteFailure { model, error }),
        }
    }
    Err(StartupFallbackError {
        requested_model: requested,
        attempts: failed_routes,
    })
}

/// Async variant of [`init_client_with_fallback_routes`] for startup routines
/// that perform async handshakes or client initialization.
pub async fn init_client_with_fallback_routes_async<T, E, F, Fut>(
    requested_model: &str,
    config: &GatewayConfig,
    mut init: F,
) -> Result<StartupClientSelection<T, E>, StartupFallbackError<E>>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    let routes = candidate_startup_routes(requested_model, config);
    let requested = routes[0].clone();
    let mut failed_routes = Vec::new();
    for (idx, model) in routes.into_iter().enumerate() {
        match init(model.clone()).await {
            Ok(client) => {
                return Ok(StartupClientSelection {
                    requested_model: requested,
                    selected_model: model,
                    client,
                    fallback_used: idx > 0,
                    failed_routes,
                });
            }
            Err(error) => failed_routes.push(StartupRouteFailure { model, error }),
        }
    }
    Err(StartupFallbackError {
        requested_model: requested,
        attempts: failed_routes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config_with_fallbacks(fallbacks: &[&str], legacy: Option<&str>) -> GatewayConfig {
        GatewayConfig {
            fallback_models: fallbacks.iter().map(|s| (*s).to_string()).collect(),
            fallback_model: legacy.map(str::to_string),
            ..GatewayConfig::default()
        }
    }

    #[test]
    fn primary_success_skips_fallbacks_and_deduplicates_routes() {
        let cfg = config_with_fallbacks(
            &["OPENAI:GPT-5.5", "anthropic:claude-sonnet-4-6"],
            Some("ollama:llama3.2"),
        );
        assert_eq!(
            candidate_startup_routes("  openai:gpt-5.5  ", &cfg),
            vec![
                "openai:gpt-5.5".to_string(),
                "anthropic:claude-sonnet-4-6".to_string(),
                "ollama:llama3.2".to_string(),
            ]
        );
        assert_eq!(
            candidate_startup_routes("   ", &GatewayConfig::default()),
            vec![DEFAULT_PRIMARY_MODEL.to_string()]
        );

        let mut seen = Vec::new();
        let selection = init_client_with_fallback_routes("openai:gpt-5.5", &cfg, |model| {
            seen.push(model.to_string());
            Ok::<_, &'static str>(format!("client:{model}"))
        })
        .unwrap();
        assert_eq!(seen, vec!["openai:gpt-5.5"]);
        assert_eq!(selection.requested_model, "openai:gpt-5.5");
        assert_eq!(selection.selected_model, "openai:gpt-5.5");
        assert_eq!(selection.client, "client:openai:gpt-5.5");
        assert!(!selection.fallback_used);
        assert!(selection.failed_routes.is_empty());
    }

    #[test]
    fn primary_startup_failure_walks_configured_fallback_routes() {
        let cfg = config_with_fallbacks(&["anthropic:claude-sonnet-4-6", "ollama:llama3.2"], None);
        let selection = init_client_with_fallback_routes("openai:gpt-5.5", &cfg, |model| {
            if model == "ollama:llama3.2" {
                Ok(format!("ready:{model}"))
            } else {
                Err(format!("init failed for {model}"))
            }
        })
        .unwrap();

        assert_eq!(selection.requested_model, "openai:gpt-5.5");
        assert_eq!(selection.selected_model, "ollama:llama3.2");
        assert_eq!(selection.client, "ready:ollama:llama3.2");
        assert!(selection.fallback_used);
        assert_eq!(
            selection.failed_routes,
            vec![
                StartupRouteFailure {
                    model: "openai:gpt-5.5".to_string(),
                    error: "init failed for openai:gpt-5.5".to_string(),
                },
                StartupRouteFailure {
                    model: "anthropic:claude-sonnet-4-6".to_string(),
                    error: "init failed for anthropic:claude-sonnet-4-6".to_string(),
                },
            ]
        );
    }

    #[test]
    fn all_routes_failing_returns_ordered_error_summary() {
        let cfg = config_with_fallbacks(&["anthropic:claude-sonnet-4-6"], None);
        let err = init_client_with_fallback_routes("openai:gpt-5.5", &cfg, |model| {
            Err::<(), _>(format!("bad endpoint ({model})"))
        })
        .unwrap_err();
        assert_eq!(err.requested_model, "openai:gpt-5.5");
        assert_eq!(err.attempts.len(), 2);
        let rendered = err.to_string();
        assert!(rendered.contains("all 2 startup route(s) failed for 'openai:gpt-5.5'"));
        assert!(rendered.contains("openai:gpt-5.5: bad endpoint (openai:gpt-5.5)"));
        assert!(rendered
            .contains("anthropic:claude-sonnet-4-6: bad endpoint (anthropic:claude-sonnet-4-6)"));
    }

    #[tokio::test]
    async fn async_startup_walk_recovers_on_fallback_and_reports_total_failure() {
        let cfg = config_with_fallbacks(&["anthropic:claude-sonnet-4-6"], None);
        let primary_ok =
            init_client_with_fallback_routes_async("openai:gpt-5.5", &cfg, |model| async move {
                Ok::<_, &'static str>(model)
            })
            .await
            .unwrap();
        assert!(!primary_ok.fallback_used);
        assert_eq!(primary_ok.selected_model, "openai:gpt-5.5");
        assert!(primary_ok.failed_routes.is_empty());

        let ok =
            init_client_with_fallback_routes_async("openai:gpt-5.5", &cfg, |model| async move {
                if model == "anthropic:claude-sonnet-4-6" {
                    Ok(model)
                } else {
                    Err("connect refused")
                }
            })
            .await
            .unwrap();
        assert!(ok.fallback_used);
        assert_eq!(ok.selected_model, "anthropic:claude-sonnet-4-6");
        assert_eq!(ok.failed_routes.len(), 1);

        let err = init_client_with_fallback_routes_async("openai:gpt-5.5", &cfg, |_model| async {
            Err::<String, _>("tls init failed")
        })
        .await
        .unwrap_err();
        assert_eq!(err.attempts.len(), 2);
        assert!(err.to_string().contains("tls init failed"));
    }

    #[test]
    fn startup_fallback_error_display_propagates_write_errors() {
        use std::fmt::Write as _;

        struct LimitWriter(usize);
        impl fmt::Write for LimitWriter {
            fn write_str(&mut self, s: &str) -> fmt::Result {
                if s.len() > self.0 {
                    return Err(fmt::Error);
                }
                self.0 -= s.len();
                Ok(())
            }
        }

        let err = StartupFallbackError {
            requested_model: "primary".into(),
            attempts: vec![StartupRouteFailure {
                model: "primary".into(),
                error: "boom",
            }],
        };
        let header_len = "all 1 startup route(s) failed for 'primary'".len();
        assert!(write!(LimitWriter(0), "{err}").is_err());
        assert!(write!(LimitWriter(header_len), "{err}").is_err());
    }
}

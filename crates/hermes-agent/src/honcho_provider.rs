//! Honcho dialectic user modeling plugin.
//!
//! Implements the `MemoryProviderPlugin` trait for Honcho, providing
//! dialectic user modeling via the Honcho API.
//!
//! This module is behind the `honcho` feature flag.

use serde::{Deserialize, Serialize};

use crate::memory_manager::MemoryProviderPlugin;
use hermes_core::AgentError;

/// Honcho API base URL.
const DEFAULT_HONCHO_BASE_URL: &str = "https://api.honcho.dev/v1";

/// Configuration for the Honcho memory provider.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HonchoConfig {
    /// Honcho API key.
    pub api_key: String,
    /// Honcho application ID.
    pub app_id: String,
    /// Optional base URL override.
    #[serde(default)]
    pub base_url: Option<String>,
    /// Whether to auto-sync turns to Honcho.
    #[serde(default = "default_true")]
    pub auto_sync: bool,
    /// Whether to prefetch user context on session start.
    #[serde(default = "default_true")]
    pub prefetch: bool,
}

fn default_true() -> bool {
    true
}

/// Honcho dialectic user modeling provider.
///
/// Connects to the Honcho API for:
/// - Syncing conversation turns for user modeling
/// - Prefetching user context (dialectic insights)
/// - Storing and retrieving user metamemory
pub struct HonchoProvider {
    config: HonchoConfig,
    client: reqwest::Client,
    base_url: String,
    /// Cached user context from last prefetch.
    cached_context: tokio::sync::RwLock<Option<String>>,
}

impl HonchoProvider {
    /// Create a new Honcho provider with the given configuration.
    pub fn new(config: HonchoConfig) -> Self {
        let base_url = config
            .base_url
            .clone()
            .unwrap_or_else(|| DEFAULT_HONCHO_BASE_URL.to_string());

        Self {
            config,
            client: reqwest::Client::new(),
            base_url,
            cached_context: tokio::sync::RwLock::new(None),
        }
    }

    /// Sync a conversation turn to Honcho for user modeling.
    pub async fn sync_turn(
        &self,
        user_id: &str,
        session_id: &str,
        role: &str,
        content: &str,
    ) -> Result<(), AgentError> {
        if !self.config.auto_sync {
            return Ok(());
        }

        let url = format!(
            "{}/apps/{}/users/{}/sessions/{}/messages",
            self.base_url,
            urlencoding::encode(&self.config.app_id),
            urlencoding::encode(user_id),
            urlencoding::encode(session_id)
        );

        let body = serde_json::json!({
            "role": role,
            "content": content,
        });

        let resp = self
            .client
            .post(&url)
            .header("Authorization", format!("Bearer {}", self.config.api_key))
            .json(&body)
            .send()
            .await
            .map_err(|e| AgentError::Io(format!("Honcho sync failed: {}", e)))?;

        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            tracing::warn!("Honcho sync error: {}", text);
        }

        Ok(())
    }

    /// Prefetch user context (dialectic insights) from Honcho.
    pub async fn prefetch_context(&self, user_id: &str) -> Result<Option<String>, AgentError> {
        if !self.config.prefetch {
            return Ok(None);
        }

        let url = format!(
            "{}/apps/{}/users/{}/metamemories",
            self.base_url,
            urlencoding::encode(&self.config.app_id),
            urlencoding::encode(user_id)
        );

        let resp = self
            .client
            .get(&url)
            .header("Authorization", format!("Bearer {}", self.config.api_key))
            .send()
            .await
            .map_err(|e| AgentError::Io(format!("Honcho prefetch failed: {}", e)))?;

        if !resp.status().is_success() {
            return Ok(None);
        }

        #[derive(Deserialize)]
        struct MetamemoryResponse {
            #[serde(default)]
            content: Option<String>,
        }

        let data: MetamemoryResponse = resp
            .json()
            .await
            .map_err(|e| AgentError::Io(format!("Honcho parse failed: {}", e)))?;

        if let Some(ref content) = data.content {
            let mut cache = self.cached_context.write().await;
            *cache = Some(content.clone());
        }

        Ok(data.content)
    }

    /// Get the cached user context (from last prefetch).
    pub async fn get_cached_context(&self) -> Option<String> {
        self.cached_context.read().await.clone()
    }
}

impl MemoryProviderPlugin for HonchoProvider {
    fn name(&self) -> &str {
        "honcho"
    }

    fn prefetch(&self, query: &str, session_id: &str) -> String {
        let _ = (query, session_id);
        // Synchronous prefetch returns cached context if available.
        // Actual async prefetch should be called separately via prefetch_context().
        String::new()
    }

    fn sync_turn(&self, user_content: &str, assistant_content: &str, session_id: &str) {
        let _ = (user_content, assistant_content, session_id);
        // Synchronous sync is a no-op; use the async sync_turn method directly.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_honcho_config_defaults() {
        let config: HonchoConfig = serde_json::from_str(
            r#"{
            "api_key": "test-key",
            "app_id": "test-app"
        }"#,
        )
        .unwrap();

        assert!(config.auto_sync);
        assert!(config.prefetch);
        assert!(config.base_url.is_none());
    }

    #[test]
    fn test_honcho_provider_creation() {
        let config = HonchoConfig {
            api_key: "test-key".to_string(),
            app_id: "test-app".to_string(),
            base_url: None,
            auto_sync: true,
            prefetch: true,
        };

        let provider = HonchoProvider::new(config);
        assert_eq!(provider.base_url, DEFAULT_HONCHO_BASE_URL);
        assert_eq!(provider.name(), "honcho");
        assert_eq!(MemoryProviderPlugin::prefetch(&provider, "q", "s"), "");
        MemoryProviderPlugin::sync_turn(&provider, "u", "a", "s");
    }

    #[test]
    fn test_honcho_custom_base_url() {
        let config = HonchoConfig {
            api_key: "key".to_string(),
            app_id: "app".to_string(),
            base_url: Some("https://custom.honcho.dev".to_string()),
            auto_sync: false,
            prefetch: false,
        };

        let provider = HonchoProvider::new(config);
        assert_eq!(provider.base_url, "https://custom.honcho.dev");
    }

    #[tokio::test]
    async fn honcho_sync_and_prefetch_handle_loopback_responses() {
        use wiremock::matchers::{body_json, header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        let mut provider = HonchoProvider::new(HonchoConfig {
            api_key: "honcho-fixture".into(),
            app_id: "field notes".into(),
            base_url: Some(format!("{}/v1", server.uri())),
            auto_sync: true,
            prefetch: true,
        });
        provider.client = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .unwrap();
        assert_eq!(provider.get_cached_context().await, None);

        for (session, encoded_session, role, content, status) in [
            ("first/turn", "first%2Fturn", "user", "Fixture note", 204),
            ("rejected", "rejected", "assistant", "Fixture reply", 503),
        ] {
            let payload = serde_json::json!({"role": role, "content": content});
            Mock::given(method("POST"))
                .and(path(format!(
                    "/v1/apps/field%20notes/users/member%2F7/sessions/{encoded_session}/messages"
                )))
                .and(header("Authorization", "Bearer honcho-fixture"))
                .and(body_json(payload))
                .respond_with(ResponseTemplate::new(status))
                .expect(1)
                .mount(&server)
                .await;
            provider
                .sync_turn("member/7", session, role, content)
                .await
                .unwrap();
        }

        let context = "Prefers concise field notes.";
        for (user, encoded_user, response, expected) in [
            (
                "member/7",
                "member%2F7",
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"content": context})),
                Ok(Some(context)),
            ),
            (
                "empty",
                "empty",
                ResponseTemplate::new(200).set_body_json(serde_json::json!({})),
                Ok(None),
            ),
            (
                "unavailable",
                "unavailable",
                ResponseTemplate::new(503),
                Ok(None),
            ),
            (
                "malformed",
                "malformed",
                ResponseTemplate::new(200).set_body_string("not JSON"),
                Err("Honcho parse failed"),
            ),
        ] {
            Mock::given(method("GET"))
                .and(path(format!(
                    "/v1/apps/field%20notes/users/{encoded_user}/metamemories"
                )))
                .and(header("Authorization", "Bearer honcho-fixture"))
                .respond_with(response)
                .expect(1)
                .mount(&server)
                .await;
            let actual = provider.prefetch_context(user).await;
            match expected {
                Ok(expected) => assert_eq!(actual.unwrap().as_deref(), expected),
                Err(expected) => assert!(matches!(
                    actual,
                    Err(AgentError::Io(message)) if message.contains(expected)
                )),
            }
            assert_eq!(
                provider.get_cached_context().await.as_deref(),
                Some(context)
            );
        }
        server.verify().await;

        provider.base_url = "http://[".into();
        provider.config.auto_sync = false;
        provider
            .sync_turn("member/7", "first/turn", "user", "Fixture note")
            .await
            .unwrap();
        assert!(matches!(
            provider.prefetch_context("member/7").await,
            Err(AgentError::Io(detail)) if detail.contains("Honcho prefetch failed")
        ));

        provider.config.auto_sync = true;
        provider.config.prefetch = false;
        assert!(matches!(
            provider.sync_turn("member/7", "first/turn", "user", "Fixture note").await,
            Err(AgentError::Io(detail)) if detail.contains("Honcho sync failed")
        ));
        assert_eq!(provider.prefetch_context("member/7").await.unwrap(), None);
        assert_eq!(
            provider.get_cached_context().await.as_deref(),
            Some(context)
        );
    }
}

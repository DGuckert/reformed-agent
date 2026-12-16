//! OpenAI Responses API (Codex) protocol implementation.
//!
//! The Responses API (`POST /v1/responses`) is used by OpenAI Codex and similar
//! models. It differs from chat completions in request/response format.

use async_trait::async_trait;
use futures::stream::BoxStream;
use futures::StreamExt;
use reqwest::{
    header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE},
    Client,
};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

use hermes_core::{
    AgentError, LlmProvider, LlmResponse, Message, MessageRole, StreamChunk, StreamDelta,
    ToolSchema, UsageStats,
};
#[cfg(test)]
use hermes_core::{FunctionCall, ToolCall};

use crate::credential_pool::{mark_if_rate_limited, CredentialPool, ReplacedKey};
use crate::provider::{
    build_provider_http_client_with_policy, build_same_origin_provider_http_client,
    codex_cloudflare_headers, format_reqwest_error, is_openai_dynamic_model_alias,
    HttpTransportPolicy, OPENAI_CODEX_BASE_URL, OPENAI_CODEX_DYNAMIC_WIRE_MODEL,
};
use crate::rate_limit::RateLimitTracker;
use crate::sse_buffer::SseEvents;

#[path = "api_bridge/codex_guard.rs"]
mod codex_guard;
pub use codex_guard::is_official_codex_base_url;
pub(crate) use codex_guard::is_official_openai_api_base_url;

const CODEX_RESPONSES_BETA_HEADER: &str = "responses=2026-02-06";

fn request_timeout_duration(seconds: Option<f64>) -> Option<Duration> {
    seconds.and_then(|value| {
        if value.is_finite() && value > 0.0 {
            Duration::try_from_secs_f64(value).ok()
        } else {
            None
        }
    })
}

/// OpenAI Responses API provider for Codex models.
#[derive(Debug, Clone)]
pub struct CodexProvider {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub headers: Vec<(String, String)>,
    chatgpt_codex_backend: bool,
    client: Client,
    request_timeout: Option<Duration>,
    transport_policy: HttpTransportPolicy,
    pub rate_limiter: Option<Arc<RateLimitTracker>>,
    pub credential_pool: Option<Arc<CredentialPool>>,
    /// The credential that replaced `api_key` after a refresh, shared by clones.
    replaced_api_key: ReplacedKey,
    /// Whether `api_key` was loaded from the OAuth token store.
    credential_from_oauth_store: bool,
    /// Deferred client construction error so builder calls never silently
    /// retain a previous redirect-capable client.
    client_build_error: Option<String>,
}

impl CodexProvider {
    pub fn new(api_key: impl Into<String>) -> Self {
        let request_timeout = None;
        Self {
            base_url: "https://api.openai.com/v1".to_string(),
            api_key: api_key.into(),
            model: "codex-mini-latest".to_string(),
            headers: Vec::new(),
            chatgpt_codex_backend: false,
            client: build_same_origin_provider_http_client(request_timeout),
            request_timeout,
            transport_policy: HttpTransportPolicy::SameOriginRedirect,
            rate_limiter: None,
            credential_pool: None,
            replaced_api_key: ReplacedKey::default(),
            credential_from_oauth_store: false,
            client_build_error: None,
        }
    }

    fn policy_allows_redirects(policy: HttpTransportPolicy) -> bool {
        matches!(
            policy,
            HttpTransportPolicy::Default | HttpTransportPolicy::SameOriginRedirect
        )
    }

    fn effective_transport_policy(&self) -> HttpTransportPolicy {
        if self.credential_from_oauth_store()
            && Self::policy_allows_redirects(self.transport_policy)
        {
            HttpTransportPolicy::NoRedirect
        } else {
            self.transport_policy
        }
    }

    fn rebuild_client_with(
        &mut self,
        build: impl FnOnce(Option<Duration>, HttpTransportPolicy) -> Result<Client, AgentError>,
    ) {
        match build(self.request_timeout, self.effective_transport_policy()) {
            Ok(client) => {
                self.client = client;
                self.client_build_error = None;
            }
            Err(err) => self.client_build_error = Some(err.to_string()),
        }
    }

    /// Record whether this provider's credential came from the OAuth store.
    /// OAuth-backed Codex requests never follow redirects so credentials cannot
    /// leave the official endpoint, while preserving stricter no-proxy policies.
    pub fn with_oauth_store_credential(mut self, from_oauth_store: bool) -> Self {
        self.credential_from_oauth_store = from_oauth_store;
        if from_oauth_store {
            self.rebuild_client_with(build_provider_http_client_with_policy);
        }
        self
    }

    fn ensure_oauth_endpoint_allowed(&self) -> Result<(), AgentError> {
        if let Some(err) = &self.client_build_error {
            return Err(AgentError::Config(err.clone()));
        }
        if self.credential_from_oauth_store() && !is_official_codex_base_url(&self.base_url) {
            return Err(AgentError::AuthFailed(
                "Refusing to send Codex OAuth credentials to a non-official endpoint; configure an explicit API key for custom endpoints.".to_string(),
            ));
        }
        Ok(())
    }

    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    pub fn with_base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = url.into();
        self
    }

    pub fn with_headers(mut self, headers: Vec<(String, String)>) -> Self {
        self.headers = headers;
        self
    }

    pub fn with_optional_request_timeout_seconds(mut self, seconds: Option<f64>) -> Self {
        self.request_timeout = request_timeout_duration(seconds);
        self.rebuild_client_with(build_provider_http_client_with_policy);
        self
    }

    /// Apply a transport-level isolation policy (e.g. `LocalOnly`, `NoRedirect`,
    /// or explicit `Default` opt-out). Rejects redirect-enabling policies when
    /// OAuth store credentials are active.
    pub fn with_transport_policy(
        mut self,
        policy: HttpTransportPolicy,
    ) -> Result<Self, AgentError> {
        if self.credential_from_oauth_store() && Self::policy_allows_redirects(policy) {
            return Err(AgentError::Config(
                "Codex OAuth credentials require a no-redirect transport policy.".to_string(),
            ));
        }
        self.transport_policy = policy;
        let effective = self.effective_transport_policy();
        self.client = build_provider_http_client_with_policy(self.request_timeout, effective)?;
        self.client_build_error = None;
        Ok(self)
    }

    pub fn with_request_timeout_seconds(self, seconds: f64) -> Self {
        self.with_optional_request_timeout_seconds(Some(seconds))
    }

    #[cfg(test)]
    pub(crate) fn configured_request_timeout(&self) -> Option<Duration> {
        self.request_timeout
    }

    pub fn with_rate_limiter(mut self, tracker: Arc<RateLimitTracker>) -> Self {
        self.rate_limiter = Some(tracker);
        self
    }

    pub fn with_credential_pool(mut self, pool: Arc<CredentialPool>) -> Self {
        self.credential_pool = Some(pool);
        self
    }

    fn effective_api_key(&self) -> String {
        self.replaced_api_key
            .effective(self.credential_pool.as_deref(), &self.api_key)
    }

    fn uses_chatgpt_codex_backend(&self) -> bool {
        self.chatgpt_codex_backend || is_official_codex_base_url(&self.base_url)
    }

    fn effective_wire_model(&self, requested_model: &str) -> String {
        let requested_model = requested_model.trim();
        if self.uses_chatgpt_codex_backend() && is_openai_dynamic_model_alias(requested_model) {
            OPENAI_CODEX_DYNAMIC_WIRE_MODEL.to_string()
        } else {
            requested_model.to_string()
        }
    }

    fn request_headers(&self, api_key: &str) -> Vec<(String, String)> {
        let mut headers = self.headers.clone();
        if self.uses_chatgpt_codex_backend() {
            for header in codex_cloudflare_headers(Some(api_key)) {
                if !headers
                    .iter()
                    .any(|(name, _)| name.eq_ignore_ascii_case(&header.0))
                {
                    headers.push(header);
                }
            }
            if !headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("OpenAI-Beta"))
            {
                headers.push((
                    "OpenAI-Beta".to_string(),
                    CODEX_RESPONSES_BETA_HEADER.to_string(),
                ));
            }
        }
        headers
    }

    fn request_builder(&self, url: &str, api_key: &str, body: &Value) -> reqwest::RequestBuilder {
        let accept = if body.get("stream").and_then(Value::as_bool).unwrap_or(false) {
            "text/event-stream"
        } else {
            "application/json"
        };
        let mut request = self
            .client
            .post(url)
            .header(AUTHORIZATION, format!("Bearer {}", api_key))
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, accept);
        for (name, value) in self.request_headers(api_key) {
            request = request.header(name, value);
        }
        request.json(body)
    }

    pub fn openai_pro(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        let api_key = api_key.into();
        let mut provider = Self::new(api_key.as_str())
            .with_model(model)
            .with_base_url(OPENAI_CODEX_BASE_URL)
            .with_headers(codex_cloudflare_headers(Some(api_key.as_str())));
        provider.chatgpt_codex_backend = true;
        provider
    }

    async fn check_rate_limit(&self) {
        if let Some(ref tracker) = self.rate_limiter {
            if let Some(wait_duration) = tracker.should_wait() {
                tracing::info!("Rate limited, waiting {:?}", wait_duration);
                tokio::time::sleep(wait_duration).await;
            }
        }
    }

    fn update_rate_limit(&self, headers: &reqwest::header::HeaderMap) {
        if let Some(ref tracker) = self.rate_limiter {
            tracker.update_from_headers(headers);
        }
    }

    /// Convert internal non-system messages to the Responses API input format.
    ///
    /// The Responses API uses a flat `input` array with items of different types:
    /// - `{ "role": "user", "content": "..." }`
    /// - `{ "role": "assistant", "content": "..." }`
    /// - `{ "type": "function_call", "name": "...", "arguments": "...", "call_id": "..." }`
    /// - `{ "type": "function_call_output", "call_id": "...", "output": "..." }`
    fn convert_input(messages: &[Message]) -> Vec<Value> {
        let mut input = Vec::new();
        for msg in messages {
            match msg.role {
                MessageRole::System => {}
                MessageRole::User => {
                    input.push(serde_json::json!({
                        "role": "user",
                        "content": [{
                            "type": "input_text",
                            "text": msg.content.as_deref().unwrap_or("")
                        }]
                    }));
                }
                MessageRole::Assistant => {
                    if let Some(ref text) = msg.content {
                        if !text.is_empty() {
                            input.push(serde_json::json!({
                                "role": "assistant",
                                "content": [{
                                    "type": "output_text",
                                    "text": text
                                }]
                            }));
                        }
                    }
                    if let Some(ref tool_calls) = msg.tool_calls {
                        for tc in tool_calls {
                            input.push(serde_json::json!({
                                "type": "function_call",
                                "name": tc.function.name,
                                "arguments": tc.function.arguments,
                                "call_id": tc.id
                            }));
                        }
                    }
                }
                MessageRole::Tool => {
                    input.push(serde_json::json!({
                        "type": "function_call_output",
                        "call_id": msg.tool_call_id.as_deref().unwrap_or(""),
                        "output": msg.content.as_deref().unwrap_or("")
                    }));
                }
            }
        }
        input
    }

    fn convert_instructions(messages: &[Message]) -> Option<String> {
        let instructions = messages
            .iter()
            .filter(|msg| msg.role == MessageRole::System)
            .filter_map(|msg| msg.content.as_deref())
            .map(str::trim)
            .filter(|content| !content.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        if instructions.is_empty() {
            None
        } else {
            Some(instructions)
        }
    }

    fn default_instructions() -> &'static str {
        "You are Reformed Agent. Follow the user's instructions exactly."
    }

    fn should_forward_extra_body_key(key: &str) -> bool {
        !crate::provider::is_local_control_key(key)
    }

    /// Convert tool schemas to Responses API function format.
    fn convert_tools(tools: &[ToolSchema]) -> Vec<Value> {
        tools
            .iter()
            .map(|t| {
                serde_json::json!({
                    "type": "function",
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters
                })
            })
            .collect()
    }

    // The arguments are the provider chat methods' request fields plus the
    // stream flag; grouping them would only repackage the trait's arguments.
    #[allow(clippy::too_many_arguments)]
    fn build_body(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        temperature: Option<f64>,
        effective_model: &str,
        extra_body: Option<&Value>,
        stream: bool,
    ) -> Value {
        let mut body = serde_json::json!({
            "model": effective_model,
            "instructions": Self::convert_instructions(messages)
                .unwrap_or_else(|| Self::default_instructions().to_string()),
            "input": Self::convert_input(messages),
        });

        if stream {
            body["stream"] = serde_json::json!(true);
        }
        if let Some(mt) = max_tokens {
            body["max_output_tokens"] = serde_json::json!(mt);
        }
        if let Some(temp) = temperature {
            body["temperature"] = serde_json::json!(temp);
        }
        if !tools.is_empty() {
            body["tools"] = serde_json::json!(Self::convert_tools(tools));
        }
        if let Some(Value::Object(map)) = extra_body {
            for (k, v) in map {
                if !Self::should_forward_extra_body_key(k) {
                    continue;
                }
                body[k] = v.clone();
            }
        }
        if self.uses_chatgpt_codex_backend() {
            body["stream"] = serde_json::json!(true);
            body["store"] = serde_json::json!(false);
        }
        if let Some(model) = body.get("model").and_then(Value::as_str) {
            body["model"] = serde_json::json!(self.effective_wire_model(model));
        }
        body
    }

    /// Parse a Responses API response.
    fn parse_response(json: &Value) -> Result<LlmResponse, AgentError> {
        let mut items = codex_guard::parse_output_items(json);
        let usage = json.get("usage").and_then(responses_usage);
        let model = json
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        let raw_status = json.get("status").and_then(Value::as_str);
        let incomplete_reason = codex_guard::extract_incomplete_reason(json);
        if codex_guard::response_status_is_cut_off(raw_status) || items.has_incomplete_tool {
            items.tool_calls.clear();
        }
        let stop_reason = if items.has_incomplete_tool
            && raw_status.is_none_or(|s| s.eq_ignore_ascii_case("completed"))
        {
            Some("incomplete".to_string())
        } else {
            raw_status.map(|s| codex_guard::map_responses_status(s, incomplete_reason))
        };
        let reasoning_content = codex_guard::reasoning_summary(json);
        let message = Message {
            role: MessageRole::Assistant,
            content: (!items.content_text.is_empty()).then_some(items.content_text),
            tool_calls: (!items.tool_calls.is_empty()).then_some(items.tool_calls),
            tool_call_id: None,
            name: None,
            reasoning_content,
            anthropic_content_blocks: None,
            cache_control: None,
        };
        Ok(LlmResponse {
            message,
            usage,
            model,
            finish_reason: stop_reason,
        })
    }

    fn parse_sse_event_block(event_block: &str) -> Option<(String, Value)> {
        let mut event_type = String::new();
        let mut event_data = String::new();

        for line in event_block.lines() {
            let line = line.trim();
            if let Some(et) = line.strip_prefix("event: ") {
                event_type = et.trim().to_string();
            } else if let Some(d) = line.strip_prefix("data: ") {
                event_data.push_str(d.trim());
            }
        }

        if event_data.is_empty() {
            return None;
        }

        let json: Value = serde_json::from_str(&event_data).ok()?;
        Some((event_type, json))
    }

    fn apply_stream_fallbacks(
        mut parsed: LlmResponse,
        content_text: String,
        effective_model: &str,
    ) -> LlmResponse {
        if parsed.message.content.is_none() && !content_text.is_empty() {
            parsed.message.content = Some(content_text);
        }
        if parsed.model == "unknown" {
            parsed.model = effective_model.to_string();
        }
        parsed
    }

    fn finalize_collected_stream(
        completed_response: Option<Value>,
        incomplete_response: Option<Value>,
        content_text: String,
        effective_model: &str,
        saw_completed: bool,
    ) -> LlmResponse {
        if let Some((response, mut parsed)) = incomplete_response
            .as_ref()
            .and_then(|response| Self::parse_response(response).ok().map(|p| (response, p)))
        {
            parsed.message.tool_calls = None;
            if parsed.finish_reason.is_none() || parsed.finish_reason.as_deref() == Some("stop") {
                let reason = codex_guard::extract_incomplete_reason(response);
                parsed.finish_reason =
                    Some(codex_guard::map_responses_status("incomplete", reason));
            }
            return Self::apply_stream_fallbacks(parsed, content_text, effective_model);
        }
        if let Some(mut parsed) =
            completed_response.and_then(|response| Self::parse_response(&response).ok())
        {
            parsed
                .finish_reason
                .get_or_insert_with(|| "stop".to_string());
            return Self::apply_stream_fallbacks(parsed, content_text, effective_model);
        }
        let finish_reason = if saw_completed { "stop" } else { "incomplete" };
        LlmResponse {
            message: Message {
                role: MessageRole::Assistant,
                content: (!content_text.is_empty()).then_some(content_text),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                reasoning_content: None,
                anthropic_content_blocks: None,
                cache_control: None,
            },
            usage: None,
            model: effective_model.to_string(),
            finish_reason: Some(finish_reason.to_string()),
        }
    }

    async fn collect_streaming_response(
        &self,
        resp: reqwest::Response,
        effective_model: &str,
    ) -> Result<LlmResponse, AgentError> {
        let mut events = SseEvents::open(resp).await?;
        let mut content_text = String::new();
        let mut completed_response: Option<Value> = None;
        let mut incomplete_response: Option<Value> = None;
        let mut saw_completed = false;

        while let Some(event_block) = events.next().await {
            let event_block = event_block?;
            let Some((event_type, json)) = Self::parse_sse_event_block(&event_block) else {
                continue;
            };
            match event_type.as_str() {
                "response.output_text.delta" => {
                    if let Some(delta) = json.get("delta").and_then(|d| d.as_str()) {
                        content_text.push_str(delta);
                    }
                }
                "response.completed" => {
                    saw_completed = true;
                    completed_response = json.get("response").cloned();
                }
                "response.incomplete" => {
                    incomplete_response = Some(json["response"].clone());
                    break;
                }
                "response.failed" => {
                    return Err(AgentError::LlmApi(format!("response failed: {json}")));
                }
                _ => {}
            }
        }
        Ok(Self::finalize_collected_stream(
            completed_response,
            incomplete_response,
            content_text,
            effective_model,
            saw_completed,
        ))
    }
}

#[async_trait]
impl LlmProvider for CodexProvider {
    fn active_credential(&self) -> Option<String> {
        self.replaced_api_key
            .active(self.credential_pool.as_deref(), &self.api_key)
    }

    fn credential_from_oauth_store(&self) -> bool {
        self.credential_from_oauth_store && self.credential_pool.is_none()
    }

    fn replace_credential(&self, credential: &str) -> bool {
        self.replaced_api_key
            .replace(self.credential_pool.as_deref(), credential)
    }

    async fn chat_completion(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        temperature: Option<f64>,
        model: Option<&str>,
        extra_body: Option<&Value>,
    ) -> Result<LlmResponse, AgentError> {
        self.ensure_oauth_endpoint_allowed()?;
        self.check_rate_limit().await;
        let effective_model = self.effective_wire_model(model.unwrap_or(&self.model));
        let api_key = self.effective_api_key();

        let body = self.build_body(
            messages,
            tools,
            max_tokens,
            temperature,
            effective_model.as_str(),
            extra_body,
            false,
        );

        let url = format!("{}/responses", self.base_url.trim_end_matches('/'));

        let resp = self
            .request_builder(&url, &api_key, &body)
            .send()
            .await
            .map_err(|e| {
                AgentError::LlmApi(format!("HTTP request failed: {}", format_reqwest_error(&e)))
            })?;

        self.update_rate_limit(resp.headers());
        mark_if_rate_limited(
            self.credential_pool.as_deref(),
            &api_key,
            resp.status(),
            resp.headers(),
        );

        if !resp.status().is_success() {
            let status = resp.status();
            let body_text = resp
                .text()
                .await
                .unwrap_or_else(|_| "<no body>".to_string());
            return Err(AgentError::LlmApi(format!(
                "API error {status}: {body_text}"
            )));
        }

        if self.uses_chatgpt_codex_backend() {
            return self
                .collect_streaming_response(resp, effective_model.as_str())
                .await;
        }

        let resp_json: Value = resp
            .json()
            .await
            .map_err(|e| AgentError::LlmApi(format!("Failed to parse response: {e}")))?;

        Self::parse_response(&resp_json)
    }

    fn chat_completion_stream(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        temperature: Option<f64>,
        model: Option<&str>,
        extra_body: Option<&Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
        let provider = self.clone();
        let messages = messages.to_vec();
        let tools = tools.to_vec();
        let model = model.map(|s| s.to_string());
        let extra_body = extra_body.cloned();

        async_stream::stream! {
            if let Err(err) = provider.ensure_oauth_endpoint_allowed() {
                yield Err(err);
                return;
            }
            provider.check_rate_limit().await;
            let effective_model = provider.effective_wire_model(model.as_deref().unwrap_or(&provider.model));
            let api_key = provider.effective_api_key();

            let body = provider.build_body(
                &messages,
                &tools,
                max_tokens,
                temperature,
                effective_model.as_str(),
                extra_body.as_ref(),
                true,
            );

            let url = format!("{}/responses", provider.base_url.trim_end_matches('/'));

            let resp = match provider
                .request_builder(&url, &api_key, &body)
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    yield Err(AgentError::LlmApi(format!(
                        "HTTP request failed: {}",
                        format_reqwest_error(&e)
                    )));
                    return;
                }
            };

            provider.update_rate_limit(resp.headers());
            mark_if_rate_limited(provider.credential_pool.as_deref(), &api_key, resp.status(), resp.headers());

            let mut events = match SseEvents::open(resp).await {
                Ok(events) => events,
                Err(e) => {
                    yield Err(e);
                    return;
                }
            };

            let mut tool_buffer = codex_guard::StreamToolCallBuffer::default();
            while let Some(event_block) = events.next().await {
                let event_block = match event_block {
                    Ok(block) => block,
                    Err(e) => {
                        yield Err(e);
                        return;
                    }
                };
                let Some((event_type, json)) = CodexProvider::parse_sse_event_block(&event_block) else {
                    continue;
                };

                match event_type.as_str() {
                    "response.output_text.delta" => {
                        if let Some(delta) = json.get("delta").and_then(|d| d.as_str()) {
                            yield Ok(StreamChunk {
                                delta: Some(StreamDelta {
                                    content: Some(delta.to_string()),
                                    tool_calls: None,
                                    extra: None,
                                }),
                                finish_reason: None,
                                usage: None,
                            });
                        }
                    }
                    "response.output_item.added" | "response.output_item.done" => {
                        tool_buffer.push_output_item(&json);
                    }
                    "response.function_call_arguments.delta" => {
                        tool_buffer.push_arguments_delta(&json);
                    }
                    "response.function_call_arguments.done" => {
                        tool_buffer.finish_arguments(&json);
                    }
                    "response.completed" => {
                        let resp_obj = json.get("response");
                        let (validated_calls, finish_reason) =
                            tool_buffer.finalize_completed(resp_obj);
                        if !validated_calls.is_empty() {
                            yield Ok(StreamChunk {
                                delta: Some(StreamDelta {
                                    content: None,
                                    tool_calls: Some(validated_calls),
                                    extra: None,
                                }),
                                finish_reason: None,
                                usage: None,
                            });
                        }
                        yield Ok(responses_terminal(resp_obj, finish_reason));
                        return;
                    }
                    "response.incomplete" => {
                        let resp_obj = json.get("response");
                        let reason = resp_obj
                            .and_then(codex_guard::extract_incomplete_reason);
                        let mapped = codex_guard::map_responses_status("incomplete", reason);
                        yield Ok(responses_terminal(resp_obj, mapped));
                        return;
                    }
                    "response.failed" => {
                        yield Err(AgentError::LlmApi(format!("response failed: {json}")));
                        return;
                    }
                    _ => {}
                }
            }
            yield Ok(StreamChunk {
                delta: None,
                finish_reason: Some("incomplete".to_string()),
                usage: None,
            });
        }
        .boxed()
    }
}

fn responses_terminal(response: Option<&Value>, reason: String) -> StreamChunk {
    let response = response.unwrap_or(&Value::Null);
    let mut extra = serde_json::Map::new();
    if let Some(model) = response
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|model| !model.is_empty())
    {
        extra.insert("response_model".into(), model.into());
    }
    if let Some(summary) = codex_guard::reasoning_summary(response) {
        extra.insert("thinking".into(), summary.into());
    }
    let delta = (!extra.is_empty()).then_some(StreamDelta {
        content: None,
        tool_calls: None,
        extra: Some(Value::Object(extra)),
    });
    StreamChunk {
        delta,
        finish_reason: Some(reason),
        usage: response.get("usage").and_then(responses_usage),
    }
}

/// Usage from a Responses API `usage` object. Its `input_tokens` includes the
/// `input_tokens_details` counts read from and written to the prompt cache.
fn responses_usage(u: &Value) -> Option<UsageStats> {
    let count = |pointer: &str| u.pointer(pointer).and_then(Value::as_u64);
    let input = count("/input_tokens");
    let output = count("/output_tokens");
    if input.is_none() && output.is_none() {
        return None;
    }
    let (input, output) = (input.unwrap_or(0), output.unwrap_or(0));
    let total_tokens = input.saturating_add(output);
    let cache_read_tokens = count("/input_tokens_details/cached_tokens")
        .unwrap_or(0)
        .min(input);
    let cache_write_tokens = count("/input_tokens_details/cache_write_tokens")
        .unwrap_or(0)
        .min(input - cache_read_tokens);
    Some(UsageStats {
        prompt_tokens: input,
        completion_tokens: output,
        total_tokens,
        estimated_cost: None,
        cache_read_tokens,
        cache_write_tokens,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn codex_benches_a_pooled_key_that_gets_429() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&server)
            .await;
        let pool = Arc::new(CredentialPool::new(vec!["key-a".into(), "key-b".into()]));
        let provider = CodexProvider::new("unused")
            .with_base_url(server.uri())
            .with_credential_pool(pool.clone());

        let messages = [Message::user("Read the fixture")];
        assert!(provider
            .chat_completion(&messages, &[], None, None, None, None)
            .await
            .is_err());
        assert_eq!(pool.get_key(), "key-b");
        assert_eq!(pool.get_key(), "key-b", "the 429 key stays out of rotation");
    }

    #[test]
    fn codex_provider_request_timeout_seconds_configures_client() {
        let provider = CodexProvider::new("sk-test").with_request_timeout_seconds(45.0);

        assert_eq!(
            provider.configured_request_timeout(),
            Some(Duration::from_secs(45))
        );
    }

    #[test]
    fn codex_provider_ignores_invalid_request_timeout_seconds() {
        for value in [
            None,
            Some(0.0),
            Some(-1.0),
            Some(f64::INFINITY),
            Some(f64::NAN),
        ] {
            let provider =
                CodexProvider::new("sk-test").with_optional_request_timeout_seconds(value);
            assert_eq!(provider.configured_request_timeout(), None);
        }
    }

    #[test]
    fn test_convert_input_basic() {
        let messages = vec![
            Message::system("You are helpful"),
            Message::user("Hello"),
            Message::assistant("Hi!"),
        ];
        let input = CodexProvider::convert_input(&messages);
        assert_eq!(
            CodexProvider::convert_instructions(&messages).as_deref(),
            Some("You are helpful")
        );
        assert_eq!(input.len(), 2);
        assert_eq!(input[0]["role"], "user");
        assert_eq!(input[1]["role"], "assistant");
        assert_eq!(input[0]["content"][0]["type"], "input_text");
        assert_eq!(input[0]["content"][0]["text"], "Hello");
        assert_eq!(input[1]["content"][0]["type"], "output_text");
        assert_eq!(input[1]["content"][0]["text"], "Hi!");
    }

    #[test]
    fn test_convert_input_with_tool_calls() {
        let messages = vec![
            Message::user("Read file"),
            Message {
                role: MessageRole::Assistant,
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: "call_1".to_string(),
                    function: FunctionCall {
                        name: "read_file".to_string(),
                        arguments: r#"{"path":"test.txt"}"#.to_string(),
                    },
                    extra_content: None,
                }]),
                tool_call_id: None,
                name: None,
                reasoning_content: None,
                anthropic_content_blocks: None,
                cache_control: None,
            },
            Message::tool_result("call_1", "file contents"),
        ];
        let input = CodexProvider::convert_input(&messages);
        assert_eq!(input.len(), 3);
        assert_eq!(input[1]["type"], "function_call");
        assert_eq!(input[1]["name"], "read_file");
        assert_eq!(input[2]["type"], "function_call_output");
        assert_eq!(input[2]["call_id"], "call_1");
    }

    #[test]
    fn responses_body_keeps_the_cache_tier_control_off_the_wire() {
        let provider = CodexProvider::openai_pro("token", "gpt-5.5");
        let extra_body = serde_json::json!({"prompt_cache_ttl": "1h"});
        let body = provider.build_body(
            &[Message::user("Say ok")],
            &[],
            None,
            None,
            "gpt-5.5",
            Some(&extra_body),
            false,
        );
        assert!(body.get("prompt_cache_ttl").is_none(), "{body}");
    }

    #[test]
    fn openai_pro_body_uses_chatgpt_codex_contract() {
        let provider = CodexProvider::openai_pro("token", "gpt-5.5");
        let messages = vec![Message::system("Be exact"), Message::user("Say ok")];
        let extra_body = serde_json::json!({
            "strict_api": true,
            "strict_tool_calls": true,
            "provider_strict": true,
            "service_tier": "fast"
        });
        let body = provider.build_body(
            &messages,
            &[],
            None,
            None,
            "gpt-5.5",
            Some(&extra_body),
            false,
        );

        assert_eq!(body["model"], "gpt-5.5");
        assert_eq!(body["instructions"], "Be exact");
        assert_eq!(body["stream"], true);
        assert_eq!(body["store"], false);
        assert_eq!(body["service_tier"], "fast");
        assert!(body.get("strict_api").is_none());
        assert!(body.get("strict_tool_calls").is_none());
        assert!(body.get("provider_strict").is_none());
        assert_eq!(body["input"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn openai_pro_dynamic_alias_uses_supported_chatgpt_wire_model() {
        let provider = CodexProvider::openai_pro("token", "dynamic");
        assert_eq!(
            provider.effective_wire_model("dynamic"),
            OPENAI_CODEX_DYNAMIC_WIRE_MODEL
        );
        assert_eq!(
            provider.effective_wire_model("openai:dynamic"),
            OPENAI_CODEX_DYNAMIC_WIRE_MODEL
        );
        assert_eq!(
            provider.effective_wire_model("openai-codex:dynamic"),
            OPENAI_CODEX_DYNAMIC_WIRE_MODEL
        );
        assert_eq!(provider.effective_wire_model("gpt-5.5"), "gpt-5.5");
        assert_eq!(
            provider.effective_wire_model("dynamic-runtime-model"),
            "dynamic-runtime-model"
        );

        let body = provider.build_body(
            &[Message::user("Say ok")],
            &[],
            None,
            None,
            provider.effective_wire_model("dynamic").as_str(),
            None,
            false,
        );

        assert_eq!(body["model"], OPENAI_CODEX_DYNAMIC_WIRE_MODEL);
        assert_eq!(body["stream"], true);
        assert_eq!(body["store"], false);
    }

    #[test]
    fn openai_pro_extra_body_cannot_restore_dynamic_wire_model() {
        let provider = CodexProvider::openai_pro("token", "dynamic");
        let extra_body = serde_json::json!({
            "model": "dynamic",
            "service_tier": "priority"
        });

        let body = provider.build_body(
            &[Message::user("Say ok")],
            &[],
            None,
            None,
            OPENAI_CODEX_DYNAMIC_WIRE_MODEL,
            Some(&extra_body),
            false,
        );

        assert_eq!(body["model"], OPENAI_CODEX_DYNAMIC_WIRE_MODEL);
        assert_eq!(body["service_tier"], "priority");
    }

    #[test]
    fn codex_api_dynamic_alias_stays_literal_outside_chatgpt_backend() {
        let provider = CodexProvider::new("sk-test").with_model("dynamic");

        assert_eq!(provider.effective_wire_model("dynamic"), "dynamic");
    }

    #[test]
    fn openai_pro_request_uses_json_body_and_sse_accept_contract() {
        let token = "token";
        let provider = CodexProvider::openai_pro(token, "gpt-5.5");
        let body = provider.build_body(
            &[Message::user("Say ok")],
            &[],
            None,
            None,
            "gpt-5.5",
            None,
            false,
        );
        let request = provider
            .request_builder(
                &format!("{}/responses", provider.base_url.trim_end_matches('/')),
                token,
                &body,
            )
            .build()
            .expect("request");
        let headers = request.headers();

        assert_eq!(
            headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()),
            Some("application/json")
        );
        assert_eq!(
            headers.get(ACCEPT).and_then(|v| v.to_str().ok()),
            Some("text/event-stream")
        );
        assert_eq!(
            headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()),
            Some("Bearer token")
        );
        assert_eq!(
            headers.get("OpenAI-Beta").and_then(|v| v.to_str().ok()),
            Some(CODEX_RESPONSES_BETA_HEADER)
        );
        assert_eq!(
            headers.get("originator").and_then(|v| v.to_str().ok()),
            Some("codex_cli_rs")
        );
    }

    #[test]
    fn test_parse_response_text() {
        let json = serde_json::json!({
            "output": [
                {
                    "type": "message",
                    "content": [{"type": "output_text", "text": "Hello!"}]
                }
            ],
            "model": "codex-mini-latest",
            "status": "completed",
            "usage": {"input_tokens": 10, "output_tokens": 5}
        });
        let resp = CodexProvider::parse_response(&json).unwrap();
        assert_eq!(resp.message.content.as_deref(), Some("Hello!"));
        assert_eq!(resp.finish_reason.as_deref(), Some("stop"));
    }

    #[test]
    fn responses_usage_distinguishes_measured_zero_from_absent_counts() {
        for (usage, expected) in [
            (serde_json::json!(null), None),
            (
                serde_json::json!({"input_tokens": -1, "output_tokens": "0"}),
                None,
            ),
            (serde_json::json!({"input_tokens": 0}), Some(0)),
            (serde_json::json!({"output_tokens": 3}), Some(3)),
        ] {
            let response = CodexProvider::parse_response(&serde_json::json!({
                "status":"incomplete", "usage":usage
            }))
            .unwrap();
            assert_eq!(response.usage.map(|usage| usage.total_tokens), expected);
        }
    }

    #[test]
    fn responses_usage_counts_cached_prompt_tokens() {
        let json = serde_json::json!({
            "output": [],
            "model": "codex-mini-latest",
            "status": "completed",
            "usage": {"input_tokens": 100, "output_tokens": 5,
                      "input_tokens_details": {"cached_tokens": 80, "cache_write_tokens": 15}}
        });
        let usage = CodexProvider::parse_response(&json).unwrap().usage.unwrap();
        assert_eq!(
            (
                usage.prompt_tokens,
                usage.cache_read_tokens,
                usage.cache_write_tokens
            ),
            (100, 80, 15)
        );
        assert_eq!(usage.total_tokens, 105);

        // Reads and writes are parts of `input_tokens`, so neither exceeds it.
        let clamped = |details: Value| {
            let usage = responses_usage(&serde_json::json!({
                "input_tokens": 10, "output_tokens": 1, "input_tokens_details": details
            }))
            .unwrap();
            (usage.cache_read_tokens, usage.cache_write_tokens)
        };
        assert_eq!(clamped(serde_json::json!({"cached_tokens": 99})), (10, 0));
        assert_eq!(
            clamped(serde_json::json!({"cached_tokens": 4, "cache_write_tokens": 9})),
            (4, 6)
        );
    }

    #[test]
    fn test_parse_response_tool_call() {
        let json = serde_json::json!({
            "output": [
                {
                    "type": "function_call",
                    "call_id": "fc_1",
                    "name": "read_file",
                    "arguments": "{\"path\":\"test.txt\"}"
                }
            ],
            "model": "codex-mini-latest",
            "status": "completed"
        });
        let resp = CodexProvider::parse_response(&json).unwrap();
        let tc = resp.message.tool_calls.as_ref().unwrap();
        assert_eq!(tc.len(), 1);
        assert_eq!(tc[0].id, "fc_1");
        assert_eq!(tc[0].function.name, "read_file");
    }

    #[test]
    fn codex_sends_the_replaced_credential_from_every_clone() {
        let provider = CodexProvider::new("old-token");
        let clone = provider.clone();
        assert!(provider.replace_credential("new-token"));
        assert_eq!(clone.effective_api_key(), "new-token");

        let parsed = CodexProvider::parse_response(&serde_json::json!({
            "model": "codex-mini-latest",
            "status": "completed"
        }))
        .unwrap();
        assert!(parsed.message.content.is_none());
    }

    async fn serve_once(raw_response: &'static [u8]) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = socket.read(&mut buf).await;
            let _ = socket.write_all(raw_response).await;
            let _ = socket.shutdown().await;
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn codex_rate_limit_truncated_error_and_empty_completed_stream() {
        let tracker = Arc::new(RateLimitTracker::new());
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("retry-after", "0.005".parse().unwrap());
        tracker.update_from_headers(&headers);

        let err_url = serve_once(
            b"HTTP/1.1 500 Internal Server Error\r\ntransfer-encoding: chunked\r\n\r\n20\r\npart",
        )
        .await;
        let provider = CodexProvider::new("key")
            .with_base_url(err_url)
            .with_rate_limiter(tracker);
        let err = provider
            .chat_completion(&[Message::user("hi")], &[], None, None, None, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("<no body>"));
        // After the 5ms retry-after elapses, check_rate_limit takes the no-wait path.
        provider.check_rate_limit().await;

        let sse_body = concat!(
            "event: response.completed\n",
            "data: {\"response\":{\"status\":\"completed\",\"output\":[]}}\n\n"
        );
        let sse_raw: &'static [u8] = Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n{}",
                sse_body.len(),
                sse_body
            )
            .into_bytes()
            .into_boxed_slice(),
        );
        let sse_url = serve_once(sse_raw).await;
        let resp = reqwest::get(&sse_url).await.unwrap();
        let streamed = provider
            .collect_streaming_response(resp, "gpt-5")
            .await
            .unwrap();
        assert!(streamed.message.content.is_none());
    }
}

#[cfg(test)]
#[path = "api_bridge/codex_guard_tests.rs"]
mod codex_guard_tests;

#[cfg(test)]
#[path = "api_bridge/codex_guard_identity_tests.rs"]
mod codex_guard_identity_tests;

#[cfg(test)]
#[path = "api_bridge/codex_guard_stream_tests.rs"]
mod codex_guard_stream_tests;

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "api_bridge_coverage_gen.rs"]
mod coverage_gen;

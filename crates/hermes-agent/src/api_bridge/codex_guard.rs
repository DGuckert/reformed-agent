//! Codex OAuth endpoint pinning and Responses API completeness guards.

use serde_json::Value;

/// Returns `true` only for the official HTTPS ChatGPT Codex Responses endpoint
/// (`https://chatgpt.com/backend-api/codex` or subpaths) with default port and
/// no embedded credentials.
pub fn is_official_codex_base_url(base_url: &str) -> bool {
    reqwest::Url::parse(base_url.trim()).is_ok_and(|url| {
        url.scheme() == "https"
            && url
                .host_str()
                .is_some_and(|h| h.eq_ignore_ascii_case("chatgpt.com"))
            && url.port().is_none()
            && url.username().is_empty()
            && url.password().is_none()
            && (url.path() == "/backend-api/codex" || url.path().starts_with("/backend-api/codex/"))
    })
}

/// Returns `true` only for the official HTTPS OpenAI API host
/// (`https://api.openai.com/...`) with default port and no credentials.
pub(crate) fn is_official_openai_api_base_url(base_url: &str) -> bool {
    reqwest::Url::parse(base_url.trim()).is_ok_and(|url| {
        url.scheme() == "https"
            && url
                .host_str()
                .is_some_and(|h| h.eq_ignore_ascii_case("api.openai.com"))
            && url.port().is_none()
            && url.username().is_empty()
            && url.password().is_none()
    })
}

/// Maps a Responses API terminal `status` and optional `incomplete_details.reason`
/// to the normalized finish reason used by the agent loop.
pub(super) fn map_responses_status(status: &str, incomplete_reason: Option<&str>) -> String {
    match status.trim().to_ascii_lowercase().as_str() {
        "completed" => "stop".to_string(),
        "incomplete" => match incomplete_reason.map(str::trim) {
            Some(r) if r.eq_ignore_ascii_case("content_filter") => "content_filter".to_string(),
            Some(r) if r.eq_ignore_ascii_case("max_output_tokens") => "length".to_string(),
            None | Some("") => "length".to_string(),
            Some(_) => "incomplete".to_string(),
        },
        "queued" | "in_progress" => "incomplete".to_string(),
        other => other.to_string(),
    }
}

/// Extracts `incomplete_details.reason` from a Responses API response object.
pub(super) fn extract_incomplete_reason(response: &Value) -> Option<&str> {
    response
        .get("incomplete_details")
        .and_then(|d| d.get("reason"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Returns `true` when an output item carries a non-terminal status.
pub(super) fn item_status_is_incomplete(item: &Value) -> bool {
    item.get("status").and_then(Value::as_str).is_some_and(|s| {
        matches!(
            s.trim().to_ascii_lowercase().as_str(),
            "queued" | "in_progress" | "incomplete"
        )
    })
}

/// Returns `true` only when a `function_call` item is complete and its
/// arguments (when present) parse as valid JSON.
pub(super) fn function_call_item_is_complete(item: &Value) -> bool {
    if item_status_is_incomplete(item) {
        return false;
    }
    let has_name = item
        .get("name")
        .and_then(Value::as_str)
        .is_some_and(|name| !name.trim().is_empty());
    if !has_name {
        return false;
    }
    match item.get("arguments") {
        None => true,
        Some(Value::String(raw)) => serde_json::from_str::<Value>(raw).is_ok(),
        Some(_) => false,
    }
}

/// Extracts human-readable reasoning summary text from a Responses `reasoning` item.
pub(super) fn extract_reasoning_summary(item: &Value) -> Option<String> {
    let summary = item.get("summary").and_then(Value::as_array)?;
    let parts: Vec<&str> = summary
        .iter()
        .filter_map(|entry| entry.get("text").and_then(Value::as_str))
        .filter(|text| !text.is_empty())
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

/// Parsed items from a Responses API `output` array.
pub(super) struct ParsedOutputItems {
    pub content_text: String,
    pub reasoning_parts: Vec<String>,
    pub tool_calls: Vec<hermes_core::ToolCall>,
    pub has_incomplete_tool: bool,
}

/// Parses `output` items from a Responses API body, flagging incomplete tool calls.
pub(super) fn parse_output_items(json: &Value) -> ParsedOutputItems {
    let mut out = ParsedOutputItems {
        content_text: String::new(),
        reasoning_parts: Vec::new(),
        tool_calls: Vec::new(),
        has_incomplete_tool: false,
    };
    let Some(output) = json.get("output").and_then(Value::as_array) else {
        return out;
    };
    for item in output {
        match item.get("type").and_then(Value::as_str).unwrap_or("") {
            "message" => append_message_text(item, &mut out.content_text),
            "reasoning" => {
                if let Some(summary) = extract_reasoning_summary(item) {
                    out.reasoning_parts.push(summary);
                }
            }
            "function_call" => parse_function_call_item(item, &mut out),
            _ => {}
        }
    }
    out
}

fn append_message_text(item: &Value, content_text: &mut String) {
    let Some(content) = item.get("content").and_then(Value::as_array) else {
        return;
    };
    for block in content {
        if let Some(text) = block.get("text").and_then(Value::as_str) {
            content_text.push_str(text);
        }
    }
}

fn parse_function_call_item(item: &Value, out: &mut ParsedOutputItems) {
    if !function_call_item_is_complete(item) {
        out.has_incomplete_tool = true;
        return;
    }
    let id = item
        .get("call_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let name = item
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let arguments = item
        .get("arguments")
        .and_then(Value::as_str)
        .unwrap_or("{}")
        .to_string();
    let extra_content = item.get("extra_content").filter(|v| !v.is_null()).cloned();
    out.tool_calls.push(hermes_core::ToolCall {
        id,
        function: hermes_core::FunctionCall { name, arguments },
        extra_content,
    });
}

/// Returns `true` when a Responses `status` string represents a non-terminal or
/// truncated response that must never execute tool calls.
pub(super) fn response_status_is_cut_off(status: Option<&str>) -> bool {
    status.is_some_and(|s| {
        matches!(
            s.trim().to_ascii_lowercase().as_str(),
            "incomplete" | "in_progress" | "queued" | "failed" | "cancelled"
        )
    })
}

#[derive(Default)]
struct BufferedCall {
    key: Option<String>,
    call_id: Option<String>,
    name: Option<String>,
    arguments: String,
}

/// Buffers streaming Responses API `function_call` fragments until
/// `response.completed`, validating every call through the shared completeness
/// parser before emitting anything downstream.
#[derive(Default)]
pub(super) struct StreamToolCallBuffer {
    calls: Vec<BufferedCall>,
}

impl StreamToolCallBuffer {
    fn slot_mut(&mut self, key: Option<&str>, call_id: Option<&str>) -> &mut BufferedCall {
        let lookup = key.or(call_id);
        let found = lookup
            .and_then(|k| {
                self.calls
                    .iter()
                    .position(|c| c.key.as_deref() == Some(k) || c.call_id.as_deref() == Some(k))
            })
            .or_else(|| (lookup.is_none() && !self.calls.is_empty()).then_some(0));
        let idx = match found {
            Some(i) => i,
            None => {
                self.calls.push(BufferedCall::default());
                self.calls.len() - 1
            }
        };
        let slot = &mut self.calls[idx];
        if let Some(k) = key {
            slot.key.get_or_insert_with(|| k.to_string());
        }
        if let Some(id) = call_id {
            slot.call_id.get_or_insert_with(|| id.to_string());
        }
        slot
    }

    pub(super) fn push_output_item_added(&mut self, json: &Value) {
        let Some(item) = json
            .get("item")
            .filter(|i| i.get("type").and_then(Value::as_str) == Some("function_call"))
        else {
            return;
        };
        let slot = self.slot_mut(
            item.get("id").and_then(Value::as_str),
            item.get("call_id").and_then(Value::as_str),
        );
        if let Some(name) = item.get("name").and_then(Value::as_str) {
            slot.name = Some(name.to_string());
        }
        if let Some(args) = item.get("arguments").and_then(Value::as_str) {
            slot.arguments.push_str(args);
        }
    }

    pub(super) fn push_arguments_delta(&mut self, json: &Value) {
        let slot = self.slot_mut(
            json.get("item_id").and_then(Value::as_str),
            json.get("call_id").and_then(Value::as_str),
        );
        if let Some(name) = json.get("name").and_then(Value::as_str) {
            slot.name = Some(name.to_string());
        }
        if let Some(delta) = json.get("delta").and_then(Value::as_str) {
            slot.arguments.push_str(delta);
        }
    }

    /// Validates buffered or final `response.output` function calls on
    /// `response.completed`, returning `(validated_deltas, finish_reason)`.
    pub(super) fn finalize_completed(
        &mut self,
        response: Option<&Value>,
    ) -> (Vec<hermes_core::ToolCallDelta>, String) {
        let buffered = std::mem::take(&mut self.calls);
        if let Some(resp) = response {
            let raw_status = resp.get("status").and_then(Value::as_str);
            if let Some(status) = raw_status.filter(|s| response_status_is_cut_off(Some(s))) {
                return (
                    Vec::new(),
                    map_responses_status(status, extract_incomplete_reason(resp)),
                );
            }
            if resp.get("output").and_then(Value::as_array).is_some() {
                return finalize_from_output(resp, raw_status);
            }
        }
        finalize_from_buffered(buffered)
    }
}

fn finalize_from_output(
    resp: &Value,
    raw_status: Option<&str>,
) -> (Vec<hermes_core::ToolCallDelta>, String) {
    let items = parse_output_items(resp);
    if items.has_incomplete_tool {
        return (Vec::new(), "incomplete".to_string());
    }
    let finish = raw_status
        .map(|s| map_responses_status(s, extract_incomplete_reason(resp)))
        .unwrap_or_else(|| "stop".to_string());
    let deltas = items
        .tool_calls
        .into_iter()
        .enumerate()
        .map(|(index, tc)| hermes_core::ToolCallDelta {
            index: u32::try_from(index).unwrap_or(u32::MAX),
            id: Some(tc.id),
            function: Some(hermes_core::FunctionCallDelta {
                name: Some(tc.function.name),
                arguments: Some(tc.function.arguments),
            }),
        })
        .collect();
    (deltas, finish)
}

fn finalize_from_buffered(
    buffered: Vec<BufferedCall>,
) -> (Vec<hermes_core::ToolCallDelta>, String) {
    let mut deltas = Vec::with_capacity(buffered.len());
    for (index, call) in buffered.into_iter().enumerate() {
        let synthetic = serde_json::json!({
            "type": "function_call",
            "call_id": call.call_id,
            "name": call.name,
            "arguments": call.arguments,
        });
        if !function_call_item_is_complete(&synthetic) {
            return (Vec::new(), "incomplete".to_string());
        }
        deltas.push(hermes_core::ToolCallDelta {
            index: u32::try_from(index).unwrap_or(u32::MAX),
            id: call.call_id,
            function: Some(hermes_core::FunctionCallDelta {
                name: call.name,
                arguments: Some(call.arguments),
            }),
        });
    }
    (deltas, "stop".to_string())
}

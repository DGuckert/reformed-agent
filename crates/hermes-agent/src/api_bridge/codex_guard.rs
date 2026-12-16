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

fn completed_call(item: &Value) -> Option<hermes_core::ToolCall> {
    if item.get("status").is_some_and(|s| s != "completed") {
        return None;
    }
    let id = item.get("call_id")?.as_str()?;
    let name = item.get("name")?.as_str()?;
    let arguments = item.get("arguments")?.as_str()?;
    if id.trim().is_empty() || name.trim().is_empty() {
        return None;
    }
    serde_json::from_str::<Value>(arguments).ok()?.as_object()?;
    Some(hermes_core::ToolCall {
        id: id.into(),
        function: hermes_core::FunctionCall {
            name: name.into(),
            arguments: arguments.into(),
        },
        extra_content: item.get("extra_content").filter(|v| !v.is_null()).cloned(),
    })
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

/// Both live and collected Responses can carry a summary only in the final output.
pub(super) fn reasoning_summary(response: &Value) -> Option<String> {
    let parts: Vec<_> = response
        .get("output")?
        .as_array()?
        .iter()
        .filter(|item| item["type"] == "reasoning")
        .filter_map(extract_reasoning_summary)
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

/// Parsed items from a Responses API `output` array.
pub(super) struct ParsedOutputItems {
    pub content_text: String,
    pub tool_calls: Vec<hermes_core::ToolCall>,
    pub has_incomplete_tool: bool,
}

/// Parses `output` items from a Responses API body, flagging incomplete tool calls.
pub(super) fn parse_output_items(json: &Value) -> ParsedOutputItems {
    let mut out = ParsedOutputItems {
        content_text: String::new(),
        tool_calls: Vec::new(),
        has_incomplete_tool: false,
    };
    let Some(output) = json.get("output").and_then(Value::as_array) else {
        return out;
    };
    let mut call_ids = std::collections::HashSet::new();
    let mut item_ids = std::collections::HashSet::new();
    for item in output {
        match item.get("type").and_then(Value::as_str).unwrap_or("") {
            "message" => append_message_text(item, &mut out.content_text),
            "function_call" => match completed_call(item) {
                Some(call)
                    if call_ids.insert(&item["call_id"])
                        && item
                            .get("id")
                            .and_then(Value::as_str)
                            .is_none_or(|id| item_ids.insert(id)) =>
                {
                    out.tool_calls.push(call);
                }
                _ => out.has_incomplete_tool = true,
            },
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
    output_index: Option<u64>,
    key: Option<String>,
    call_id: Option<String>,
    name: Option<String>,
    arguments: String,
    status: Option<Value>,
}

impl BufferedCall {
    fn conflicts(&self, key: Option<&str>, call_id: Option<&str>, name: Option<&str>) -> bool {
        let changed = |stored: &Option<String>, incoming: Option<&str>| {
            stored.as_deref().zip(incoming).is_some_and(|(a, b)| a != b)
        };
        changed(&self.key, key) || changed(&self.call_id, call_id) || changed(&self.name, name)
    }

    fn conflicts_with_output(&self, output: &[Value]) -> bool {
        // The index counts all output items, including reasoning and messages.
        let indexed = self
            .output_index
            .and_then(|index| usize::try_from(index).ok())
            .and_then(|index| output.get(index))
            .filter(|item| item["type"] == "function_call");
        // Some final snapshots omit reasoning items. Match the stable IDs
        // when the original position no longer holds a call.
        let item = indexed.or_else(|| {
            output.iter().find(|item| {
                item["type"] == "function_call"
                    && (self.key.as_deref().is_some_and(|id| item["id"] == id)
                        || self
                            .call_id
                            .as_deref()
                            .is_some_and(|id| item["call_id"] == id))
            })
        });
        item.is_some_and(|item| {
            self.conflicts(
                item["id"].as_str(),
                item["call_id"].as_str(),
                item["name"].as_str(),
            )
        })
    }
}

/// Buffers streaming Responses API `function_call` fragments until
/// `response.completed`, validating every call through the shared completeness
/// parser before emitting anything downstream.
#[derive(Default)]
pub(super) struct StreamToolCallBuffer {
    calls: Vec<BufferedCall>,
    identity_conflict: bool,
}

impl StreamToolCallBuffer {
    fn slot_mut(&mut self, event: &Value, item: Option<&Value>) -> &mut BufferedCall {
        let (source, id_field) = item.map_or((event, "item_id"), |item| (item, "id"));
        let key = source.get(id_field).and_then(Value::as_str);
        let call_id = source.get("call_id").and_then(Value::as_str);
        let name = source.get("name").and_then(Value::as_str);
        // The call ID can repeat across different output items. Keep both
        // items until the complete batch has passed duplicate validation.
        let index = event.get("output_index").and_then(Value::as_u64);
        let found = self.calls.iter().position(|slot| {
            if let (Some(a), Some(b)) = (index, slot.output_index) {
                return a == b;
            }
            if let (Some(a), Some(b)) = (key, slot.key.as_deref()) {
                return a == b;
            }
            if let Some(id) = call_id {
                return slot.call_id.as_deref() == Some(id);
            }
            key.is_none() && self.calls.len() == 1
        });
        let idx = match found {
            Some(i) => i,
            None => {
                self.calls.push(BufferedCall::default());
                self.calls.len() - 1
            }
        };
        let slot = &mut self.calls[idx];
        // A later event may fill in a missing identity, but cannot change it.
        self.identity_conflict |= slot.conflicts(key, call_id, name);
        slot.output_index = slot.output_index.or(index);
        if let Some(k) = key {
            slot.key.get_or_insert_with(|| k.to_string());
        }
        if let Some(id) = call_id {
            slot.call_id.get_or_insert_with(|| id.to_string());
        }
        if let Some(name) = name {
            slot.name.get_or_insert_with(|| name.to_owned());
        }
        slot
    }

    pub(super) fn push_output_item(&mut self, json: &Value) {
        let Some(item) = json
            .get("item")
            .filter(|i| i.get("type").and_then(Value::as_str) == Some("function_call"))
        else {
            return;
        };
        let slot = self.slot_mut(json, Some(item));
        // Both added and done contain snapshots. A done item supersedes
        // earlier deltas, including its completion status.
        slot.status = item.get("status").cloned();
        slot.arguments = item["arguments"].as_str().unwrap_or_default().to_owned();
    }

    pub(super) fn finish_arguments(&mut self, json: &Value) {
        let slot = self.slot_mut(json, None);
        slot.arguments = json["arguments"].as_str().unwrap_or_default().to_owned();
    }

    pub(super) fn push_arguments_delta(&mut self, json: &Value) {
        let slot = self.slot_mut(json, None);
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
        let Self {
            calls: buffered,
            identity_conflict,
        } = std::mem::take(self);
        if let Some(resp) = response {
            let raw_status = resp.get("status").and_then(Value::as_str);
            if let Some(status) = raw_status.filter(|s| response_status_is_cut_off(Some(s))) {
                return (
                    Vec::new(),
                    map_responses_status(status, extract_incomplete_reason(resp)),
                );
            }
        }
        if identity_conflict {
            return (Vec::new(), "incomplete".to_string());
        }
        if let Some(resp) = response {
            if let Some(output) = resp.get("output").and_then(Value::as_array) {
                if buffered
                    .iter()
                    .any(|call| call.conflicts_with_output(output))
                {
                    return (Vec::new(), "incomplete".to_string());
                }
                return finalize_from_output(resp, resp.get("status").and_then(Value::as_str));
            }
        }
        let output: Vec<_> = buffered
            .into_iter()
            .map(|call| {
                let mut item = serde_json::json!({
                    "type": "function_call",
                    "id": call.key,
                    "call_id": call.call_id,
                    "name": call.name,
                    "arguments": call.arguments,
                });
                if let Some(status) = call.status {
                    item["status"] = status;
                }
                item
            })
            .collect();
        finalize_from_output(&serde_json::json!({"output": output}), None)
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

use serde_json::Value;

/// Read one saved message using the same rules for selection and both resume commands.
pub fn resume_snapshot_message(item: &Value) -> Option<hermes_core::Message> {
    let role = item
        .get("role")
        .and_then(|v| v.as_str())
        .unwrap_or("user")
        .trim()
        .to_ascii_lowercase();
    let content = item
        .get("content")
        .or_else(|| item.get("text"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let mut message = match role.as_str() {
        "system" => (!content.is_empty()).then(|| hermes_core::Message::system(content)),
        "assistant" => {
            let tool_calls = item.get("tool_calls").and_then(|value| {
                serde_json::from_value::<Vec<hermes_core::ToolCall>>(value.clone()).ok()
            });
            match tool_calls.filter(|calls| !calls.is_empty()) {
                Some(calls) => Some(hermes_core::Message::assistant_with_tool_calls(
                    (!content.is_empty()).then_some(content),
                    calls,
                )),
                None => (!content.is_empty()).then(|| hermes_core::Message::assistant(content)),
            }
        }
        "tool" => {
            let supplied_id = item.get("tool_call_id").and_then(|v| v.as_str());
            let has_text = item
                .get("content")
                .is_some_and(serde_json::Value::is_string);
            (!content.is_empty() || (has_text && supplied_id.is_some_and(|id| !id.is_empty())))
                .then(|| {
                    hermes_core::Message::tool_result(supplied_id.unwrap_or("tool_call"), content)
                })
        }
        _ => (!content.is_empty()).then(|| hermes_core::Message::user(content)),
    }?;
    message.name = item.get("name").and_then(Value::as_str).map(str::to_owned);
    message.reasoning_content = item
        .get("reasoning_content")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some(message)
}

// Only adjacent tool results can complete a turn. Never invent a result for
// a call that was interrupted before its outcome was saved.
#[derive(Default)]
struct SnapshotReplay {
    messages: Vec<hermes_core::Message>,
    pending: Option<(usize, std::collections::HashMap<String, bool>)>,
}

impl SnapshotReplay {
    // Return true as soon as the snapshot contains usable history.
    fn push(&mut self, item: &Value) -> bool {
        let Some(message) = resume_snapshot_message(item) else {
            self.finish_turn();
            return false;
        };
        if message.role == hermes_core::MessageRole::Tool {
            let Some((_, calls)) = self.pending.as_mut() else {
                return false;
            };
            let Some(answered) = item["tool_call_id"]
                .as_str()
                .and_then(|id| calls.get_mut(id))
            else {
                return false;
            };
            if *answered {
                return false;
            }
            *answered = true;
            self.messages.push(message);
            return true;
        }
        self.finish_turn();
        if let Some(calls) = &message.tool_calls {
            let ids = calls
                .iter()
                .filter(|c| !c.id.trim().is_empty())
                .map(|c| (c.id.clone(), false))
                .collect();
            self.pending = Some((self.messages.len(), ids));
        }
        let has_text = message.content.is_some();
        self.messages.push(message);
        has_text
    }

    fn finish_turn(&mut self) {
        let Some((index, mut answered)) = self.pending.take() else {
            return;
        };
        let turn = &mut self.messages[index];
        if let Some(calls) = &mut turn.tool_calls {
            calls.retain(|call| answered.remove(&call.id).unwrap_or(false));
            if calls.is_empty() {
                turn.tool_calls = None;
                if turn.content.is_none() {
                    self.messages.pop();
                }
            }
        }
    }
}

/// Restore only the calls that have a saved result, preserving their original order.
pub fn resume_snapshot_messages(items: &[Value]) -> Vec<hermes_core::Message> {
    let mut replay = SnapshotReplay::default();
    for item in items {
        replay.push(item);
    }
    replay.finish_turn();
    replay.messages
}

// Validate only as far as the first usable message. A startup snapshot may
// contain an empty array, but an array of unusable records is not a session.
pub(super) fn snapshot_has_messages<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<bool, D::Error> {
    struct Messages;
    impl<'de> serde::de::Visitor<'de> for Messages {
        type Value = bool;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an array of session messages")
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<bool, A::Error> {
            let mut replay = SnapshotReplay::default();
            let mut empty = true;
            while let Some(item) = seq.next_element::<Value>()? {
                empty = false;
                if replay.push(&item) {
                    while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                    return Ok(true);
                }
            }
            if empty {
                Ok(false)
            } else {
                Err(serde::de::Error::custom("no usable messages"))
            }
        }
    }
    de.deserialize_seq(Messages)
}

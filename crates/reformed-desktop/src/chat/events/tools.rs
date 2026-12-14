//! A reply's tool calls, as `tool.start` and `tool.complete` report them.

use super::super::types::{ToolCall, ToolOutcome, MAX_TOOL_CALLS};
use super::super::ChatState;

impl ChatState {
    /// Lists call `tool_id` under the admission's reply, or settles it there. Without an
    /// admission the call joins the active reply only if that reply is its turn's: the gateway
    /// names a call `{turn_id}-{n}` and the reply of a turn without an admission is listed under
    /// its `turn_id`. A start for a listed call only fills a missing name or context; no call is
    /// added past the limit.
    pub(super) fn record_tool(
        &mut self,
        admission: Option<String>,
        tool_id: String,
        name: &str,
        context: &str,
        outcome: ToolOutcome,
    ) {
        let turns_call = |turn: &String| {
            let number = tool_id
                .strip_prefix(turn.as_str())
                .and_then(|n| n.strip_prefix('-'));
            number.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        };
        let Some(reply) = admission.or_else(|| self.active_assistant_id.clone().filter(turns_call))
        else {
            return;
        };
        let tool_id = tool_text(&tool_id, 128);
        let tools = &mut self.ensure_assistant_message(&reply).tools;
        match tools.iter().position(|call| call.id == tool_id) {
            // A completion that came first left the start's context (and maybe name) unset.
            Some(at) => {
                let call = &mut tools[at];
                if call.name.is_empty() {
                    call.name = tool_text(name, 64);
                }
                if call.context.is_empty() {
                    call.context = tool_text(context, 200);
                }
                if outcome != ToolOutcome::Running {
                    call.outcome = outcome;
                }
            }
            None if tools.len() < MAX_TOOL_CALLS => tools.push(ToolCall {
                id: tool_id,
                name: tool_text(name, 64),
                context: tool_text(context, 200),
                outcome,
            }),
            None => {}
        }
    }
}

/// A `tool.complete`'s result as stored.
pub(super) fn outcome(result: Result<String, String>) -> ToolOutcome {
    match result {
        Ok(summary) => ToolOutcome::Done(tool_text(&summary, 400)),
        Err(error) => ToolOutcome::Failed(tool_text(&error, 400)),
    }
}

/// Tool text as stored: control characters dropped, then at most `max` characters kept.
fn tool_text(text: &str, max: usize) -> String {
    text.chars().filter(|c| !c.is_control()).take(max).collect()
}

//! A reply's tool calls: a closed line under its transcript row that opens to the list.

use eframe::egui::{CollapsingHeader, Ui};

use crate::chat::{ChatMessage, MessageStatus, ToolOutcome, MAX_TOOL_CALLS};

/// Shows 'Tool calls' with its counts, opening to each call and its result in arrival order.
pub(super) fn list(ui: &mut Ui, msg: &ChatMessage) {
    let streaming = msg.status == MessageStatus::Streaming;
    let running = msg
        .tools
        .iter()
        .filter(|call| call.outcome == ToolOutcome::Running)
        .count();
    let failed = msg
        .tools
        .iter()
        .filter(|call| matches!(call.outcome, ToolOutcome::Failed(_)))
        .count();
    let mut header = if msg.tools.len() >= MAX_TOOL_CALLS {
        format!("Tool calls: first {MAX_TOOL_CALLS}")
    } else {
        format!("Tool calls: {}", msg.tools.len())
    };
    if streaming && running > 0 {
        header.push_str(&format!(", {running} running"));
    }
    if failed > 0 {
        header.push_str(&format!(", {failed} failed"));
    }
    // The header's text changes as calls arrive, so its id comes from the reply's.
    CollapsingHeader::new(header)
        .id_salt(("tool-calls", &msg.id))
        .show(ui, |ui| {
            for call in &msg.tools {
                if call.context.is_empty() {
                    ui.label(call.name.as_str());
                } else {
                    ui.label(format!("{}: {}", call.name, call.context));
                }
                ui.weak(match &call.outcome {
                    ToolOutcome::Running if streaming => "Running".to_owned(),
                    ToolOutcome::Running => "No result reported".to_owned(),
                    ToolOutcome::Done(summary) if summary.is_empty() => "Done".to_owned(),
                    ToolOutcome::Done(summary) => format!("Done: {summary}"),
                    ToolOutcome::Failed(error) => format!("Failed: {error}"),
                });
            }
        });
}

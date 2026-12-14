//! A plain terminal prompt that answers MCP `elicitation/create` requests:
//! it shows which server asks and why, reads each field in turn, and lets
//! the person review the answers before anything is sent.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use hermes_mcp::boundary::is_invisible_or_control;
use hermes_mcp::{
    ElicitationCallback, ElicitationField, ElicitationRequest, ElicitationResponse, FieldKind,
};
use serde_json::{Map, Value};

use crate::terminal_input::{check_open, LineReader};

/// The callback for a session where a person at this terminal can answer,
/// else `None`, so that MCP clients do not declare elicitation.
pub(crate) fn terminal_elicitation_callback(interactive: bool) -> Option<ElicitationCallback> {
    interactive.then(|| prompt_callback(LineReader::stdin(), terminal_output))
}

/// Standard error, unlocked, so no lock on it is held while a prompt waits.
fn terminal_output() -> Box<dyn Write> {
    Box::new(std::io::stderr())
}

/// Marks the request ended when the client stops waiting for it, as on a
/// timeout, so a prompt still open stops instead of reading on.
struct EndOnDrop(Arc<AtomicBool>);

impl Drop for EndOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn prompt_callback(
    input: &'static LineReader,
    output: impl Fn() -> Box<dyn Write> + Clone + Send + Sync + 'static,
) -> ElicitationCallback {
    Arc::new(move |request| {
        let output = output.clone();
        Box::pin(async move {
            let ended = Arc::new(AtomicBool::new(false));
            let _end = EndOnDrop(Arc::clone(&ended));
            tokio::task::spawn_blocking(move || {
                ask(&request, input, &mut *output(), &ended).unwrap_or(ElicitationResponse::Cancel)
            })
            .await
            .unwrap_or(ElicitationResponse::Cancel)
        })
    })
}

enum Reply {
    Line(String),
    Stop(ElicitationResponse),
}

/// Server text on one visible line per line, so it cannot pass itself off
/// as a prompt line, overwrite one or reorder it: no control, invisible or
/// bidirectional characters, and each run of spaces made one space.
fn shown(text: &str) -> String {
    let visible: String = text
        .chars()
        .filter(|&c| !is_invisible_or_control(c))
        .collect();
    visible
        .split('\n')
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n    ")
}

/// A value as shown to the person: each choice's label with the value sent.
fn described(field: &ElicitationField, value: &Value) -> String {
    let (FieldKind::Choice(options) | FieldKind::MultiChoice { options, .. }) = &field.kind else {
        return shown(&value.to_string());
    };
    let picked = match value {
        Value::Array(items) => items.as_slice(),
        single => std::slice::from_ref(single),
    };
    let parts: Vec<String> = picked
        .iter()
        .map(|item| {
            let label = options
                .iter()
                .find(|option| item.as_str() == Some(option.value.as_str()))
                .map_or_else(String::new, |option| format!("{} ", shown(&option.label)));
            format!("{label}({})", shown(&item.to_string()))
        })
        .collect();
    if parts.is_empty() {
        return "(none)".to_string();
    }
    parts.join(", ")
}

/// Write `text` unless the request has ended.
fn say(output: &mut dyn Write, ended: &AtomicBool, text: &str) -> std::io::Result<()> {
    check_open(ended)?;
    output.write_all(text.as_bytes())?;
    output.flush()
}

fn read(input: &LineReader, ended: &AtomicBool) -> std::io::Result<Reply> {
    let line = input.next_line(ended)?;
    Ok(match line.trim() {
        _ if line.is_empty() => Reply::Stop(ElicitationResponse::Cancel),
        "/decline" => Reply::Stop(ElicitationResponse::Decline),
        "/cancel" => Reply::Stop(ElicitationResponse::Cancel),
        _ => Reply::Line(line),
    })
}

fn prompt(field: &ElicitationField) -> String {
    let kind = match &field.kind {
        FieldKind::Text {
            format: Some(format),
            ..
        } => format.name(),
        FieldKind::Text { .. } => "text",
        FieldKind::Number { integer: true, .. } => "whole number",
        FieldKind::Number { .. } => "number",
        FieldKind::Boolean => "yes or no",
        FieldKind::Choice(_) => "pick one by number or name",
        FieldKind::MultiChoice { .. } => "pick any, separated by commas",
    };
    let blank = match (&field.default, field.required) {
        (Some(default), _) => format!("Enter for {}", described(field, default)),
        (None, true) => "required".to_string(),
        (None, false) => "Enter to skip".to_string(),
    };
    let mut text = format!("[mcp] {}", shown(&field.label()));
    if let Some(description) = &field.description {
        text.push_str(&format!(" ({})", shown(description)));
    }
    text.push_str(&format!(" [{kind}; {blank}]"));
    if let FieldKind::Choice(options) | FieldKind::MultiChoice { options, .. } = &field.kind {
        for (number, option) in options.iter().enumerate() {
            text.push_str(&format!("\n    {}. {}", number + 1, shown(&option.label)));
        }
    }
    text + "\n  > "
}

/// Show `request` and read the person's answers, each field in turn, then a
/// review before anything is sent. `/decline`, `/cancel` or the end of
/// input stops at once; once the client gives up on the request, nothing
/// more is shown or read.
fn ask(
    request: &ElicitationRequest,
    input: &LineReader,
    output: &mut dyn Write,
    ended: &AtomicBool,
) -> std::io::Result<ElicitationResponse> {
    say(
        output,
        ended,
        &format!(
            "\n[mcp] The MCP server '{}' asks: {}\n[mcp] Never enter passwords, API keys or other secrets here. Type /decline to refuse or /cancel to dismiss.\n",
            shown(&request.server_name),
            shown(&request.message)
        ),
    )?;
    loop {
        let content = match answers(request, input, output, ended)? {
            Ok(content) => content,
            Err(stop) => return Ok(stop),
        };
        if let Some(response) = review(request, content, input, output, ended)? {
            return Ok(response);
        }
    }
}

/// Read each field's answer, asking again until it fits.
fn answers(
    request: &ElicitationRequest,
    input: &LineReader,
    output: &mut dyn Write,
    ended: &AtomicBool,
) -> std::io::Result<Result<Map<String, Value>, ElicitationResponse>> {
    let mut content = Map::new();
    for field in &request.fields {
        loop {
            say(output, ended, &prompt(field))?;
            let line = match read(input, ended)? {
                Reply::Line(line) => line,
                Reply::Stop(response) => return Ok(Err(response)),
            };
            match field.parse_answer(&line) {
                Ok(Some(value)) => {
                    content.insert(field.name.clone(), value);
                    break;
                }
                Ok(None) => break,
                Err(err) => say(output, ended, &format!("  {}; try again.\n", shown(&err)))?,
            }
        }
    }
    Ok(Ok(content))
}

/// Show the answers and ask whether to send them; `None` to edit them.
fn review(
    request: &ElicitationRequest,
    content: Map<String, Value>,
    input: &LineReader,
    output: &mut dyn Write,
    ended: &AtomicBool,
) -> std::io::Result<Option<ElicitationResponse>> {
    let question = if request.fields.is_empty() {
        "[mcp] Accept this request? [y]es, [n]o or /cancel: "
    } else {
        let mut text = "[mcp] Your answers:\n".to_string();
        for field in &request.fields {
            let value = content
                .get(&field.name)
                .map_or_else(|| "(none)".to_string(), |value| described(field, value));
            text.push_str(&format!("    {}: {value}\n", shown(&field.label())));
        }
        say(output, ended, &text)?;
        "[mcp] Send these answers? [y]es, [e]dit, [n]o or /cancel: "
    };
    loop {
        say(output, ended, question)?;
        let line = match read(input, ended)? {
            Reply::Line(line) => line,
            Reply::Stop(response) => return Ok(Some(response)),
        };
        match line.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => return Ok(Some(ElicitationResponse::Accept(content))),
            "n" | "no" => return Ok(Some(ElicitationResponse::Decline)),
            "e" | "edit" => return Ok(None),
            _ => {}
        }
    }
}

#[cfg(test)]
#[path = "mcp_elicitation_tests.rs"]
mod tests;

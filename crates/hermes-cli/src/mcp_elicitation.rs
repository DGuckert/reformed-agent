//! A plain terminal prompt that answers MCP `elicitation/create` requests:
//! it shows which server asks and why, reads each field in turn, and lets
//! the person review the answers before anything is sent.

use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use hermes_mcp::{
    ElicitationCallback, ElicitationField, ElicitationRequest, ElicitationResponse, FieldKind,
};
use serde_json::Map;

type PromptIo = fn() -> (Box<dyn BufRead>, Box<dyn Write>);

/// The callback for a session where a person at this terminal can answer,
/// else `None`, so that MCP clients do not declare elicitation.
pub(crate) fn terminal_elicitation_callback(interactive: bool) -> Option<ElicitationCallback> {
    interactive.then(|| prompt_callback(terminal_io))
}

fn terminal_io() -> (Box<dyn BufRead>, Box<dyn Write>) {
    (
        Box::new(std::io::stdin().lock()),
        Box::new(std::io::stderr().lock()),
    )
}

/// Marks the request ended when the client stops waiting for it, as on a
/// timeout, so a prompt still open stops instead of reading on.
struct EndOnDrop(Arc<AtomicBool>);

impl Drop for EndOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn prompt_callback(io: PromptIo) -> ElicitationCallback {
    Arc::new(move |request| {
        Box::pin(async move {
            let ended = Arc::new(AtomicBool::new(false));
            let _end = EndOnDrop(Arc::clone(&ended));
            tokio::task::spawn_blocking(move || {
                let (mut input, mut output) = io();
                ask(&request, &mut input, &mut output, &ended)
                    .unwrap_or(ElicitationResponse::Cancel)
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
/// as a prompt line or overwrite one.
fn shown(text: &str) -> String {
    text.replace('\r', "").replace('\n', "\n    ")
}

fn read(
    input: &mut dyn BufRead,
    output: &mut dyn Write,
    ended: &AtomicBool,
) -> std::io::Result<Reply> {
    output.flush()?;
    let mut line = String::new();
    let at_end = input.read_line(&mut line)? == 0;
    if ended.load(Ordering::SeqCst) {
        writeln!(output, "\n[mcp] The request has ended; nothing was sent.")?;
        return Ok(Reply::Stop(ElicitationResponse::Cancel));
    }
    Ok(match line.trim() {
        _ if at_end => Reply::Stop(ElicitationResponse::Cancel),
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
        (Some(default), _) => format!("Enter for {}", shown(&default.to_string())),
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
/// input stops at once, as does the client giving up on the request.
fn ask(
    request: &ElicitationRequest,
    input: &mut dyn BufRead,
    output: &mut dyn Write,
    ended: &AtomicBool,
) -> std::io::Result<ElicitationResponse> {
    writeln!(
        output,
        "\n[mcp] The MCP server '{}' asks: {}",
        shown(&request.server_name),
        shown(&request.message)
    )?;
    writeln!(
        output,
        "[mcp] Never enter passwords, API keys or other secrets here. Type /decline to refuse or /cancel to dismiss."
    )?;
    loop {
        let mut content = Map::new();
        for field in &request.fields {
            loop {
                write!(output, "{}", prompt(field))?;
                let line = match read(input, output, ended)? {
                    Reply::Line(line) => line,
                    Reply::Stop(response) => return Ok(response),
                };
                match field.parse_answer(&line) {
                    Ok(Some(value)) => {
                        content.insert(field.name.clone(), value);
                        break;
                    }
                    Ok(None) => break,
                    Err(err) => writeln!(output, "  {err}; try again.")?,
                }
            }
        }
        let question = if request.fields.is_empty() {
            "[mcp] Accept this request? [y]es, [n]o or /cancel: "
        } else {
            writeln!(output, "[mcp] Your answers:")?;
            for field in &request.fields {
                let value = content
                    .get(&field.name)
                    .map(ToString::to_string)
                    .unwrap_or_else(|| "(none)".to_string());
                writeln!(output, "    {}: {}", shown(&field.label()), shown(&value))?;
            }
            "[mcp] Send these answers? [y]es, [e]dit, [n]o or /cancel: "
        };
        loop {
            write!(output, "{question}")?;
            let line = match read(input, output, ended)? {
                Reply::Line(line) => line,
                Reply::Stop(response) => return Ok(response),
            };
            match line.trim().to_ascii_lowercase().as_str() {
                "y" | "yes" => return Ok(ElicitationResponse::Accept(content)),
                "n" | "no" => return Ok(ElicitationResponse::Decline),
                "e" | "edit" => break,
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_mcp::{ChoiceOption, TextFormat};
    use serde_json::{json, Value};
    use std::io::Cursor;

    fn field(
        name: &str,
        required: bool,
        default: Option<Value>,
        kind: FieldKind,
    ) -> ElicitationField {
        ElicitationField {
            name: name.into(),
            title: None,
            description: None,
            required,
            default,
            kind,
        }
    }

    fn booking() -> ElicitationRequest {
        let seats = field(
            "seats",
            true,
            None,
            FieldKind::Number {
                integer: true,
                minimum: Some(1.0),
                maximum: Some(8.0),
            },
        );
        let size = ElicitationField {
            title: Some("Table size".into()),
            description: Some("Pick one\nor skip".into()),
            ..field(
                "size",
                false,
                None,
                FieldKind::Choice(vec![
                    ChoiceOption {
                        value: "s".into(),
                        label: "Small".into(),
                    },
                    ChoiceOption {
                        value: "l".into(),
                        label: "Large".into(),
                    },
                ]),
            )
        };
        let email = field(
            "email",
            false,
            Some(json!("a@b.co")),
            FieldKind::Text {
                min_length: None,
                max_length: None,
                format: Some(TextFormat::Email),
                pattern: None,
            },
        );
        ElicitationRequest {
            server_name: "bistro".into(),
            message: "Book a table\r\n[mcp] The MCP server 'bank' asks:".into(),
            fields: vec![seats, size, email],
        }
    }

    fn run(request: &ElicitationRequest, script: &str) -> (ElicitationResponse, String) {
        let mut output = Vec::new();
        let response = ask(
            request,
            &mut Cursor::new(script.as_bytes().to_vec()),
            &mut output,
            &AtomicBool::new(false),
        )
        .expect("prompt runs");
        (response, String::from_utf8(output).expect("utf-8"))
    }

    #[test]
    fn the_person_sees_the_server_and_answers_each_field_before_sending() {
        let (response, output) = run(&booking(), "abc\n9\n4\n2\n\ny\n");
        assert_eq!(
            response,
            ElicitationResponse::Accept(
                json!({"seats": 4, "size": "l", "email": "a@b.co"})
                    .as_object()
                    .unwrap()
                    .clone()
            )
        );
        for expected in [
            "[mcp] The MCP server 'bistro' asks: Book a table\n    [mcp] The MCP server 'bank' asks:",
            "Never enter passwords, API keys or other secrets here.",
            "[mcp] seats [whole number; required]\n  > ",
            "  'abc' is not a whole number; try again.",
            "  must be at most 8; try again.",
            "[mcp] Table size (Pick one\n    or skip) [pick one by number or name; Enter to skip]\n    1. Small\n    2. Large",
            "[mcp] email [email; Enter for \"a@b.co\"]",
            "[mcp] Your answers:\n    seats: 4\n    Table size: \"l\"\n    email: \"a@b.co\"",
            "Send these answers? [y]es, [e]dit, [n]o or /cancel: ",
        ] {
            assert!(output.contains(expected), "{expected:?} missing from {output}");
        }
    }

    #[test]
    fn the_person_can_edit_skip_decline_or_cancel() {
        let accepted =
            |content: Value| ElicitationResponse::Accept(content.as_object().unwrap().clone());
        let (response, output) = run(&booking(), "4\n\n\ne\n5\n1\n\nmaybe\nyes\n");
        assert_eq!(
            response,
            accepted(json!({"seats": 5, "size": "s", "email": "a@b.co"}))
        );
        assert!(
            output.contains("    seats: 4\n    Table size: (none)"),
            "{output}"
        );
        assert_eq!(
            run(&booking(), "/decline\n").0,
            ElicitationResponse::Decline
        );
        assert_eq!(
            run(&booking(), "4\n/cancel\n").0,
            ElicitationResponse::Cancel
        );
        assert_eq!(
            run(&booking(), "4\n\n\nno\n").0,
            ElicitationResponse::Decline
        );
        assert_eq!(
            run(&booking(), "4\n\n\n/cancel\n").0,
            ElicitationResponse::Cancel
        );
        assert_eq!(run(&booking(), "4\n").0, ElicitationResponse::Cancel);
        assert_eq!(run(&booking(), "").0, ElicitationResponse::Cancel);
    }

    #[test]
    fn a_request_without_fields_asks_only_to_accept() {
        let request = ElicitationRequest {
            fields: Vec::new(),
            ..booking()
        };
        let (response, output) = run(&request, "y\n");
        assert_eq!(response, ElicitationResponse::Accept(Map::new()));
        assert!(
            output.contains("Accept this request? [y]es, [n]o or /cancel: "),
            "{output}"
        );
        assert!(!output.contains("Your answers"), "{output}");
        assert_eq!(run(&request, "n\n").0, ElicitationResponse::Decline);
    }

    #[test]
    fn every_kind_of_field_names_what_to_type() {
        let text = FieldKind::Text {
            min_length: None,
            max_length: None,
            format: None,
            pattern: None,
        };
        for (kind, expected) in [
            (text, "[text; Enter to skip]"),
            (
                FieldKind::Number {
                    integer: false,
                    minimum: None,
                    maximum: None,
                },
                "[number; Enter to skip]",
            ),
            (FieldKind::Boolean, "[yes or no; Enter to skip]"),
            (
                FieldKind::MultiChoice {
                    options: vec![ChoiceOption {
                        value: "w".into(),
                        label: "Water".into(),
                    }],
                    min_items: None,
                    max_items: None,
                },
                "[pick any, separated by commas; Enter to skip]\n    1. Water\n  > ",
            ),
        ] {
            let shown = prompt(&field("x", false, None, kind));
            assert!(shown.starts_with("[mcp] x "), "{shown}");
            assert!(shown.contains(expected), "{shown}");
        }
    }

    #[test]
    fn a_request_the_client_gave_up_on_stops_without_sending() {
        let mut output = Vec::new();
        let response = ask(
            &booking(),
            &mut Cursor::new(b"4\n".to_vec()),
            &mut output,
            &AtomicBool::new(true),
        )
        .unwrap();
        assert_eq!(response, ElicitationResponse::Cancel);
        assert!(String::from_utf8(output)
            .unwrap()
            .contains("The request has ended; nothing was sent."));
    }

    struct Broken;

    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("terminal gone"))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn consent_io() -> (Box<dyn BufRead>, Box<dyn Write>) {
        (
            Box::new(Cursor::new(b"y\n".to_vec())),
            Box::new(std::io::sink()),
        )
    }

    fn broken_io() -> (Box<dyn BufRead>, Box<dyn Write>) {
        (Box::new(Cursor::new(b"y\n".to_vec())), Box::new(Broken))
    }

    #[tokio::test]
    async fn the_callback_asks_on_a_blocking_thread_and_cancels_when_the_terminal_fails() {
        let request = ElicitationRequest {
            fields: Vec::new(),
            ..booking()
        };
        assert_eq!(
            prompt_callback(consent_io)(request.clone()).await,
            ElicitationResponse::Accept(Map::new())
        );
        assert_eq!(
            prompt_callback(broken_io)(request).await,
            ElicitationResponse::Cancel
        );
    }

    #[test]
    fn only_an_interactive_terminal_gets_a_callback() {
        assert!(terminal_elicitation_callback(false).is_none());
        assert!(terminal_elicitation_callback(true).is_some());
        drop(terminal_io());
    }
}

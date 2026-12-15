use super::*;
use hermes_mcp::{ChoiceOption, TextFormat};
use serde_json::json;
use std::io::{BufRead, Cursor};
use std::sync::mpsc::{channel, Sender};
use std::sync::Mutex;
use std::time::Duration;

fn option(value: &str, label: &str) -> ChoiceOption {
    ChoiceOption {
        value: value.into(),
        label: label.into(),
    }
}

/// A terminal on which the person types `text`.
fn script(text: &str) -> LineReader {
    let mut lines = Cursor::new(text.as_bytes().to_vec());
    LineReader::spawn(move || {
        let mut line = String::new();
        lines.read_line(&mut line).map(|_| line)
    })
}

fn field(name: &str, required: bool, default: Option<Value>, kind: FieldKind) -> ElicitationField {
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
            FieldKind::Choice(vec![option("s", "Small"), option("l", "Large")]),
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

fn run(request: &ElicitationRequest, text: &str) -> (ElicitationResponse, String) {
    let request = request.clone();
    let text = text.to_string();
    let ended = Arc::new(AtomicBool::new(false));
    let worker_ended = Arc::clone(&ended);
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut output = Vec::new();
        let res = ask(&request, &script(&text), &mut output, &worker_ended)
            .map(|response| (response, String::from_utf8(output).expect("utf-8")));
        let _ = tx.send(res);
    });
    match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(res) => res.expect("prompt runs"),
        Err(_) => {
            ended.store(true, Ordering::SeqCst);
            panic!("elicitation prompt did not finish within 5s");
        }
    }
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
        "[mcp] Your answers:\n    seats: 4\n    Table size: Large (\"l\")\n    email: \"a@b.co\"",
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
        run(&booking(), "4\n\n\n/cancel\ny\n").0,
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
                options: vec![option("w", "Water")],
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
fn a_request_that_has_ended_shows_nothing_more() {
    let mut output = Vec::new();
    let ended = AtomicBool::new(true);
    let err = ask(&booking(), &script("4\n"), &mut output, &ended).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
    assert!(output.is_empty(), "{}", String::from_utf8_lossy(&output));
}

#[test]
fn a_typed_number_picks_the_menu_line_and_the_review_names_it() {
    let size = field(
        "size",
        true,
        None,
        FieldKind::Choice(vec![option("2", "Two"), option("1", "One")]),
    );
    let request = ElicitationRequest {
        fields: vec![size],
        ..booking()
    };
    let (response, output) = run(&request, "1\ny\n");
    assert_eq!(
        response,
        ElicitationResponse::Accept(json!({"size": "2"}).as_object().unwrap().clone())
    );
    assert!(output.contains("    size: Two (\"2\")\n"), "{output}");
}

#[test]
fn the_review_names_each_choice_with_the_value_sent() {
    let extras = field(
        "extras",
        false,
        Some(json!(["w"])),
        FieldKind::MultiChoice {
            options: vec![option("b", "Bread"), option("w", "Water")],
            min_items: None,
            max_items: None,
        },
    );
    assert_eq!(
        described(&extras, &json!(["w", "b"])),
        "Water (\"w\"), Bread (\"b\")"
    );
    assert_eq!(described(&extras, &json!([])), "(none)");
    assert_eq!(described(&extras, &json!(["l\u{202E}g"])), "(\"lg\")");
    assert!(prompt(&extras).contains("[pick any, separated by commas; Enter for Water (\"w\")]"));
}

#[test]
fn server_text_is_shown_without_hidden_characters_or_padding() {
    for (text, expected) in [
        ("pay \u{202E}lanigiro", "pay lanigiro"),
        ("a\u{2066}b\u{2067}c\u{2068}d\u{2069}e", "abcde"),
        ("bell\u{0085}\u{009B}31m", "bell31m"),
        ("wide\t\t   gap  ", "wide gap"),
        ("line one\r\n   [mcp] fake", "line one\n    [mcp] fake"),
    ] {
        assert_eq!(shown(text), expected, "{text:?}");
    }
    let mut menu = field(
        "size",
        false,
        Some(json!("l\u{2067}g")),
        FieldKind::Choice(vec![option("l\u{2067}g", "Large\u{009B}")]),
    );
    menu.description = Some("Pick\t\t\t\t\t\t\t\tone".into());
    assert!(
        prompt(&menu).contains("(Pick one) [pick one by number or name; Enter for Large (\"lg\")]"),
        "{}",
        prompt(&menu)
    );
}

#[test]
fn every_failed_answer_is_shown_sanitised() {
    let pattern = field(
        "code",
        true,
        None,
        FieldKind::Text {
            min_length: None,
            max_length: None,
            format: None,
            pattern: Some("^a\u{202E}  b$".into()),
        },
    );
    let request = ElicitationRequest {
        fields: vec![pattern],
        ..booking()
    };
    let (_, output) = run(&request, "x\n");
    assert!(
        output.contains("  does not match the pattern ^a b$; try again.\n"),
        "{output}"
    );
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

#[tokio::test]
async fn the_callback_asks_on_a_blocking_thread_and_cancels_when_the_terminal_fails() {
    let request = ElicitationRequest {
        fields: Vec::new(),
        ..booking()
    };
    let consent: &'static LineReader = Box::leak(Box::new(script("y\n")));
    assert_eq!(
        tokio::time::timeout(
            Duration::from_secs(5),
            prompt_callback(consent, || Box::new(std::io::sink()))(request.clone()),
        )
        .await
        .expect("prompt callback timed out"),
        ElicitationResponse::Accept(Map::new())
    );
    assert_eq!(
        tokio::time::timeout(
            Duration::from_secs(5),
            prompt_callback(consent, || Box::new(Broken))(request),
        )
        .await
        .expect("broken-terminal prompt callback timed out"),
        ElicitationResponse::Cancel
    );
}

/// Output the test can read, which says when the prompt lets it go.
struct Recorder {
    shown: Arc<Mutex<Vec<u8>>>,
    done: Sender<()>,
}

impl Write for Recorder {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.shown.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.done.send(());
    }
}

#[tokio::test]
async fn a_request_dropped_mid_read_frees_the_terminal_and_shows_nothing_more() {
    let (typing, typed) = channel::<&'static str>();
    let input: &'static LineReader = Box::leak(Box::new(LineReader::spawn(move || {
        Ok(typed.recv().unwrap_or_default().to_string())
    })));
    let shown = Arc::new(Mutex::new(Vec::new()));
    let (done, finished) = channel();
    let recorder = Arc::clone(&shown);
    let output = move || -> Box<dyn Write> {
        Box::new(Recorder {
            shown: Arc::clone(&recorder),
            done: done.clone(),
        })
    };
    let text = || String::from_utf8(shown.lock().unwrap().clone()).unwrap();
    let asking = tokio::spawn(prompt_callback(input, output)(booking()));
    let prompt_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !text().ends_with("  > ") {
        assert!(
            tokio::time::Instant::now() < prompt_deadline,
            "prompt never reached '  > ': {}",
            text()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // The client gives up, as on its timeout, dropping the request.
    asking.abort();
    assert!(asking.await.unwrap_err().is_cancelled());
    let (wrote, written) = channel();
    std::thread::spawn(move || {
        let _ = write!(std::io::stderr().lock(), "");
        let _ = wrote.send(());
    });
    written
        .recv_timeout(Duration::from_secs(5))
        .expect("standard error is free while the prompt waits");
    let before = text();
    typing.send("4\n").unwrap();
    finished
        .recv_timeout(Duration::from_secs(5))
        .expect("the prompt stops once its request has ended");
    assert_eq!(text(), before);
}

#[test]
fn an_answer_typed_for_an_ended_request_is_never_the_clarify_answer() {
    use crate::runtime_tool_wiring::ask_clarify;
    use crate::terminal_input::tests::{typed, Shown, WAIT};
    use crate::terminal_input::STALE;
    let (reader, typing, asks) = typed();
    let ended = AtomicBool::new(false);
    let (shows, shown) = channel();
    let reader = &reader;
    std::thread::scope(|scope| {
        let typing = typing;
        let asking = scope.spawn(|| ask(&booking(), reader, &mut std::io::sink(), &ended));
        asks.recv_timeout(WAIT).unwrap();
        // The client gives up whilst the person is still typing the seats.
        ended.store(true, Ordering::SeqCst);
        assert!(asking.join().unwrap().is_err());
        let choices = ["window".to_string()];
        let clarify =
            scope.spawn(move || ask_clarify(reader, &mut Shown(shows), "Which table?", &choices));
        assert_eq!(shown.recv_timeout(WAIT).unwrap(), STALE);
        typing.send("4\n").unwrap();
        let question = shown.recv_timeout(WAIT).unwrap();
        assert!(question.ends_with("[clarify] answer> "), "{question}");
        asks.recv_timeout(WAIT).unwrap();
        typing.send("corner\n").unwrap();
        assert_eq!(clarify.join().unwrap().unwrap(), "corner");
    });
}

#[test]
fn only_an_interactive_terminal_gets_a_callback() {
    assert!(terminal_elicitation_callback(false).is_none());
    assert!(terminal_elicitation_callback(true).is_some());
    drop(terminal_output());
}

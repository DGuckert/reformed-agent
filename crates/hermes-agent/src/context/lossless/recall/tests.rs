use super::*;
use std::path::PathBuf;

use hermes_core::{FunctionCall, ToolCall};

use crate::context::{tool_result_prune, SUMMARY_NAME};

const SESSION: &str = "recall-session";
const STAMP: &str = "20261214T010203Z";
const REFUSED: &str = "Invalid tool parameters: ref is not a context archive of this session";

mod search;

/// A Hermes home with its archive folder made.
fn archive_home() -> (tempfile::TempDir, PathBuf) {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(tool_result_prune::PRUNED_SUBDIR);
    tool_result_prune::create_archive_dir(&dir).unwrap();
    (home, dir)
}

fn body_of(messages: &[Message]) -> String {
    messages
        .iter()
        .map(|m| serde_json::to_string(m).unwrap() + "\n")
        .collect()
}

/// Write `body` as a context archive of `session` stamped `stamp`, named as
/// `write_archive` names one. Returns its ref.
fn put_body(dir: &Path, session: &str, stamp: &str, body: &str) -> String {
    let reference = format!("{stamp}_context_{}.txt", short_hash(body));
    fs::write(
        dir.join(format!("{}{reference}", session_prefix(session))),
        body,
    )
    .unwrap();
    reference
}

fn put(dir: &Path, stamp: &str, messages: &[Message]) -> String {
    put_body(dir, SESSION, stamp, &body_of(messages))
}

/// The result of a call with `arguments`: whether it is an error, its JSON
/// and its text. Every result carries the notice.
fn call(dir: &Path, arguments: Value) -> (bool, Value, String) {
    let result = answer("call-1", &arguments.to_string(), SESSION, dir);
    assert_eq!(result.tool_call_id, "call-1");
    let parsed: Value = serde_json::from_str(&result.content).expect("the result is JSON");
    assert_eq!(parsed["untrusted"], UNTRUSTED);
    (result.is_error, parsed, result.content)
}

fn recalled(dir: &Path, arguments: Value) -> Value {
    let (is_error, parsed, _) = call(dir, arguments);
    assert!(!is_error, "{parsed}");
    parsed
}

fn refusal(dir: &Path, arguments: Value) -> String {
    let (is_error, parsed, _) = call(dir, arguments);
    assert!(is_error, "{parsed}");
    parsed["error"].as_str().expect("an error").to_string()
}

fn numbered(n: usize) -> Vec<Message> {
    (0..n)
        .map(|i| Message::user(format!("message {i}")))
        .collect()
}

fn indices(result: &Value) -> Vec<u64> {
    result["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .map(|m| m["i"].as_u64().expect("an index"))
        .collect()
}

fn tool_call(id: &str, arguments: &str) -> ToolCall {
    ToolCall {
        id: id.into(),
        function: FunctionCall {
            name: "write_file".into(),
            arguments: arguments.into(),
        },
        extra_content: None,
    }
}

#[test]
fn the_schema_offers_paging_by_ref_or_a_query() {
    let schema = schema();
    assert_eq!(schema.name, NAME);
    let properties = schema.parameters.properties.expect("properties");
    assert_eq!(
        properties.keys().collect::<Vec<_>>(),
        ["ref", "offset", "from", "limit", "query"]
    );
    assert_eq!(properties["limit"]["maximum"], 50);
    assert_eq!(schema.parameters.required, Some(Vec::new()));
}

#[test]
fn a_ref_pages_through_its_archive_to_the_end() {
    let (_home, dir) = archive_home();
    let reference = put(&dir, STAMP, &numbered(45));
    let page = |offset: Option<u64>| {
        let mut args = json!({"ref": reference});
        if let Some(offset) = offset {
            args["offset"] = json!(offset);
        }
        recalled(&dir, args)
    };

    let first = page(None);
    assert_eq!(first["ref"], reference.as_str());
    assert_eq!(first["total"], 45);
    assert_eq!(first["offset"], 0);
    assert_eq!(indices(&first), (0..20).collect::<Vec<u64>>());
    assert_eq!(first["messages"][3]["content"], "message 3");
    assert_eq!(first["next_offset"], 20);
    assert!(first.get("note").is_none());

    let second = page(Some(20));
    assert_eq!(indices(&second), (20..40).collect::<Vec<u64>>());
    assert_eq!(second["next_offset"], 40);

    let last = page(Some(40));
    assert_eq!(indices(&last), (40..45).collect::<Vec<u64>>());
    assert_eq!(last["next_offset"], Value::Null);

    let to_the_end = page(Some(25));
    assert_eq!(indices(&to_the_end), (25..45).collect::<Vec<u64>>());
    assert_eq!(to_the_end["next_offset"], Value::Null);

    let past = page(Some(99));
    assert_eq!(past["offset"], 45);
    assert!(indices(&past).is_empty());
    assert_eq!(past["next_offset"], Value::Null);
}

#[test]
fn limit_defaults_to_20_and_is_held_between_1_and_50() {
    let (_home, dir) = archive_home();
    let reference = put(&dir, STAMP, &numbered(60));
    for (limit, shown) in [(50, 50), (51, 50), (49, 49), (1, 1), (0, 1)] {
        let result = recalled(&dir, json!({"ref": reference, "limit": limit}));
        assert_eq!(indices(&result).len(), shown, "limit {limit}");
        assert_eq!(result["next_offset"], shown);
    }
    let unset = recalled(&dir, json!({"ref": reference, "limit": "many"}));
    assert_eq!(indices(&unset).len(), 20);
}

#[test]
fn recalled_messages_keep_their_roles_names_and_tool_fields() {
    let (_home, dir) = archive_home();
    let mut call_with_extra = tool_call("call_7", r#"{"path":"a.txt"}"#);
    call_with_extra.extra_content = Some(json!({"google": {"thought_signature": "sig"}}));
    let calls = vec![call_with_extra, tool_call("call_8", "{}")];
    let mut summary = Message::system("earlier summary");
    summary.name = Some(SUMMARY_NAME.into());
    let messages = vec![
        summary,
        Message::assistant_with_tool_calls(None, calls.clone()),
        Message::tool_result_with_name("call_7", "write_file", "written"),
        Message::user("plain"),
    ];
    let reference = put(&dir, STAMP, &messages);
    let result = recalled(&dir, json!({"ref": reference}));
    let shown = result["messages"].as_array().expect("messages");

    assert_eq!(shown[0]["role"], "system");
    assert_eq!(shown[0]["name"], SUMMARY_NAME);
    assert_eq!(shown[1]["role"], "assistant");
    assert_eq!(shown[1]["content"], Value::Null);
    let back: Vec<ToolCall> = serde_json::from_value(shown[1]["tool_calls"].clone()).unwrap();
    assert_eq!(back, calls);
    assert_eq!(shown[2]["role"], "tool");
    assert_eq!(shown[2]["tool_call_id"], "call_7");
    assert_eq!(shown[2]["name"], "write_file");
    assert_eq!(shown[2]["content"], "written");
    let plain = shown[3].as_object().expect("an object");
    let mut keys: Vec<&str> = plain.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["content", "i", "role"]);
}

#[test]
fn content_and_arguments_are_cut_at_8000_characters_on_a_character_boundary() {
    let (_home, dir) = archive_home();
    let at_cap = format!("{}\u{e9}", "a".repeat(7_999));
    let over = format!("{at_cap}\u{e9}");
    assert_eq!(at_cap.chars().count(), MESSAGE_MAX_CHARS);
    let reference = put(
        &dir,
        STAMP,
        &[
            Message::assistant_with_tool_calls(Some(at_cap.clone()), vec![tool_call("c", &at_cap)]),
            Message::assistant_with_tool_calls(Some(over.clone()), vec![tool_call("c", &over)]),
            Message::assistant_with_tool_calls(Some(over.clone()), vec![tool_call("c", "{}")]),
            Message::assistant_with_tool_calls(None, vec![tool_call("c", &over)]),
        ],
    );
    // Two pages, as all 4 messages together pass the result's size.
    let result = recalled(&dir, json!({"ref": reference, "limit": 2}));
    let rest = recalled(&dir, json!({"ref": reference, "offset": 2}));

    let whole = &result["messages"][0];
    assert_eq!(whole["content"], at_cap.as_str());
    assert_eq!(whole["tool_calls"][0]["arguments"], at_cap.as_str());
    assert!(whole.get("cut").is_none());
    let cut = &result["messages"][1];
    assert_eq!(cut["content"], at_cap.as_str());
    assert_eq!(cut["tool_calls"][0]["arguments"], at_cap.as_str());
    assert_eq!(cut["cut"], true);
    assert_eq!(rest["messages"][0]["cut"], true, "content alone cut");
    assert_eq!(rest["messages"][1]["cut"], true, "arguments alone cut");
    for page in [&result, &rest] {
        assert!(
            page["note"].as_str().is_some_and(
                |n| n.contains("offset=<its i> and from=0") && !n.contains("next_offset")
            )
        );
    }

    let (_home, dir) = archive_home();
    let reference = put(&dir, STAMP, &[Message::user(at_cap.clone())]);
    assert!(recalled(&dir, json!({"ref": reference}))
        .get("note")
        .is_none());
}

/// Five messages of 7,000 characters and a last one of `last` characters.
fn six_messages(last: usize) -> Vec<Message> {
    let mut messages: Vec<Message> = (0..5).map(|_| Message::user("a".repeat(7_000))).collect();
    messages.push(Message::user("b".repeat(last)));
    messages
}

#[test]
fn the_whole_result_is_held_to_40000_characters() {
    let (_home, dir) = archive_home();
    let (_, _, probe) = call(&dir, json!({"ref": put(&dir, STAMP, &six_messages(1_000))}));
    let last = 1_000 + RESULT_MAX_CHARS - probe.chars().count();

    let exact = put(&dir, STAMP, &six_messages(last));
    let (_, fits, text) = call(&dir, json!({"ref": exact}));
    assert_eq!(text.chars().count(), RESULT_MAX_CHARS);
    assert_eq!(indices(&fits), [0, 1, 2, 3, 4, 5]);
    assert_eq!(fits["next_offset"], Value::Null);
    assert!(fits.get("note").is_none());

    let over = put(&dir, STAMP, &six_messages(last + 1));
    let (_, cut, text) = call(&dir, json!({"ref": over}));
    assert!(text.chars().count() <= RESULT_MAX_CHARS);
    assert_eq!(indices(&cut), [0, 1, 2, 3, 4]);
    assert_eq!(cut["next_offset"], 5);
    assert!(cut["note"]
        .as_str()
        .is_some_and(|n| n.contains("next_offset")));
    let rest = recalled(&dir, json!({"ref": over, "offset": 5}));
    assert_eq!(rest["messages"][0]["content"], "b".repeat(last + 1));
}

#[test]
fn a_lone_message_too_large_for_the_result_is_cut_further() {
    let (_home, dir) = archive_home();
    // Each quote is escaped to 2 characters: 6 calls of 8,000 make 96,000.
    let quotes = "\"".repeat(9_000);
    let calls = (0..6)
        .map(|n| tool_call(&format!("call_{n}"), &quotes))
        .collect();
    let reference = put(
        &dir,
        STAMP,
        &[
            Message::assistant_with_tool_calls(None, calls),
            Message::user("next"),
        ],
    );
    let (is_error, result, text) = call(&dir, json!({"ref": reference}));
    assert!(!is_error, "{result}");
    assert!(text.chars().count() <= RESULT_MAX_CHARS);
    assert_eq!(indices(&result), [0]);
    assert_eq!(result["next_offset"], 1);
    let arguments = result["messages"][0]["tool_calls"][5]["arguments"]
        .as_str()
        .expect("arguments");
    assert_eq!(arguments.chars().count(), 2_000);
    assert_eq!(result["messages"][0]["cut"], true);
}

#[test]
fn a_message_too_large_even_when_cut_is_skipped_with_an_error() {
    let (_home, dir) = archive_home();
    let huge_id = "x".repeat(RESULT_MAX_CHARS);
    let reference = put(
        &dir,
        STAMP,
        &[Message::tool_result(huge_id, "r"), Message::user("next")],
    );
    let error = refusal(&dir, json!({"ref": reference}));
    assert_eq!(
        error,
        "Tool execution failed: message 0 is too large to show here; read it with offset 0 \
         and from 0, or continue with offset 1"
    );
    let next = recalled(&dir, json!({"ref": reference, "offset": 1}));
    assert_eq!(indices(&next), [1]);
}

/// An archive body of exactly `bytes` bytes that does not hold "needle".
fn sized(bytes: usize) -> String {
    let overhead = body_of(&[Message::user("")]).len();
    let body = body_of(&[Message::user("z".repeat(bytes - overhead))]);
    assert_eq!(body.len(), bytes);
    body
}

/// Message `i` of `reference` read raw from character 0 on: the slices and
/// the line they make.
fn read_raw(dir: &Path, reference: &str, i: usize) -> (Vec<String>, String) {
    let mut slices: Vec<String> = Vec::new();
    let mut from = Some(0);
    let mut line_chars = None;
    while let Some(at) = from {
        let result = recalled(
            dir,
            json!({"ref": reference, "offset": i, "from": at, "limit": 1}),
        );
        assert_eq!(result["ref"], reference);
        assert_eq!(result["i"], i);
        assert_eq!(result["from"], at);
        let slice = result["raw"].as_str().expect("raw").to_string();
        line_chars = result["line_chars"].as_u64();
        from = result["next_from"].as_u64().map(|n| n as usize);
        if let Some(next) = from {
            assert_eq!(next, at + slice.chars().count());
        }
        slices.push(slice);
    }
    let line = slices.concat();
    assert_eq!(line_chars, Some(line.chars().count() as u64));
    (slices, line)
}

#[test]
fn a_long_message_reads_back_whole_from_raw_slices() {
    let (_home, dir) = archive_home();
    // Characters of the line before the content.
    let before = serde_json::to_string(&Message::user(""))
        .unwrap()
        .chars()
        .count()
        - 2;
    let mut content: Vec<char> = "a".repeat(17_000).chars().collect();
    for at in [7_999, 8_000, 15_999, 16_000] {
        content[at - before] = '\u{e9}';
    }
    let message = Message::user(content.into_iter().collect::<String>());
    let line = serde_json::to_string(&message).unwrap();
    assert_eq!(line.chars().nth(16_000), Some('\u{e9}'));
    let reference = put(&dir, STAMP, &[Message::user("first"), message.clone()]);
    assert_eq!(
        recalled(&dir, json!({"ref": reference}))["messages"][1]["cut"],
        true
    );

    let (slices, whole) = read_raw(&dir, &reference, 1);
    assert_eq!(
        slices.iter().map(|s| s.chars().count()).collect::<Vec<_>>(),
        [8_000, 8_000, line.chars().count() - 16_000]
    );
    assert!(slices[0].ends_with('\u{e9}') && slices[1].starts_with('\u{e9}'));
    assert!(slices[1].ends_with('\u{e9}') && slices[2].starts_with('\u{e9}'));
    assert_eq!(whole, line);
    assert_eq!(serde_json::from_str::<Message>(&whole).unwrap(), message);
}

#[test]
fn oversized_tool_call_arguments_read_back_whole_from_raw_slices() {
    let (_home, dir) = archive_home();
    let arguments = format!(
        "{{\"content\":\"{}\"}}",
        "line \"quoted\"\n\u{fc}".repeat(1_500)
    );
    let message = Message::assistant_with_tool_calls(None, vec![tool_call("call_big", &arguments)]);
    let reference = put(&dir, STAMP, std::slice::from_ref(&message));
    assert_eq!(
        recalled(&dir, json!({"ref": reference}))["messages"][0]["cut"],
        true
    );

    let (slices, whole) = read_raw(&dir, &reference, 0);
    assert!(slices.len() >= 3);
    assert_eq!(serde_json::from_str::<Message>(&whole).unwrap(), message);
}

#[test]
fn from_reads_one_message_of_a_ref_and_stays_within_its_line() {
    let (_home, dir) = archive_home();
    let message = Message::user("short");
    let line_chars = serde_json::to_string(&message).unwrap().chars().count();
    let reference = put(&dir, STAMP, &[message]);

    for arguments in [json!({"query": "short", "from": 0}), json!({"from": 0})] {
        assert!(refusal(&dir, arguments).ends_with("from goes only with ref"));
    }
    for from in [json!(-1), json!("0"), json!(1.5)] {
        assert_eq!(
            refusal(&dir, json!({"ref": reference, "from": from})),
            "Invalid tool parameters: from must be a whole number"
        );
    }
    assert_eq!(
        refusal(&dir, json!({"ref": reference, "from": line_chars})),
        format!(
            "Invalid tool parameters: from {line_chars} is past the end of message 0 \
             ({line_chars} characters)"
        )
    );
    let last = recalled(&dir, json!({"ref": reference, "from": line_chars - 1}));
    assert_eq!(last["raw"], "}");
    assert_eq!(last["line_chars"], line_chars);
    assert_eq!(last["next_from"], Value::Null);
    assert_eq!(
        refusal(&dir, json!({"ref": reference, "offset": 1, "from": 0})),
        "Invalid tool parameters: offset 1 is past the last message"
    );
    assert_eq!(
        recalled(&dir, json!({"ref": reference, "from": null}))["total"],
        1
    );

    let prefix = session_prefix(SESSION);
    fs::write(dir.join(format!("{prefix}{reference}")), "not valid json\n").unwrap();
    let corrupt = refusal(&dir, json!({"ref": reference, "offset": 0, "from": 0}));
    assert!(
        corrupt.contains("the archive has an unreadable line"),
        "{corrupt}"
    );
}

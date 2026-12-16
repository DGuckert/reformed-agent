use super::codex_guard;
use serde_json::json;

#[test]
fn distinct_output_indices_cannot_hide_a_duplicate_call_id() {
    let mut buffer = codex_guard::StreamToolCallBuffer::default();
    for (index, name) in [(0, "first"), (1, "second")] {
        buffer.push_output_item(&json!({"output_index":index, "item":{
            "type":"function_call", "call_id":"same", "name":name,
            "status":"completed", "arguments":"{}"
        }}));
    }
    let (calls, reason) = buffer.finalize_completed(Some(&json!({"status":"completed"})));
    assert!(calls.is_empty());
    assert_eq!(reason, "incomplete");
}

#[test]
fn output_index_joins_the_right_argument_events_without_item_ids() {
    let mut buffer = codex_guard::StreamToolCallBuffer::default();
    for (index, name) in [(2, "first"), (6, "second")] {
        buffer.push_output_item(&json!({"output_index":index, "item":{
            "type":"function_call", "call_id":name, "name":name
        }}));
    }
    buffer.push_arguments_delta(&json!({"output_index":6, "delta":"{\"b\":2}"}));
    buffer.finish_arguments(&json!({"output_index":2, "arguments":"{\"a\":1}"}));
    let (calls, reason) = buffer.finalize_completed(None);
    assert_eq!(reason, "stop");
    assert_eq!(calls.len(), 2);
    for (call, expected) in calls.iter().zip([r#"{"a":1}"#, r#"{"b":2}"#]) {
        assert_eq!(
            call.function.as_ref().unwrap().arguments.as_deref(),
            Some(expected)
        );
    }
}

#[test]
fn only_one_unambiguous_call_can_take_arguments_without_a_call_id() {
    for (count, item_id) in [(1, None), (2, None), (1, Some("unmatched"))] {
        let mut buffer = codex_guard::StreamToolCallBuffer::default();
        for n in 0..count {
            buffer.push_output_item(&json!({"item":{
                "type":"function_call", "call_id":format!("call-{n}"),
                "name":"echo", "arguments":"{}"
            }}));
        }
        buffer.finish_arguments(&json!({"item_id":item_id, "arguments":"{\"value\":1}"}));
        let (calls, reason) = buffer.finalize_completed(None);
        if count == 1 && item_id.is_none() {
            assert_eq!(reason, "stop");
            assert_eq!(calls.len(), 1);
            assert_eq!(
                calls[0].function.as_ref().unwrap().arguments.as_deref(),
                Some(r#"{"value":1}"#)
            );
        } else {
            assert!(calls.is_empty());
            assert_eq!(reason, "incomplete");
        }
    }
}

#[test]
fn conflicting_stream_identities_cannot_overwrite_a_buffered_call() {
    for (index, item_id, call_id, next_name) in [
        // A changed name must not mask a failure to check either identifier.
        (Some(3), "two", "a", "first"),
        (Some(3), "one", "b", "first"),
        (None, "one", "b", "first"),
        (Some(3), "two", "a", "second"),
        (Some(3), "one", "b", "second"),
        (None, "one", "b", "second"),
    ] {
        let mut buffer = codex_guard::StreamToolCallBuffer::default();
        for (id, call, name) in [("one", "a", "first"), (item_id, call_id, next_name)] {
            buffer.push_output_item(&json!({"output_index":index, "item":{
                "type":"function_call", "id":id, "call_id":call, "name":name,
                "status":"completed", "arguments":"{}"
            }}));
        }
        let (calls, reason) = buffer.finalize_completed(None);
        assert!(calls.is_empty(), "{index:?} {item_id} {call_id}");
        assert_eq!(reason, "incomplete");

        // A new response may supply the missing IDs when the item completes.
        buffer.push_output_item(&json!({"output_index":3, "item":{
            "type":"function_call", "status":"in_progress", "arguments":"{"
        }}));
        buffer.push_output_item(&json!({"output_index":3, "item":{
            "type":"function_call", "id":"one", "call_id":"a", "name":"echo",
            "status":"completed", "arguments":"{}"
        }}));
        let (calls, reason) = buffer.finalize_completed(None);
        assert_eq!(reason, "stop");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id.as_deref(), Some("a"));
    }
}

#[test]
fn a_stream_item_id_cannot_recur_at_a_second_index() {
    let mut buffer = codex_guard::StreamToolCallBuffer::default();
    let mut output = Vec::new();
    for (index, call_id) in [(0, "a"), (1, "b")] {
        let item = json!({
            "type":"function_call", "id":"one", "call_id":call_id, "name":"echo",
            "status":"completed", "arguments":"{}"
        });
        buffer.push_output_item(&json!({"output_index":index, "item":item}));
        output.push(item);
    }
    let (calls, reason) = buffer.finalize_completed(None);
    assert!(calls.is_empty());
    assert_eq!(reason, "incomplete");
    let (calls, reason) = buffer.finalize_completed(Some(&json!({"output":output})));
    assert!(calls.is_empty());
    assert_eq!(reason, "incomplete");
}

#[test]
fn a_stream_call_cannot_change_its_name() {
    let mut buffer = codex_guard::StreamToolCallBuffer::default();
    for name in ["first", "second"] {
        buffer.push_output_item(&json!({"output_index":0, "item":{
            "type":"function_call", "id":"one", "call_id":"a", "name":name,
            "status":"completed", "arguments":"{}"
        }}));
    }
    let (calls, reason) = buffer.finalize_completed(None);
    assert!(calls.is_empty());
    assert_eq!(reason, "incomplete");
}

#[test]
fn nameless_snapshots_preserve_the_first_supplied_name() {
    for next in [None, Some("first"), Some("second")] {
        let mut buf = codex_guard::StreamToolCallBuffer::default();
        buf.push_output_item(&json!({"item": {
            "type":"function_call","id":"one","call_id":"a","name":"first"
        }}));
        buf.push_output_item(&json!({"item": {
            "type":"function_call","id":"one","call_id":"a","arguments":"{}"
        }}));
        buf.push_arguments_delta(&json!({"item_id":"one","name":next,"delta":""}));
        let (calls, reason) = buf.finalize_completed(None);
        if next == Some("second") {
            assert!(calls.is_empty());
            assert_eq!(reason, "incomplete");
        } else {
            assert_eq!(reason, "stop");
            assert_eq!(
                calls[0].function.as_ref().unwrap().name.as_deref(),
                Some("first")
            );
        }
    }
}

#[test]
fn terminal_arguments_cannot_override_a_conflicting_call_identity() {
    let item =
        json!({"type":"function_call","id":"one","call_id":"a","name":"first","arguments":"{"});
    for (event_name, final_name) in [
        ("second", "second"),
        ("first", "second"),
        ("first", "first"),
    ] {
        let mut buf = codex_guard::StreamToolCallBuffer::default();
        buf.push_output_item(&json!({"output_index":0,"item":item}));
        buf.finish_arguments(&json!({"item_id":"one","name":event_name,"arguments":"{}"}));
        let mut output = item.clone();
        output["name"] = json!(final_name);
        output["arguments"] = json!("{\"n\":1}");
        let (calls, reason) =
            buf.finalize_completed(Some(&json!({"status":"completed","output":[output]})));
        if final_name == "first" {
            assert_eq!(reason, "stop");
            assert_eq!(calls.len(), 1);
            assert_eq!(
                calls[0].function.as_ref().unwrap().arguments.as_deref(),
                Some(r#"{"n":1}"#)
            );
        } else {
            assert!(calls.is_empty(), "unexpected call after {event_name}");
            assert_eq!(reason, "incomplete");
        }
    }
}

#[test]
fn terminal_output_checks_item_and_call_ids_with_or_without_an_index() {
    let item =
        json!({"type":"function_call","id":"one","call_id":"a","name":"first","arguments":"{}"});
    for index in [Some(1), None] {
        for (key, call, expected) in [("one", "a", true), ("two", "a", false), ("one", "b", false)]
        {
            let mut buf = codex_guard::StreamToolCallBuffer::default();
            buf.push_output_item(&json!({"output_index":index,"item":item}));
            let mut output = item.clone();
            output["id"] = json!(key);
            output["call_id"] = json!(call);
            let terminal = json!({"output":[{"type":"reasoning"},output]});
            let (calls, reason) = buf.finalize_completed(Some(&terminal));
            assert_eq!(calls.len(), usize::from(expected));
            assert_eq!(reason, if expected { "stop" } else { "incomplete" });
        }
    }
}

#[test]
fn a_compacted_terminal_output_cannot_relabel_an_identified_call() {
    for name in ["first", "second"] {
        let mut buf = codex_guard::StreamToolCallBuffer::default();
        buf.push_output_item(&json!({"output_index":1,"item":{
            "type":"function_call","id":"one","call_id":"a","name":"first"
        }}));
        // The terminal snapshot omitted the preceding reasoning item.
        let terminal = json!({"output":[{
            "type":"function_call","id":"one","call_id":"a","name":name,"arguments":"{}"
        }]});
        let (calls, reason) = buf.finalize_completed(Some(&terminal));
        if name == "first" {
            assert_eq!(reason, "stop");
            assert_eq!(calls.len(), 1);
        } else {
            assert_eq!(reason, "incomplete");
            assert!(calls.is_empty());
        }
    }
}

#[test]
fn a_terminal_message_cannot_supply_a_function_identity() {
    let mut buf = codex_guard::StreamToolCallBuffer::default();
    buf.push_output_item(&json!({"output_index":0,"item":{
        "type":"function_call","id":"one","call_id":"a","name":"first"
    }}));
    let response = json!({"output":[
        {"type":"message","id":"one","content":[]},
        {"type":"function_call","id":"one","call_id":"a","name":"second","arguments":"{}"}
    ]});
    let (calls, reason) = buf.finalize_completed(Some(&response));
    assert!(calls.is_empty());
    assert_eq!(reason, "incomplete");

    buf.push_output_item(&json!({"item":{
        "type":"function_call","id":"one","call_id":"a","name":"first"
    }}));
    let (calls, reason) = buf.finalize_completed(Some(&json!({"output":[
        {"type":"message","id":"one","name":"other","content":[]}
    ]})));
    assert!(calls.is_empty());
    assert_eq!(reason, "stop");
}

#[test]
fn failed_identity_check_keeps_cutoff_reason_and_clears_the_buffer() {
    let mut buf = codex_guard::StreamToolCallBuffer::default();
    for name in ["first", "second"] {
        buf.push_output_item(&json!({"output_index":0,"item":{
            "type":"function_call","id":"one","call_id":"a","name":name,"arguments":"{}"
        }}));
    }
    let response = json!({"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[]});
    let (calls, reason) = buf.finalize_completed(Some(&response));
    assert!(calls.is_empty());
    assert_eq!(reason, "length");
    let (calls, reason) = buf.finalize_completed(None);
    assert!(calls.is_empty());
    assert_eq!(reason, "stop");
}

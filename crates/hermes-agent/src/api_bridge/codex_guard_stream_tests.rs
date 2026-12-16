use std::sync::atomic::{AtomicUsize, Ordering};

use futures::StreamExt;
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::agent_loop::{AgentConfig, AgentLoop, ToolRegistry};

const STREAM_TOOL_PREFIX: &str = concat!(
    "event: response.output_item.added\ndata: {\"item\":{\"type\":\"message\"}}\n\n",
    "event: response.output_item.added\ndata: {\"item\":{\"type\":\"function_call\",",
    "\"id\":\"fc_1\",\"call_id\":\"c1\",\"name\":\"run_cmd\",\"arguments\":\"{\\\"cmd\\\":\"}}\n\n",
    "event: response.function_call_arguments.delta\ndata: {\"item_id\":\"fc_1\",",
    "\"delta\":\"\\\"ok\\\"}\"}\n\n"
);

async fn mount_sse(server: &MockServer, ep: &str, body: String) {
    Mock::given(method("POST"))
        .and(path(format!("{ep}/responses")))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
        .mount(server)
        .await;
}

async fn mount_truncated_stream_cases(server: &MockServer) {
    mount_sse(
        server,
        "/s-inc",
        format!("{STREAM_TOOL_PREFIX}event: response.incomplete\ndata: {{\"response\":{{\"status\":\"incomplete\",\"incomplete_details\":{{\"reason\":\"content_filter\"}}}}}}\n\n"),
    )
    .await;
    mount_sse(server, "/s-eof", STREAM_TOOL_PREFIX.to_string()).await;
    let pending = json!({"item":{
        "id":"one", "call_id":"c1", "name":"run_cmd", "type":"function_call",
        "status":"in_progress", "arguments":"{}"
    }});
    let args = json!({"item_id":"one","arguments":"{}"});
    mount_sse(
        server,
        "/s-pending",
        format!("event: response.output_item.added\ndata: {pending}\n\nevent: response.function_call_arguments.done\ndata: {args}\n\nevent: response.completed\ndata: {{\"response\":{{\"status\":\"completed\"}}}}\n\n"),
    )
    .await;
    mount_sse(
        server,
        "/s-fail",
        format!("{STREAM_TOOL_PREFIX}event: response.failed\ndata: {{\"error\":\"boom\"}}\n\n"),
    )
    .await;
    mount_sse(
        server,
        "/s-cut",
        format!("{STREAM_TOOL_PREFIX}event: response.completed\ndata: {{\"response\":{{\"status\":\"completed\",\"output\":[{{\"type\":\"function_call\",\"status\":\"in_progress\",\"call_id\":\"c1\",\"name\":\"run_cmd\",\"arguments\":\"{{\\\"cmd\\\":\"}}]}}}}\n\n"),
    )
    .await;
    mount_sse(
        server,
        "/s-cut-status",
        format!("{STREAM_TOOL_PREFIX}event: response.completed\ndata: {{\"response\":{{\"status\":\"incomplete\",\"incomplete_details\":{{\"reason\":\"max_output_tokens\"}}}}}}\n\n"),
    )
    .await;
    mount_sse(
        server,
        "/s-bad-delta",
        concat!(
            "event: response.function_call_arguments.delta\ndata: {\"call_id\":\"c2\",\"name\":\"run_cmd\",\"delta\":\"{\\\"cmd\\\":\"}\n\n",
            "event: response.function_call_arguments.delta\ndata: {\"delta\":\"unterminated\"}\n\n",
            "event: response.completed\ndata: {\"response\":{}}\n\n"
        )
        .to_string(),
    )
    .await;
}

async fn mount_valid_stream_case(server: &MockServer) {
    let done = json!({"item":{
        "id":"fc_1", "call_id":"c1", "name":"run_cmd", "type":"function_call",
        "status":"completed", "arguments":"{}"
    }});
    Mock::given(method("POST"))
        .and(path("/s-ok/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            format!("{STREAM_TOOL_PREFIX}event: response.output_item.done\ndata: {done}\n\nevent: response.completed\ndata: {{\"response\":{{\"status\":\"completed\"}}}}\n\n"),
            "text/event-stream",
        ))
        .up_to_n_times(1)
        .mount(server)
        .await;
    mount_sse(
        server,
        "/s-ok",
        "event: response.output_text.delta\ndata: {\"delta\":\"done\"}\n\nevent: response.completed\ndata: {\"response\":{\"status\":\"completed\",\"output\":[]}}\n\n".to_string(),
    )
    .await;
}

#[tokio::test]
async fn streaming_truncation_and_incomplete_completed_never_execute_tools() {
    let server = MockServer::start().await;
    mount_truncated_stream_cases(&server).await;
    mount_valid_stream_case(&server).await;

    let exec_count = Arc::new(AtomicUsize::new(0));
    let mut registry = ToolRegistry::new();
    let count_ref = Arc::clone(&exec_count);
    registry.register(
        "run_cmd",
        serde_json::from_value(json!({
            "name": "run_cmd",
            "description": "test tool",
            "parameters": {"type": "object"}
        }))
        .expect("tool schema"),
        Arc::new(move |_| {
            count_ref.fetch_add(1, Ordering::SeqCst);
            Ok("executed".to_string())
        }),
    );
    let registry = Arc::new(registry);

    for ep in [
        "/s-inc",
        "/s-eof",
        "/s-pending",
        "/s-fail",
        "/s-cut",
        "/s-cut-status",
        "/s-bad-delta",
    ] {
        let provider = Arc::new(
            CodexProvider::openai_pro("tok", "gpt-5.5")
                .with_base_url(format!("{}{ep}", server.uri())),
        );
        let loop_runner = AgentLoop::new(AgentConfig::default(), Arc::clone(&registry), provider);
        let _ = loop_runner
            .run_stream(vec![Message::user("hi")], None, Some(Box::new(|_| {})))
            .await;
        assert_eq!(exec_count.load(Ordering::SeqCst), 0, "{ep} ran a tool");
    }

    let ok_provider = Arc::new(
        CodexProvider::openai_pro("tok", "gpt-5.5").with_base_url(format!("{}/s-ok", server.uri())),
    );
    let ok_loop = AgentLoop::new(AgentConfig::default(), registry, ok_provider);
    let ok_res = ok_loop
        .run_stream(vec![Message::user("hi")], None, Some(Box::new(|_| {})))
        .await
        .expect("valid stream runs tool and completes");
    assert_eq!(exec_count.load(Ordering::SeqCst), 1);
    assert!(ok_res.finished_naturally);
}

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
fn malformed_call_rejects_the_whole_batch() {
    let valid = json!({"type":"function_call", "call_id":"good", "name":"echo", "arguments":"{}"});
    for bad in [
        json!({"type":"function_call", "call_id":"good", "name":"other", "arguments":"{}"}),
        json!({"type":"function_call", "name":"echo", "arguments":"{}"}),
        json!({"type":"function_call", "call_id":"  ", "name":"echo", "arguments":"{}"}),
        json!({"type":"function_call", "call_id":"b", "arguments":"{}"}),
        json!({"type":"function_call", "call_id":"b", "name":"echo", "arguments":"[]"}),
        json!({"type":"function_call", "call_id":"b", "name":"echo", "status":"completed", "arguments":"{bad}"}),
        json!({"type":"function_call", "call_id":"b", "name":"echo", "arguments":"{}", "status":"failed"}),
    ] {
        let response = json!({
            "status": "completed", "output": [valid, bad]
        });
        let parsed = CodexProvider::parse_response(&response).unwrap();
        assert_eq!(parsed.finish_reason.as_deref(), Some("incomplete"));
        assert!(parsed.message.tool_calls.is_none());
        let (calls, finish) =
            codex_guard::StreamToolCallBuffer::default().finalize_completed(Some(&response));
        assert!(calls.is_empty());
        assert_eq!(finish, "incomplete");
    }
}

#[tokio::test]
async fn truncated_text_never_becomes_a_tool_call_in_either_loop() {
    let server = MockServer::start().await;
    let text =
        r#"Partial reply. <tool_call name="echo"><argument name="text">hi</argument></tool_call>"#;
    let delta = json!({"delta":text});
    for (endpoint, reason) in [
        ("cut", "max_output_tokens"),
        ("filtered", "content_filter"),
        ("other", "other"),
    ] {
        let response =
            json!({"response":{"status":"incomplete","incomplete_details":{"reason":reason}}});
        mount_sse(&server, &format!("/{endpoint}"), format!(
            "event: response.output_text.delta\ndata: {delta}\n\nevent: response.incomplete\ndata: {response}\n\n"
        )).await;
        for streaming in [false, true] {
            let provider = CodexProvider::openai_pro("fixture", "test")
                .with_base_url(format!("{}/{endpoint}", server.uri()));
            let mut registry = ToolRegistry::new();
            registry.register(
                "echo",
                serde_json::from_value(
                    json!({"name":"echo","description":"fixture","parameters":{"type":"object"}}),
                )
                .unwrap(),
                Arc::new(|_| panic!("partial reply dispatched a tool")),
            );
            let config = AgentConfig {
                max_turns: 2,
                skip_memory: true,
                skip_context_files: true,
                ..Default::default()
            };
            let agent = AgentLoop::new(config, Arc::new(registry), Arc::new(provider));
            let input = vec![Message::user("test")];
            let result = if streaming {
                agent.run_stream(input, None, Some(Box::new(|_| {}))).await
            } else {
                agent.run(input, None).await
            }
            .unwrap();
            assert!(result
                .messages
                .iter()
                .any(|m| m.content.as_deref() == Some(text)));
            assert!(result
                .messages
                .iter()
                .all(|m| m.tool_calls.is_none() && m.role != MessageRole::Tool));
        }
    }
}

#[test]
fn final_arguments_alone_cannot_finish_an_in_progress_item() {
    let mut buffer = codex_guard::StreamToolCallBuffer::default();
    let mut item = json!({
        "type": "function_call", "id": "one", "call_id": "call",
        "name": "echo", "status": "in_progress", "arguments": "{}"
    });
    for complete in [false, true] {
        buffer.push_output_item(&json!({"item": item}));
        buffer.finish_arguments(&json!({"item_id": "one", "arguments": "{\"x\":1}"}));
        if complete {
            item["status"] = json!("completed");
            item["arguments"] = json!("{\"x\":2}");
            buffer.push_output_item(&json!({"item": item}));
        }
        let (calls, reason) = buffer.finalize_completed(Some(&json!({"status":"completed"})));
        if complete {
            assert_eq!(reason, "stop");
            assert_eq!(calls.len(), 1);
            assert_eq!(
                calls[0].function.as_ref().unwrap().arguments.as_deref(),
                Some("{\"x\":2}")
            );
        } else {
            assert!(calls.is_empty());
            assert_eq!(reason, "incomplete");
        }
    }
}

#[test]
fn final_arguments_replace_deltas_without_duplicating_them() {
    let mut buffer = codex_guard::StreamToolCallBuffer::default();
    buffer.push_output_item(&json!({"item": {
        "type": "function_call", "call_id":"a", "name":"echo", "arguments":"{"
    }}));
    buffer.finish_arguments(&json!({"call_id":"a", "arguments":"{\"value\":1}"}));
    let (calls, reason) = buffer.finalize_completed(None);
    assert_eq!(reason, "stop");
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].function.as_ref().unwrap().arguments.as_deref(),
        Some("{\"value\":1}")
    );
}

#[test]
fn collected_stream_keeps_reasoning_and_fails_closed_on_conflicting_terminals() {
    let completed = json!({"output":[
        {"type":"reasoning","summary":[{"type":"summary_text","text":"Check"}]}
    ]});
    let summary = CodexProvider::finalize_collected_stream(
        Some(completed.clone()),
        None,
        String::new(),
        "test",
        true,
    );
    assert_eq!(summary.message.reasoning_content.as_deref(), Some("Check"));
    assert_eq!(summary.finish_reason.as_deref(), Some("stop"));
    let live = responses_terminal(Some(&completed), "stop".into());
    let extra = live.delta.unwrap().extra.unwrap();
    assert_eq!(extra["thinking"], "Check");
    assert!(extra.get("response_model").is_none());
    let interrupted = CodexProvider::finalize_collected_stream(
        Some(completed),
        Some(json!({"status":"incomplete"})),
        "part".into(),
        "test",
        true,
    );
    assert_eq!(interrupted.finish_reason.as_deref(), Some("length"));
    assert_eq!(interrupted.message.content.as_deref(), Some("part"));
}

#[tokio::test]
async fn oauth_transport_policy_invariant_holds_across_builder_orders_and_errors() {
    let oauth_first = CodexProvider::openai_pro("tok", "gpt-5.5").with_oauth_store_credential(true);
    assert_eq!(
        oauth_first.effective_transport_policy(),
        HttpTransportPolicy::NoRedirect
    );
    let oauth_with_timeout = oauth_first.with_optional_request_timeout_seconds(Some(15.0));
    assert_eq!(
        oauth_with_timeout.effective_transport_policy(),
        HttpTransportPolicy::NoRedirect
    );
    assert!(oauth_with_timeout
        .clone()
        .with_transport_policy(HttpTransportPolicy::SameOriginRedirect)
        .is_err());
    assert!(oauth_with_timeout
        .clone()
        .with_transport_policy(HttpTransportPolicy::Default)
        .is_err());
    let upgraded = oauth_with_timeout
        .with_transport_policy(HttpTransportPolicy::NoRedirectNoProxy)
        .expect("stricter policy allowed");
    assert_eq!(
        upgraded.effective_transport_policy(),
        HttpTransportPolicy::NoRedirectNoProxy
    );

    let strict_first = CodexProvider::openai_pro("tok", "gpt-5.5")
        .with_transport_policy(HttpTransportPolicy::NoRedirectNoProxy)
        .expect("no-proxy policy")
        .with_oauth_store_credential(true);
    assert_eq!(
        strict_first.effective_transport_policy(),
        HttpTransportPolicy::NoRedirectNoProxy
    );
    let default_first = CodexProvider::openai_pro("tok", "gpt-5.5")
        .with_transport_policy(HttpTransportPolicy::Default)
        .expect("default policy")
        .with_oauth_store_credential(true);
    assert_eq!(
        default_first.effective_transport_policy(),
        HttpTransportPolicy::NoRedirect
    );

    let mut broken = CodexProvider::openai_pro("tok", "gpt-5.5").with_oauth_store_credential(true);
    broken.rebuild_client_with(|_, _| Err(AgentError::Config("client build failed".to_string())));
    let err = broken
        .chat_completion(&[Message::user("hi")], &[], None, None, None, None)
        .await
        .expect_err("sync must surface client build error");
    assert!(err.to_string().contains("client build failed"), "{err}");
    let stream_items: Vec<_> = broken
        .chat_completion_stream(&[Message::user("hi")], &[], None, None, None, None)
        .collect()
        .await;
    assert!(
        matches!(&stream_items[0], Err(AgentError::Config(msg)) if msg.contains("client build failed"))
    );
}

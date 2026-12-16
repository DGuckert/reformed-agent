use futures::StreamExt;
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::codex_guard::{
    extract_reasoning_summary, is_official_codex_base_url, is_official_openai_api_base_url,
    map_responses_status,
};
use super::*;

#[test]
fn official_codex_and_openai_url_pinning_rejects_spoofed_endpoints() {
    for ok in [
        "https://chatgpt.com/backend-api/codex",
        "https://chatgpt.com/backend-api/codex/",
        "https://chatgpt.com/backend-api/codex/v1",
        "HTTPS://CHATGPT.COM/backend-api/codex",
    ] {
        assert!(is_official_codex_base_url(ok), "expected official: {ok}");
    }
    let userinfo_codex = format!("https://{}:{}@chatgpt.com/backend-api/codex", "u", "p");
    for bad in [
        "http://chatgpt.com/backend-api/codex",
        "https://chatgpt.com:444/backend-api/codex",
        "https://chatgpt.com/api",
        userinfo_codex.as_str(),
        "https://evil.example/chatgpt.com/backend-api/codex",
        "https://chatgpt.com.evil.example/backend-api/codex",
        "not-a-url",
    ] {
        assert!(!is_official_codex_base_url(bad), "must reject: {bad}");
    }

    assert!(is_official_openai_api_base_url("https://api.openai.com/v1"));
    assert!(!is_official_openai_api_base_url("http://api.openai.com/v1"));
    assert!(!is_official_openai_api_base_url(
        "https://evil.example/api.openai.com/v1"
    ));
    assert!(!is_official_openai_api_base_url(
        "https://api.openai.com:8443/v1"
    ));
}

#[tokio::test]
async fn oauth_store_codex_provider_refuses_non_official_base_url() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;

    let provider = CodexProvider::openai_pro("oauth-secret", "gpt-5.5")
        .with_oauth_store_credential(true)
        .with_base_url(server.uri());
    assert_eq!(
        provider.effective_transport_policy(),
        HttpTransportPolicy::NoRedirect
    );

    let err = provider
        .chat_completion(&[Message::user("hi")], &[], None, None, None, None)
        .await
        .expect_err("non-official host must be refused");
    assert!(
        matches!(err, AgentError::AuthFailed(ref msg) if msg.contains("non-official endpoint")),
        "{err}"
    );

    let mut stream =
        provider.chat_completion_stream(&[Message::user("hi")], &[], None, None, None, None);
    let first = stream
        .next()
        .await
        .expect("stream yields refusal")
        .expect_err("stream refuses non-official host");
    assert!(
        matches!(first, AgentError::AuthFailed(ref msg) if msg.contains("non-official endpoint")),
        "{first}"
    );
}

#[test]
fn parse_response_drops_incomplete_or_truncated_tool_calls() {
    let cases = [
        json!({
            "status": "incomplete",
            "incomplete_details": {"reason": "max_output_tokens"},
            "output": [{
                "type": "function_call",
                "call_id": "fc_1",
                "name": "write_file",
                "arguments": "{\"path\":\"a.txt\"}"
            }]
        }),
        json!({
            "status": "completed",
            "output": [{
                "type": "function_call",
                "status": "in_progress",
                "call_id": "fc_2",
                "name": "write_file",
                "arguments": "{\"path\":\"a.txt\"}"
            }]
        }),
        json!({
            "status": "completed",
            "output": [{
                "type": "function_call",
                "call_id": "fc_3",
                "name": "write_file",
                "arguments": "{\"path\":\"half"
            }]
        }),
        json!({
            "status": "completed",
            "output": [{
                "type": "function_call",
                "call_id": "fc_4",
                "name": "",
                "arguments": "{}"
            }]
        }),
        json!({
            "status": "completed",
            "output": [{
                "type": "function_call",
                "call_id": "fc_5",
                "name": "write_file",
                "arguments": 42
            }]
        }),
    ];
    for payload in cases {
        let parsed = CodexProvider::parse_response(&payload).expect("parses");
        assert!(
            parsed.message.tool_calls.is_none(),
            "half-received tool call must not be returned: {payload}"
        );
        assert_ne!(
            parsed.finish_reason.as_deref(),
            Some("stop"),
            "cut-off call must not report stop: {payload}"
        );
    }

    assert_eq!(
        map_responses_status("incomplete", Some("content_filter")),
        "content_filter"
    );
    assert_eq!(
        map_responses_status("incomplete", Some("max_output_tokens")),
        "length"
    );
    assert_eq!(
        map_responses_status("incomplete", Some("other_reason")),
        "incomplete"
    );
    assert_eq!(map_responses_status("in_progress", None), "incomplete");
}

#[test]
fn parse_response_extracts_reasoning_summary_text() {
    let item = json!({
        "type": "reasoning",
        "summary": [{"type": "summary_text", "text": "Step 1"}, {"type": "summary_text", "text": "Step 2"}]
    });
    assert_eq!(
        extract_reasoning_summary(&item).as_deref(),
        Some("Step 1\nStep 2")
    );
    let parsed = CodexProvider::parse_response(&json!({
        "status": "completed",
        "output": [
            item,
            {"type": "message", "content": [{"type": "output_text", "text": "Done"}]}
        ]
    }))
    .expect("parses");
    assert_eq!(
        parsed.message.reasoning_content.as_deref(),
        Some("Step 1\nStep 2")
    );
    assert_eq!(parsed.message.content.as_deref(), Some("Done"));

    // Empty reasoning summary, contentless message, unknown item, and omitted function_call arguments.
    assert!(extract_reasoning_summary(&json!({"type": "reasoning", "summary": []})).is_none());
    let edge = CodexProvider::parse_response(&json!({
        "status": "completed",
        "output": [
            {"type": "message"},
            {"type": "reasoning", "summary": []},
            {"type": "other"},
            {"type": "function_call", "call_id": "fc_empty_args", "name": "ping"}
        ]
    }))
    .expect("edge parses");
    assert!(edge.message.reasoning_content.is_none());
    let calls = edge
        .message
        .tool_calls
        .expect("complete call with default args");
    assert_eq!(calls[0].function.arguments, "{}");
}

#[tokio::test]
async fn streaming_codex_marks_early_eof_and_incomplete_and_failed_properly() {
    let server = MockServer::start().await;
    // 1) Early EOF without response.completed must report "incomplete", never "stop".
    Mock::given(method("POST"))
        .and(path("/eof/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            "event: response.output_text.delta\ndata: {\"delta\":\"partial\"}\n\n",
            "text/event-stream",
        ))
        .mount(&server)
        .await;
    // 2) response.incomplete with content_filter must preserve reason & drop tool calls.
    Mock::given(method("POST"))
        .and(path("/inc/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            concat!(
                "event: response.output_text.delta\ndata: {\"delta\":\"cut\"}\n\n",
                "event: response.incomplete\ndata: {\"response\":{\"status\":\"incomplete\",",
                "\"incomplete_details\":{\"reason\":\"content_filter\"},\"output\":[",
                "{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"terminal\",\"arguments\":\"{}\"}]}}\n\n"
            ),
            "text/event-stream",
        ))
        .mount(&server)
        .await;
    // 3) response.failed in chat_completion_stream yields Err.
    Mock::given(method("POST"))
        .and(path("/fail/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            "event: response.failed\ndata: {\"error\":\"upstream boom\"}\n\n",
            "text/event-stream",
        ))
        .mount(&server)
        .await;

    let eof_provider =
        CodexProvider::openai_pro("tok", "gpt-5.5").with_base_url(format!("{}/eof", server.uri()));
    let resp = eof_provider
        .chat_completion(&[Message::user("hi")], &[], None, None, None, None)
        .await
        .expect("eof response");
    assert_eq!(resp.message.content.as_deref(), Some("partial"));
    assert_eq!(resp.finish_reason.as_deref(), Some("incomplete"));

    let eof_chunks: Vec<_> = eof_provider
        .chat_completion_stream(&[Message::user("hi")], &[], None, None, None, None)
        .collect()
        .await;
    assert_eq!(
        eof_chunks
            .last()
            .unwrap()
            .as_ref()
            .unwrap()
            .finish_reason
            .as_deref(),
        Some("incomplete")
    );

    let inc_provider =
        CodexProvider::openai_pro("tok", "gpt-5.5").with_base_url(format!("{}/inc", server.uri()));
    let inc = inc_provider
        .chat_completion(&[Message::user("hi")], &[], None, None, None, None)
        .await
        .expect("incomplete response");
    assert_eq!(inc.finish_reason.as_deref(), Some("content_filter"));
    assert!(inc.message.tool_calls.is_none());
    assert_eq!(inc.message.content.as_deref(), Some("cut"));

    let inc_chunks: Vec<_> = inc_provider
        .chat_completion_stream(&[Message::user("hi")], &[], None, None, None, None)
        .collect()
        .await;
    assert_eq!(
        inc_chunks
            .last()
            .unwrap()
            .as_ref()
            .unwrap()
            .finish_reason
            .as_deref(),
        Some("content_filter")
    );

    let fail_provider =
        CodexProvider::openai_pro("tok", "gpt-5.5").with_base_url(format!("{}/fail", server.uri()));
    assert!(fail_provider
        .chat_completion(&[Message::user("hi")], &[], None, None, None, None)
        .await
        .is_err());
    let fail_chunks: Vec<_> = fail_provider
        .chat_completion_stream(&[Message::user("hi")], &[], None, None, None, None)
        .collect()
        .await;
    assert!(fail_chunks.iter().any(Result::is_err));
}

#[test]
fn stream_tool_call_buffer_matches_key_or_call_id_and_handles_missing_ids() {
    use super::codex_guard::StreamToolCallBuffer;
    let mut buf = StreamToolCallBuffer::default();
    buf.push_output_item_added(&json!({
        "item": {"type": "function_call", "id": "item_1", "call_id": "call_1", "name": "echo"}
    }));
    // Delta matching only by `item_id` (key) and delta matching only by `call_id` merge into slot 0.
    buf.push_arguments_delta(&json!({"item_id": "item_1", "delta": "{\"a\":"}));
    buf.push_arguments_delta(&json!({"call_id": "call_1", "delta": "1"}));
    // Delta with neither id merges into existing slot 0.
    buf.push_arguments_delta(&json!({"delta": "}"}));
    let (calls, finish) = buf.finalize_completed(None);
    assert_eq!(finish, "stop");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id.as_deref(), Some("call_1"));
    assert_eq!(
        calls[0]
            .function
            .as_ref()
            .and_then(|f| f.arguments.as_deref()),
        Some("{\"a\":1}")
    );

    // Delta with neither id on an empty buffer creates a slot without panicking.
    let mut empty_buf = StreamToolCallBuffer::default();
    empty_buf.push_arguments_delta(&json!({"delta": "{}"}));
    let (empty_calls, empty_finish) = empty_buf.finalize_completed(None);
    assert!(empty_calls.is_empty());
    assert_eq!(empty_finish, "incomplete");

    // parse_function_call_item keeps non-null extra_content and drops null (kills delete ! at codex_guard.rs:171).
    let parsed_extra = CodexProvider::parse_response(&json!({
        "status": "completed",
        "output": [
            {"type": "function_call", "call_id": "c1", "name": "a", "arguments": "{}", "extra_content": {"sig": "ok"}},
            {"type": "function_call", "call_id": "c2", "name": "b", "arguments": "{}", "extra_content": null}
        ]
    }))
    .expect("parses extra_content");
    let extra_calls = parsed_extra.message.tool_calls.expect("two calls");
    assert_eq!(extra_calls[0].extra_content, Some(json!({"sig": "ok"})));
    assert!(extra_calls[1].extra_content.is_none());

    // apply_stream_fallbacks preserves existing parsed content when content_text is non-empty (kills && -> || at api_bridge.rs:503).
    let with_content = CodexProvider::finalize_collected_stream(
        Some(json!({
            "status": "completed",
            "model": "gpt-5.5",
            "output": [{"type": "message", "content": [{"type": "output_text", "text": "final"}]}]
        })),
        None,
        "streamed-fallback".to_string(),
        "gpt-5.5",
        true,
    );
    assert_eq!(with_content.message.content.as_deref(), Some("final"));

    // incomplete_response whose parsed status was "completed" ("stop") is still overridden to the incomplete reason (kills == -> != at api_bridge.rs:532).
    let overridden = CodexProvider::finalize_collected_stream(
        None,
        Some(json!({
            "status": "completed",
            "incomplete_details": {"reason": "content_filter"},
            "output": []
        })),
        String::new(),
        "gpt-5.5",
        false,
    );
    assert_eq!(overridden.finish_reason.as_deref(), Some("content_filter"));
}

#[test]
fn finalize_collected_stream_preserves_incomplete_tool_and_statusless_incomplete() {
    let completed_with_cut_tool = json!({
        "status": "completed",
        "output": [{
            "type": "function_call",
            "status": "in_progress",
            "call_id": "c1",
            "name": "terminal",
            "arguments": "{\"cmd\":"
        }]
    });
    let res = CodexProvider::finalize_collected_stream(
        Some(completed_with_cut_tool),
        None,
        "partial".to_string(),
        "gpt-5.5",
        true,
    );
    assert_eq!(res.finish_reason.as_deref(), Some("incomplete"));
    assert!(res.message.tool_calls.is_none());
    assert_eq!(res.message.content.as_deref(), Some("partial"));
    assert_eq!(res.model, "gpt-5.5");

    let statusless_incomplete = json!({
        "output": [{
            "type": "function_call",
            "call_id": "c2",
            "name": "terminal",
            "arguments": "{}"
        }]
    });
    let inc = CodexProvider::finalize_collected_stream(
        None,
        Some(statusless_incomplete),
        "cut".to_string(),
        "gpt-5.5",
        false,
    );
    assert_eq!(inc.finish_reason.as_deref(), Some("length"));
    assert!(inc.message.tool_calls.is_none());
    assert_eq!(inc.message.content.as_deref(), Some("cut"));
}

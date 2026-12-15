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
    Mock::given(method("POST"))
        .and(path("/s-ok/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            format!("{STREAM_TOOL_PREFIX}event: response.completed\ndata: {{\"response\":{{\"status\":\"completed\",\"output\":[{{\"type\":\"function_call\",\"status\":\"completed\",\"call_id\":\"c1\",\"name\":\"run_cmd\",\"arguments\":\"{{\\\"cmd\\\":\\\"ok\\\"}}\"}}]}}}}\n\n"),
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

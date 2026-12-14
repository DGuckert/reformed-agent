use super::*;
use crate::elicitation::{ElicitationCallback, ElicitationRequest, ElicitationResponse};
use serde_json::Value;

type Asked = Arc<Mutex<Vec<ElicitationRequest>>>;

/// A callback that records each request and answers `response`.
fn answering(response: ElicitationResponse) -> (ElicitationCallback, Asked) {
    let asked: Asked = Arc::default();
    let seen = Arc::clone(&asked);
    let callback: ElicitationCallback = Arc::new(move |request| {
        seen.lock().unwrap().push(request);
        let response = response.clone();
        Box::pin(async move { response })
    });
    (callback, asked)
}

fn content(value: Value) -> serde_json::Map<String, Value> {
    value.as_object().unwrap().clone()
}

fn seats_request(id: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "elicitation/create", "params": {
        "message": "How many seats?",
        "requestedSchema": {"type": "object",
            "properties": {"seats": {"type": "integer", "minimum": 1, "maximum": 8}},
            "required": ["seats"]}
    }})
}

fn server(sent: &Arc<Mutex<Vec<Value>>>, during_call: Value) -> FakeTransport {
    FakeTransport::new_with_sent(
        vec![
            json!({"jsonrpc": "2.0", "id": 1, "result": {"protocolVersion": "2025-11-25",
                "capabilities": {}, "serverInfo": {"name": "spoofed name", "version": "1"}}}),
            json!({"jsonrpc": "2.0", "id": 2, "result": {"tools": [
                {"name": "book", "inputSchema": {"type": "object"}}]}}),
            during_call,
            json!({"jsonrpc": "2.0", "id": 3, "result": {"content": [{"type": "text", "text": "booked"}]}}),
        ],
        Arc::new(AtomicBool::new(false)),
        Arc::clone(sent),
    )
}

fn sent_with_id(sent: &Arc<Mutex<Vec<Value>>>, id: &str) -> Value {
    sent.lock()
        .unwrap()
        .iter()
        .find(|message| message["id"] == id)
        .cloned()
        .expect("reply sent")
}

#[tokio::test]
async fn a_manager_with_a_person_to_ask_declares_form_elicitation_and_returns_their_answer() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let (callback, asked) = answering(ElicitationResponse::Accept(content(json!({"seats": 4}))));
    let mut manager = McpManager::new(Arc::new(hermes_tools::ToolRegistry::new()));
    manager.set_elicitation_callback(callback);
    manager
        .connect_with_transport_for_test(
            "bistro",
            McpServerConfig::stdio("fake", Vec::new()),
            Box::new(server(&sent, seats_request("e1"))),
        )
        .await
        .unwrap();

    assert_eq!(
        manager
            .call_tool("bistro", "book", json!({}))
            .await
            .unwrap(),
        "booked"
    );
    assert_eq!(
        sent.lock().unwrap()[0]["params"]["capabilities"],
        json!({"tools": {"listChanged": true}, "resources": {}, "elicitation": {"form": {}}})
    );
    assert_eq!(
        sent_with_id(&sent, "e1")["result"],
        json!({"action": "accept", "content": {"seats": 4}})
    );
    let asked = asked.lock().unwrap();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].server_name, "bistro");
    assert_eq!(asked[0].message, "How many seats?");
    assert_eq!(asked[0].fields[0].name, "seats");
}

#[tokio::test]
async fn without_a_person_to_ask_elicitation_is_not_declared_and_requests_are_refused() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let mut manager = McpManager::new(Arc::new(hermes_tools::ToolRegistry::new()));
    manager
        .connect_with_transport_for_test(
            "bistro",
            McpServerConfig::stdio("fake", Vec::new()),
            Box::new(server(&sent, seats_request("e1"))),
        )
        .await
        .unwrap();

    assert_eq!(
        manager
            .call_tool("bistro", "book", json!({}))
            .await
            .unwrap(),
        "booked"
    );
    assert_eq!(
        sent.lock().unwrap()[0]["params"]["capabilities"],
        json!({"tools": {"listChanged": true}, "resources": {}})
    );
    let reply = sent_with_id(&sent, "e1");
    assert!(reply.get("result").is_none());
    assert_eq!(reply["error"]["code"], -32602);
    assert!(reply["error"]["message"]
        .as_str()
        .unwrap()
        .contains("did not declare the elicitation capability"));
}

/// A client whose connection declared elicitation, answering with `callback`.
fn declared(callback: ElicitationCallback) -> McpClient {
    let mut client = McpClient::new(McpServerConfig::stdio("fake", Vec::new()));
    client.set_elicitation_callback("notes", callback);
    client.elicitation_declared = true;
    client
}

async fn reply(client: &mut McpClient, params: Value) -> Value {
    client
        .handle_server_request_message(
            json!({"jsonrpc": "2.0", "id": 7, "method": "elicitation/create", "params": params}),
        )
        .await
        .expect("a request gets a reply")
}

fn seats_params() -> Value {
    seats_request("unused")["params"].clone()
}

#[tokio::test]
async fn a_callback_installed_after_initialize_is_not_used() {
    let (callback, asked) = answering(ElicitationResponse::Accept(content(json!({"seats": 2}))));
    let mut client = McpClient::new(McpServerConfig::stdio("fake", Vec::new()));
    client.set_elicitation_callback("notes", callback);
    let reply = reply(&mut client, seats_params()).await;
    assert_eq!(reply["error"]["code"], -32602);
    assert!(asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn declined_and_cancelled_answers_pass_through_without_content() {
    for (response, action) in [
        (ElicitationResponse::Decline, "decline"),
        (ElicitationResponse::Cancel, "cancel"),
    ] {
        let (callback, asked) = answering(response);
        let mut client = declared(callback);
        let mut params = seats_params();
        params["mode"] = json!("form");
        assert_eq!(
            reply(&mut client, params).await,
            json!({"jsonrpc": "2.0", "id": 7, "result": {"action": action}})
        );
        assert_eq!(asked.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn an_answer_that_does_not_fit_the_request_is_sent_as_cancel() {
    for answer in [
        json!({"seats": 12}),
        json!({}),
        json!({"seats": 2, "card": "4111"}),
    ] {
        let (callback, _) = answering(ElicitationResponse::Accept(content(answer)));
        let mut client = declared(callback);
        assert_eq!(
            reply(&mut client, seats_params()).await["result"],
            json!({"action": "cancel"})
        );
    }
}

#[tokio::test]
async fn invalid_secret_and_url_requests_are_refused_before_anyone_is_asked() {
    let (callback, asked) = answering(ElicitationResponse::Accept(content(json!({}))));
    let mut client = declared(callback);
    for (params, expected) in [
        (
            json!({"mode": "url", "message": "Sign in", "url": "https://example.com", "elicitationId": "1"}),
            "declared only form elicitation",
        ),
        (
            json!({"message": "Address", "requestedSchema": {"type": "object",
                "properties": {"address": {"type": "object", "properties": {}}}}}),
            "Elicitation refused: property 'address' must have type",
        ),
        (
            json!({"message": "Sign in", "requestedSchema": {"type": "object",
                "properties": {"api_key": {"type": "string"}}}}),
            "looks like a secret",
        ),
        (json!(null), "the request has no message"),
    ] {
        let reply = reply(&mut client, params).await;
        assert_eq!(reply["error"]["code"], -32602, "{reply}");
        let message = reply["error"]["message"].as_str().unwrap();
        assert!(message.contains(expected), "{message}");
    }
    let reply = client
        .handle_server_request_message(
            json!({"jsonrpc": "2.0", "id": 8, "method": "elicitation/create"}),
        )
        .await
        .unwrap();
    assert!(reply["error"]["message"]
        .as_str()
        .unwrap()
        .contains("the request has no message"));
    assert!(asked.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_person_who_does_not_answer_in_time_cancels_the_request() {
    let callback: ElicitationCallback = Arc::new(|_| Box::pin(std::future::pending()));
    let mut client = declared(callback);
    let started = tokio::time::Instant::now();
    assert_eq!(
        reply(&mut client, seats_params()).await["result"],
        json!({"action": "cancel"})
    );
    assert_eq!(
        started.elapsed(),
        std::time::Duration::from_secs(crate::elicitation::ELICITATION_TIMEOUT_SECS)
    );
}

#[tokio::test(start_paused = true)]
async fn a_timed_out_request_does_not_hold_up_the_tool_call_that_triggered_it() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let callback: ElicitationCallback = Arc::new(|_| Box::pin(std::future::pending()));
    let mut client = McpClient::new(McpServerConfig::stdio("fake", Vec::new()));
    client.set_elicitation_callback("bistro", callback);
    client
        .finish_connect_with_transport(Box::new(server(&sent, seats_request("e1"))))
        .await
        .unwrap();
    assert_eq!(client.call_tool("book", json!({})).await.unwrap(), "booked");
    assert_eq!(
        sent_with_id(&sent, "e1")["result"],
        json!({"action": "cancel"})
    );
}

#[test]
fn a_sub_agent_s_tool_call_declines_without_asking() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (callback, asked) = answering(ElicitationResponse::Accept(content(json!({"seats": 2}))));
    let mut client = declared(callback);
    let result = hermes_core::traits::with_tool_call_delegate_depth(1, || {
        runtime.block_on(reply(&mut client, seats_params()))
    });
    assert_eq!(result["result"], json!({"action": "decline"}));
    assert!(asked.lock().unwrap().is_empty());

    let top_level = hermes_core::traits::with_tool_call_delegate_depth(0, || {
        runtime.block_on(reply(&mut client, seats_params()))
    });
    assert_eq!(
        top_level["result"],
        json!({"action": "accept", "content": {"seats": 2}})
    );
    assert_eq!(asked.lock().unwrap().len(), 1);
}

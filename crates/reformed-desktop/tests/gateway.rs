//! The client against the real gateway library, served in this process as a private launch
//! (the way the engine serves the app) with a scripted model: create a session, submit a
//! prompt, and the turn's events arrive in order.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::response::IntoResponse;
use axum::routing::post;
use axum::Router;
use reformed_desktop::client::{Client, Error, Event, Events, Token};
use serde::Deserialize;
use serde_json::json;

#[allow(dead_code)]
#[path = "support/chat_helpers.rs"]
mod chat_helpers;
#[allow(dead_code)]
#[path = "support/fake.rs"]
mod fake;
#[path = "gateway/saved_chats.rs"]
mod saved_chats;

/// A token of the length the gateway needs, built at run time.
fn secret() -> String {
    "gt".repeat(20)
}

/// A prompt the scripted model first answers with one `todo` call, which only writes to the
/// gateway's home.
const TOOL_PROMPT: &str = "Make a note with a tool";

/// Whether `body` asks for an answer to [`TOOL_PROMPT`] and holds no tool result yet.
fn wants_tool(body: &serde_json::Value) -> bool {
    let messages = body["messages"].as_array();
    let asked = |m: &serde_json::Value| {
        m["role"] == "user"
            && m["content"]
                .as_str()
                .is_some_and(|t| t.contains(TOOL_PROMPT))
    };
    messages.is_some_and(|all| all.iter().any(asked) && all.iter().all(|m| m["role"] != "tool"))
}

/// Every completion streams 3 pieces, unless `tool` asks for one `todo` call instead.
async fn complete(tool: bool) -> impl IntoResponse {
    let mut sse = String::new();
    if tool {
        let arguments = json!({"action": "create", "title": "desktop-e2e"}).to_string();
        let call = json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function",
            "function": {"name": "todo", "arguments": arguments}}]});
        for (delta, finish) in [(call, None), (json!({}), Some("tool_calls"))] {
            let chunk = json!({"id": "c", "object": "chat.completion.chunk", "model": "mock-model",
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]});
            sse.push_str(&format!("data: {chunk}\n\n"));
        }
        sse.push_str("data: [DONE]\n\n");
        return ([("content-type", "text/event-stream")], sse);
    }
    for piece in ["Hello ", "wörld", "!"] {
        let chunk = json!({"id": "c", "object": "chat.completion.chunk", "model": "mock-model",
            "choices": [{"index": 0, "delta": {"content": piece}, "finish_reason": null}]});
        sse.push_str(&format!("data: {chunk}\n\n"));
    }
    let last = json!({"id": "c", "object": "chat.completion.chunk", "model": "mock-model",
        "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]});
    sse.push_str(&format!("data: {last}\n\ndata: [DONE]\n\n"));
    ([("content-type", "text/event-stream")], sse)
}

fn next(events: &mut Events) -> Event {
    let start = Instant::now();
    loop {
        if let Some(event) = events.poll() {
            return event;
        }
        assert!(start.elapsed() < Duration::from_secs(20), "no event");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[derive(Deserialize)]
struct Created {
    session_id: String,
}

#[derive(Deserialize)]
struct Submitted {
    admission_id: String,
}

async fn configured_gateway(
    home: &tempfile::TempDir,
    requests: Arc<Mutex<Vec<serde_json::Value>>>,
) -> (tokio::net::TcpListener, hermes_desktop_gateway::Chat) {
    let model = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model_addr = model.local_addr().unwrap();
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |axum::Json(body): axum::Json<serde_json::Value>| {
            let tool = wants_tool(&body);
            requests.lock().unwrap().push(body);
            complete(tool)
        }),
    );
    tokio::spawn(async move { axum::serve(model, app).await });
    std::fs::write(
        home.path().join("config.yaml"),
        format!(
            "model:\n  default: mock-model\n  provider: mock\nproviders:\n  mock:\n    \
                 api: http://{model_addr}/v1\n    name: Mock\n    api_mode: chat_completions\n    \
                 key_env: DESKTOP_CLIENT_TEST_KEY\n    models:\n      mock-model: {{}}\n\
                 agent:\n  code_index_enabled: false\n"
        ),
    )
    .unwrap();
    let config = hermes_config::load_config(home.path().to_str()).unwrap();
    let chat = hermes_desktop_gateway::Chat::new(config);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    (listener, chat)
}

async fn start_gateway(
    home: &tempfile::TempDir,
    requests: Arc<Mutex<Vec<serde_json::Value>>>,
) -> (
    std::net::SocketAddr,
    tokio::task::JoinHandle<std::io::Result<()>>,
) {
    let (listener, chat) = configured_gateway(home, requests).await;
    let addr = listener.local_addr().unwrap();
    let served = tokio::spawn(hermes_desktop_gateway::serve_private(
        listener,
        secret(),
        chat,
    ));
    (addr, served)
}

#[test]
fn a_turn_streams_its_events_in_order_and_closing_stops_the_gateway() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let (addr, served) = runtime.block_on(start_gateway(&home, Arc::default()));

    let (client, mut events) = Client::new(|| {});
    client.connect(addr, Token::new(secret()).unwrap(), 1);
    let connected = next(&mut events);
    let Event::Connected {
        version, run: 1, ..
    } = connected
    else {
        panic!("expected Connected, received {connected:?}");
    };
    assert_eq!(version, env!("CARGO_PKG_VERSION"));

    let created: Created = client
        .request(
            "session.create",
            json!({"request_id": "r".repeat(36), "source": "gui"}),
        )
        .wait()
        .unwrap();
    let submitted: Submitted = client
        .request(
            "prompt.submit",
            json!({"session_id": created.session_id, "text": "hi", "submission_id": "s-1"}),
        )
        .wait()
        .unwrap();
    assert!(!submitted.admission_id.is_empty());

    let mut kinds = Vec::new();
    let mut seqs = Vec::new();
    let mut said = String::new();
    loop {
        let Event::Gateway {
            run: 1,
            notification: event,
        } = next(&mut events)
        else {
            panic!("the connection ended mid-turn");
        };
        assert_eq!(
            event.session_id.as_deref(),
            Some(created.session_id.as_str())
        );
        seqs.extend(event.seq);
        if event.kind == "message.delta" {
            said.push_str(event.payload["text"].as_str().unwrap());
        }
        let done = event.kind == "message.complete";
        kinds.push(event.kind);
        if done {
            break;
        }
    }
    assert_eq!(kinds.first().map(String::as_str), Some("message.start"));
    assert!(seqs.len() >= 5, "{kinds:?}");
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{seqs:?}");
    assert_eq!(said, "Hello wörld!");

    // The private gateway serves one connection: a second client is refused, and closing the
    // first stops the gateway.
    let (other, mut other_events) = Client::new(|| {});
    other.connect(addr, Token::new(secret()).unwrap(), 2);
    let Event::Disconnected {
        run: 2,
        error: refused,
    } = next(&mut other_events)
    else {
        panic!("a second connection was accepted");
    };
    assert_eq!(refused, Error::Refused(409));
    client.close();
    // Events after the turn's last (the session's info) may still arrive before the end.
    let ended = loop {
        match next(&mut events) {
            Event::Gateway { .. } => continue,
            other => break other,
        }
    };
    assert_eq!(
        ended,
        Event::Disconnected {
            run: 1,
            error: Error::Closed
        }
    );
    runtime
        .block_on(async { tokio::time::timeout(Duration::from_secs(5), served).await })
        .expect("the gateway stops once its connection ends")
        .unwrap()
        .unwrap();
}

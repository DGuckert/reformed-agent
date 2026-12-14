use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::json;
use tokio::net::TcpListener;
use wiremock::matchers::{body_string, header, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::*;

tokio::task_local! {
    static DEVICE_FIXTURE: DeviceFlowConfig;
}

pub(super) fn device_fixture_or(default: DeviceFlowConfig) -> DeviceFlowConfig {
    DEVICE_FIXTURE.try_with(Clone::clone).unwrap_or(default)
}

fn fixture_config(base: String) -> DeviceFlowConfig {
    DeviceFlowConfig {
        github_base: Cow::Owned(base),
        client_id: "fixture-client".into(),
        scope: "fixture scope".into(),
        policy: AuthHttpPolicy::new(
            Duration::from_secs(3),
            Duration::from_secs(10),
            MAX_OAUTH_BODY_BYTES,
            COPILOT_USER_AGENT,
        ),
        min_poll_interval: Duration::from_millis(20),
        slow_down_step: Duration::from_millis(120),
        max_expires_in: DEFAULT_MAX_EXPIRES_IN,
    }
}

async fn run_with_config(cfg: DeviceFlowConfig) -> Result<String, AgentError> {
    DEVICE_FIXTURE
        .scope(cfg, async {
            tokio::time::timeout(Duration::from_secs(15), start_copilot_device_flow())
                .await
                .expect("device flow fixture completed")
        })
        .await
}

async fn mount_device_response(server: &MockServer, response: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path("/login/device/code"))
        .and(header("accept", "application/json"))
        .and(header("content-type", "application/x-www-form-urlencoded"))
        .and(body_string(
            "client_id=fixture-client&scope=fixture%20scope",
        ))
        .respond_with(response)
        .expect(1)
        .mount(server)
        .await;
}

async fn mount_poll_response(server: &MockServer, priority: u8, response: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path("/login/oauth/access_token"))
        .and(header("accept", "application/json"))
        .and(header("content-type", "application/x-www-form-urlencoded"))
        .and(body_string(
            "client_id=fixture-client&device_code=fixture%26device&grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code",
        ))
        .respond_with(response)
        .with_priority(priority)
        .up_to_n_times(1)
        .expect(1)
        .mount(server)
        .await;
}

fn device_response(server: &MockServer) -> serde_json::Value {
    json!({
        "device_code": "fixture&device",
        "user_code": "FIXTURE-1",
        "verification_uri": format!("{}/verify", server.uri())
    })
}

#[test]
fn encoding_form_body_and_poll_interval_math_work() {
    let unreserved = "ABCXYZabcxyz0123456789-_.~";
    assert_eq!(urlencoding::encode_query_component(unreserved), unreserved);
    assert_eq!(urlencoding::encode_query_component(""), "");
    assert_eq!(
        urlencoding::encode_query_component("a b:c/&+"),
        "a%20b%3Ac%2F%26%2B"
    );
    assert_eq!(urlencoding::encode_query_component("é\n\0"), "%C3%A9%0A%00");
    assert_eq!(form_body(&[]), "");
    assert_eq!(form_body(&[("b", "2"), ("a", "1")]), "b=2&a=1");
    assert_eq!(
        form_body(&[
            ("client_id", DEFAULT_DEVICE_CLIENT_ID),
            ("scope", "read:org repo")
        ]),
        "client_id=Iv23liCLQ87g8RVSjNGp&scope=read%3Aorg%20repo"
    );

    let prod = DeviceFlowConfig::from_env();
    assert_eq!(prod.slow_down_step, Duration::from_secs(5));
    assert_eq!(initial_poll_interval(None, &prod), Duration::from_secs(5));
    assert_eq!(
        initial_poll_interval(Some(12), &prod),
        Duration::from_secs(12)
    );
    let after_one = next_slow_down_interval(Duration::from_secs(5), prod.slow_down_step);
    let after_two = next_slow_down_interval(after_one, prod.slow_down_step);
    assert_eq!(after_one, Duration::from_secs(10));
    assert_eq!(after_two, Duration::from_secs(15));
    assert_eq!(classify_oauth_error("access_denied"), "access_denied");
    assert_eq!(classify_oauth_error("secret_canary"), "unknown_error");
    assert_eq!(sanitize_scope_for_display(Some("read:org")), "read:org");
    assert_eq!(
        sanitize_scope_for_display(Some("bad\x1bscope")),
        "(unknown)"
    );
}

#[tokio::test]
async fn device_flow_persists_slow_down_increase_and_retries_transient_503() {
    let server = MockServer::start().await;
    mount_device_response(
        &server,
        ResponseTemplate::new(200).set_body_json(device_response(&server)),
    )
    .await;
    let times = Arc::new(Mutex::new(Vec::<std::time::Instant>::new()));
    let step = Arc::new(AtomicUsize::new(0));
    let times_ref = Arc::clone(&times);
    Mock::given(method("POST"))
        .and(path("/login/oauth/access_token"))
        .respond_with(move |_: &Request| {
            times_ref.lock().unwrap().push(std::time::Instant::now());
            match step.fetch_add(1, Ordering::SeqCst) {
                0 => ResponseTemplate::new(503).set_body_string("transient-canary"),
                1 => ResponseTemplate::new(400).set_body_json(json!({"error": "slow_down"})),
                2 => ResponseTemplate::new(400)
                    .set_body_json(json!({"error": "authorization_pending"})),
                3 => ResponseTemplate::new(200).set_body_json(json!({"error": "slow_down"})),
                _ => ResponseTemplate::new(200)
                    .set_body_json(json!({"access_token": "fixture-token", "scope": "repo"})),
            }
        })
        .expect(5)
        .mount(&server)
        .await;

    let tok = run_with_config(fixture_config(server.uri())).await.unwrap();
    assert_eq!(tok, "fixture-token");
    {
        let ts = times.lock().unwrap();
        assert_eq!(ts.len(), 5);
        assert!(ts[2].duration_since(ts[1]) >= Duration::from_millis(100));
        assert!(ts[3].duration_since(ts[2]) >= Duration::from_millis(100));
        assert!(ts[4].duration_since(ts[3]) >= Duration::from_millis(200));
    }
    server.verify().await;
}

#[tokio::test]
async fn device_flow_honors_short_expiry_with_no_60s_floor() {
    let server = MockServer::start().await;
    let mut short_dcr = device_response(&server);
    short_dcr["expires_in"] = json!(1);
    mount_device_response(
        &server,
        ResponseTemplate::new(200)
            .set_delay(Duration::from_millis(200))
            .set_body_json(short_dcr),
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/login/oauth/access_token"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"error": "authorization_pending"})),
        )
        .mount(&server)
        .await;

    let mut cfg = fixture_config(server.uri());
    cfg.min_poll_interval = Duration::from_millis(120);
    let started = std::time::Instant::now();
    let err = run_with_config(cfg).await.unwrap_err();
    assert!(err.to_string().contains("Device authorization timed out"));
    assert!(started.elapsed() < Duration::from_secs(4));
}

#[tokio::test]
async fn device_flow_rejects_zero_and_overflowing_expiry_immediately() {
    let zero_srv = MockServer::start().await;
    let mut zero_dcr = device_response(&zero_srv);
    zero_dcr["expires_in"] = json!(0);
    mount_device_response(
        &zero_srv,
        ResponseTemplate::new(200).set_body_json(zero_dcr),
    )
    .await;
    let err = run_with_config(fixture_config(zero_srv.uri()))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Device authorization timed out"));
    assert_eq!(zero_srv.received_requests().await.unwrap().len(), 1);

    let srv2 = MockServer::start().await;
    let mut huge = device_response(&srv2);
    huge["expires_in"] = json!(u64::MAX);
    mount_device_response(&srv2, ResponseTemplate::new(200).set_body_json(huge)).await;
    let mut unclamped = fixture_config(srv2.uri());
    unclamped.max_expires_in = Duration::MAX;
    let err = run_with_config(unclamped).await.unwrap_err();
    assert!(err.to_string().contains("Device authorization timed out"));
}

async fn assert_device_start_rejected(mut_fn: impl FnOnce(&mut serde_json::Value), expected: &str) {
    let server = MockServer::start().await;
    let mut body = device_response(&server);
    mut_fn(&mut body);
    mount_device_response(&server, ResponseTemplate::new(200).set_body_json(body)).await;
    let err = run_with_config(fixture_config(server.uri()))
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains(expected), "expected {expected:?} in {msg:?}");
    assert!(!msg.contains("secret-desc-canary"));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn device_flow_validates_device_response_and_rejects_untrusted_destinations() {
    assert!(run_with_config(fixture_config("http://example.com".into()))
        .await
        .unwrap_err()
        .to_string()
        .contains("invalid endpoint URL"));
    let mut overflow_cfg = fixture_config("http://127.0.0.1:9".into());
    overflow_cfg.policy.total_timeout = Duration::MAX;
    assert!(run_with_config(overflow_cfg).await.is_err());

    for (field, expected) in [
        ("device_code", "missing device_code"),
        ("user_code", "missing user_code"),
        ("verification_uri", "missing verification_uri"),
    ] {
        assert_device_start_rejected(
            |b| {
                b.as_object_mut().unwrap().remove(field);
            },
            expected,
        )
        .await;
    }
    for (field, bad_val, expected) in [
        ("device_code", "bad\ncode", "invalid device_code"),
        ("user_code", "AB\x1b[31m", "invalid user_code"),
        ("user_code", "\u{009b}31m", "invalid user_code"),
        ("user_code", "ABCD\u{202e}1234", "invalid user_code"),
        (
            "verification_uri",
            "https://evil.example/phish",
            "untrusted display destination",
        ),
    ] {
        assert_device_start_rejected(|b| b[field] = json!(bad_val), expected).await;
    }
    assert_device_start_rejected(
        |b| {
            b["error"] = json!("invalid_client");
            b["error_description"] = json!("secret-desc-canary");
        },
        "GitHub device/code: invalid_client",
    )
    .await;
}

async fn assert_poll_failure_stops_immediately(response: ResponseTemplate, expected: &str) {
    let server = MockServer::start().await;
    mount_device_response(
        &server,
        ResponseTemplate::new(200).set_body_json(device_response(&server)),
    )
    .await;
    mount_poll_response(&server, 1, response).await;
    let err = run_with_config(fixture_config(server.uri()))
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains(expected), "expected {expected:?} in {msg:?}");
    for canary in [
        "leaked-token-canary",
        "secret-desc-canary",
        "secret-403-canary",
        "secret-not-json-canary",
    ] {
        assert!(!msg.contains(canary), "leaked {canary} in {msg}");
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn device_flow_rejects_error_plus_token_and_permanent_oauth_errors() {
    for (body, expected) in [
        (
            json!({"error": "authorization_pending", "access_token": "leaked-token-canary"}),
            "both error and access_token",
        ),
        (
            json!({"error": null, "access_token": "leaked-token-canary"}),
            "not valid JSON",
        ),
        (
            json!({"error": "   ", "access_token": "leaked-token-canary"}),
            "both error and access_token",
        ),
        (json!({"error": "   "}), "GitHub OAuth error: unknown_error"),
        (
            json!({"error": "access_denied", "error_description": "secret-desc-canary"}),
            "GitHub OAuth error: access_denied",
        ),
        (
            json!({"access_token": ""}),
            "empty response without error field",
        ),
        (json!({"access_token": "bad\ntok"}), "invalid access_token"),
    ] {
        assert_poll_failure_stops_immediately(
            ResponseTemplate::new(200).set_body_json(body),
            expected,
        )
        .await;
    }
}

#[tokio::test]
async fn device_flow_rejects_http_400_tokens_and_permanent_errors() {
    for (body, expected) in [
        (
            json!({"error": "authorization_pending", "access_token": null}),
            "status 400",
        ),
        (
            json!({"access_token": "leaked-token-canary"}),
            "access_token rejected on HTTP 400",
        ),
        (
            json!({"error": "access_denied", "error_description": "secret-desc-canary"}),
            "GitHub OAuth error: access_denied",
        ),
        (json!({}), "status 400"),
    ] {
        assert_poll_failure_stops_immediately(
            ResponseTemplate::new(400).set_body_json(body),
            expected,
        )
        .await;
    }
    assert_poll_failure_stops_immediately(
        ResponseTemplate::new(400).set_body_string("secret-not-json-canary"),
        "status 400",
    )
    .await;
}

#[tokio::test]
async fn device_flow_stops_on_403_invalid_json_and_307_redirect_with_zero_hits() {
    let trap = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let trap_url = format!("http://{}", trap.local_addr().unwrap());
    for (resp, expected) in [
        (
            ResponseTemplate::new(403).set_body_string("secret-403-canary"),
            "status 403",
        ),
        (
            ResponseTemplate::new(307).insert_header("location", format!("{trap_url}/steal")),
            "redirect blocked (status 307)",
        ),
        (
            ResponseTemplate::new(200).set_body_string("secret-not-json-canary"),
            "not valid JSON",
        ),
    ] {
        assert_poll_failure_stops_immediately(resp, expected).await;
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(50), trap.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn poll_device_token_stops_when_deadline_expires_during_poll_request() {
    use tokio::io::AsyncReadExt;
    use tokio::sync::Notify;

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (ent_ref, rel_ref) = (Arc::clone(&entered), Arc::clone(&release));
    let srv = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 512];
        let _ = sock.read(&mut buf).await;
        ent_ref.notify_one();
        rel_ref.notified().await;
    });
    let cfg = fixture_config(format!("http://{addr}"));
    let (_, _, poll_ep) = build_device_flow_endpoints(&cfg.github_base).unwrap();
    let task = tokio::spawn(async move {
        let deadline = compute_deadline(Duration::from_millis(800)).unwrap();
        poll_device_token(&poll_ep, &cfg, "dev-1", Duration::ZERO, deadline).await
    });
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    let err = tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(err.to_string().contains("Device authorization timed out"));
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(2), srv)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn device_code_endpoint_blocks_308_redirect_and_non_2xx_without_body_leak() {
    let trap = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let trap_url = format!("http://{}", trap.local_addr().unwrap());
    let server = MockServer::start().await;
    mount_device_response(
        &server,
        ResponseTemplate::new(308).insert_header("location", format!("{trap_url}/steal")),
    )
    .await;
    let err = run_with_config(fixture_config(server.uri()))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("redirect blocked (status 308)"));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), trap.accept())
            .await
            .is_err()
    );

    let srv2 = MockServer::start().await;
    mount_device_response(
        &srv2,
        ResponseTemplate::new(400).set_body_string("device-400-secret-canary"),
    )
    .await;
    let err = run_with_config(fixture_config(srv2.uri()))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("status 400"));
    assert!(!err.to_string().contains("device-400-secret-canary"));
}

async fn drain_http_post(sock: &mut tokio::net::TcpStream) {
    use tokio::io::AsyncReadExt;
    let (mut req, mut buf) = (Vec::new(), [0u8; 64]);
    loop {
        let n = sock.read(&mut buf).await.unwrap();
        req.extend_from_slice(&buf[..n]);
        let done = req
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .is_some_and(|p| {
                let hdr = String::from_utf8_lossy(&req[..p + 4]);
                let cl = hdr
                    .lines()
                    .filter_map(|l| l.split_once(':'))
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                    .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                req.len() >= p + 4 + cl
            });
        if n == 0 || done {
            break;
        }
    }
}

#[tokio::test]
async fn device_poll_truncated_http_400_body_retries_transient_transport() {
    use tokio::io::AsyncWriteExt;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let h = Arc::clone(&hits);
    let srv = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        h.fetch_add(1, Ordering::SeqCst);
        drain_http_post(&mut sock).await;
        let _ = sock
            .write_all(b"HTTP/1.1 400 Bad Request\r\nTransfer-Encoding: chunked\r\n\r\n10\r\nabc")
            .await;
        let _ = sock.shutdown().await;

        let (mut sock2, _) = listener.accept().await.unwrap();
        h.fetch_add(1, Ordering::SeqCst);
        drain_http_post(&mut sock2).await;
        let body = r#"{"access_token":"gho_after_400_retry"}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = sock2.write_all(resp.as_bytes()).await;
        let _ = sock2.shutdown().await;
    });
    let cfg = fixture_config(format!("http://{addr}"));
    let (_, _, poll_ep) = build_device_flow_endpoints(&cfg.github_base).unwrap();
    let deadline = compute_deadline(Duration::from_secs(5)).unwrap();
    let token = poll_device_token(&poll_ep, &cfg, "dev-1", Duration::ZERO, deadline)
        .await
        .unwrap();
    assert_eq!(token, "gho_after_400_retry");
    tokio::time::timeout(Duration::from_secs(2), srv)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}

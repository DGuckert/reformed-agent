use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;

use super::*;

struct StalledResolver {
    calls: Arc<AtomicUsize>,
}

impl reqwest::dns::Resolve for StalledResolver {
    fn resolve(&self, _name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(std::future::pending())
    }
}

fn default_test_policy() -> AuthHttpPolicy {
    AuthHttpPolicy::new(
        Duration::from_secs(3),
        Duration::from_secs(10),
        1024,
        "hermes-cli-test/1.0",
    )
}

fn expected_request_len(req: &[u8]) -> Option<usize> {
    let header_end = req.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
    let content_len = String::from_utf8_lossy(&req[..header_end])
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    Some(header_end + content_len)
}

async fn drain_http_request(sock: &mut tokio::net::TcpStream) {
    let mut req = Vec::new();
    let mut buf = [0u8; 64];
    loop {
        let n = sock.read(&mut buf).await.unwrap();
        req.extend_from_slice(&buf[..n]);
        if n == 0 || expected_request_len(&req).is_some_and(|need| req.len() >= need) {
            break;
        }
    }
}

async fn spawn_raw_http_once(response: Vec<u8>) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        drain_http_request(&mut sock).await;
        if !response.is_empty() {
            let _ = sock.write_all(&response).await;
        }
        let _ = sock.shutdown().await;
    });
    (format!("http://{addr}"), handle)
}

async fn spawn_stalled_http_once(
    prefix: Vec<u8>,
    entered: Arc<Notify>,
    release: Arc<Notify>,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        drain_http_request(&mut sock).await;
        if !prefix.is_empty() {
            let _ = sock.write_all(&prefix).await;
            let _ = sock.flush().await;
        }
        entered.notify_one();
        release.notified().await;
        let _ = sock.shutdown().await;
    });
    (format!("http://{addr}"), handle)
}

#[tokio::test]
async fn redirects_block_307_and_308_with_zero_target_hits() {
    let trap = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let trap_url = format!("http://{}", trap.local_addr().unwrap());
    let policy = default_test_policy();
    let deadline = compute_deadline(policy.total_timeout).unwrap();

    for (code, reason) in [
        (307u16, "Temporary Redirect"),
        (308u16, "Permanent Redirect"),
    ] {
        let resp = format!(
            "HTTP/1.1 {code} {reason}\r\nLocation: {trap_url}/steal\r\nContent-Length: 0\r\n\r\n"
        );
        let (url, srv) = spawn_raw_http_once(resp.into_bytes()).await;
        let ep = validate_http_url(&url, false).unwrap();
        let err = send_bounded_bytes(&ep, &policy, deadline, |c, u| c.get(u))
            .await
            .unwrap_err();
        assert_eq!(err, AuthHttpError::RedirectBlocked(code));
        let _ = srv.await;
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(50), trap.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn non_2xx_and_invalid_json_fail_without_body_leaks() {
    let policy = default_test_policy();
    let deadline = compute_deadline(policy.total_timeout).unwrap();

    let r500 = b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 13\r\n\r\nsecret-canary";
    let (u500, s500) = spawn_raw_http_once(r500.to_vec()).await;
    let ep500 = validate_http_url(&u500, false).unwrap();
    let err = send_bounded_bytes(&ep500, &policy, deadline, |c, u| c.get(u))
        .await
        .unwrap_err();
    assert_eq!(err, AuthHttpError::HttpStatus(500));
    assert!(!err.to_string().contains("secret-canary"));
    let _ = s500.await;

    let bad_json = b"HTTP/1.1 200 OK\r\nContent-Length: 14\r\n\r\n{bad-secret-js";
    let (uj, sj) = spawn_raw_http_once(bad_json.to_vec()).await;
    let epj = validate_http_url(&uj, false).unwrap();
    let err = send_bounded_json::<Value>(&epj, &policy, deadline, |c, u| c.get(u))
        .await
        .unwrap_err();
    assert_eq!(err, AuthHttpError::InvalidJson);
    assert!(!err.to_string().contains("bad-secret-js"));
    let _ = sj.await;
}

#[tokio::test]
async fn transport_disconnect_and_invalid_client_builder_fail_closed() {
    let policy = default_test_policy();
    let deadline = compute_deadline(policy.total_timeout).unwrap();
    let (udrop, sdrop) = spawn_raw_http_once(Vec::new()).await;
    let ep = validate_http_url(&udrop, false).unwrap();
    assert_eq!(
        send_bounded_bytes(&ep, &policy, deadline, |c, u| c.get(u)).await,
        Err(AuthHttpError::Transport)
    );
    let _ = sdrop.await;

    let mut bad_ua = policy;
    bad_ua.user_agent = "bad\nua";
    let ep2 = validate_http_url("http://127.0.0.1:9", false).unwrap();
    assert_eq!(
        send_bounded_bytes(&ep2, &bad_ua, deadline, |c, u| c.get(u)).await,
        Err(AuthHttpError::ClientBuild)
    );
}

#[tokio::test]
async fn body_caps_and_truncated_chunk_stream_enforce_exact_limits() {
    let mut policy = default_test_policy();
    policy.max_response_bytes = 16;
    let deadline = compute_deadline(policy.total_timeout).unwrap();

    let exact = [
        b"HTTP/1.1 200 OK\r\nContent-Length: 16\r\n\r\n".as_slice(),
        br#"{"ok":123456789}"#,
    ]
    .concat();
    let (ue, se) = spawn_raw_http_once(exact).await;
    let epe = validate_http_url(&ue, false).unwrap();
    let val: Value = send_bounded_json(&epe, &policy, deadline, |c, u| c.get(u))
        .await
        .unwrap();
    assert_eq!(val["ok"], json!(123456789));
    let _ = se.await;

    for (resp, expected) in [
        (
            b"HTTP/1.1 200 OK\r\nContent-Length: 17\r\n\r\n12345678901234567".to_vec(),
            AuthHttpError::BodyTooLarge(16),
        ),
        (
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n11\r\n12345678901234567\r\n0\r\n\r\n".to_vec(),
            AuthHttpError::BodyTooLarge(16),
        ),
        (
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n10\r\nabc".to_vec(),
            AuthHttpError::Transport,
        ),
    ] {
        let (u, s) = spawn_raw_http_once(resp).await;
        let ep = validate_http_url(&u, false).unwrap();
        assert_eq!(
            send_bounded_bytes(&ep, &policy, deadline, |c, u| c.get(u)).await,
            Err(expected)
        );
        let _ = s.await;
    }
}

#[tokio::test]
async fn dns_and_header_stalls_expire_deterministically() {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut dns_policy = default_test_policy();
    dns_policy.connect_timeout = Duration::from_millis(80);
    dns_policy.test_hooks.disable_proxy = true;
    dns_policy.test_hooks.dns_resolver = Some(Arc::new(StalledResolver {
        calls: Arc::clone(&calls),
    }));
    let d_dns = compute_deadline(Duration::from_secs(4)).unwrap();
    let dns_ep = validate_http_url("https://stalled.invalid", false).unwrap();
    assert_eq!(
        send_bounded_bytes(&dns_ep, &dns_policy, d_dns, |c, u| c.get(u)).await,
        Err(AuthHttpError::TimedOut)
    );
    assert!(calls.load(Ordering::SeqCst) >= 1);

    let (h_ent, h_rel) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (h_url, h_srv) =
        spawn_stalled_http_once(Vec::new(), Arc::clone(&h_ent), Arc::clone(&h_rel)).await;
    let h_ep = validate_http_url(&h_url, false).unwrap();
    let h_task = tokio::spawn(async move {
        let p = default_test_policy();
        let d = compute_deadline(Duration::from_millis(900)).unwrap();
        send_bounded_bytes(&h_ep, &p, d, |c, u| c.get(u)).await
    });
    tokio::time::timeout(Duration::from_secs(2), h_ent.notified())
        .await
        .unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), h_task)
            .await
            .unwrap()
            .unwrap(),
        Err(AuthHttpError::TimedOut)
    );
    h_rel.notify_one();
    tokio::time::timeout(Duration::from_secs(2), h_srv)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn chunk_stall_expires_after_first_chunk_notification() {
    let (c_ent, c_rel) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let chunk_seen = Arc::new(Notify::new());
    let prefix = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\n{\r\n".to_vec();
    let (c_url, c_srv) =
        spawn_stalled_http_once(prefix, Arc::clone(&c_ent), Arc::clone(&c_rel)).await;
    let c_ep = validate_http_url(&c_url, false).unwrap();
    let seen_hook = Arc::clone(&chunk_seen);
    let c_task = tokio::spawn(async move {
        let mut p = default_test_policy();
        p.test_hooks.first_chunk_notify = Some(seen_hook);
        let d = compute_deadline(Duration::from_millis(900)).unwrap();
        send_bounded_bytes(&c_ep, &p, d, |c, u| c.get(u)).await
    });
    tokio::time::timeout(Duration::from_secs(2), chunk_seen.notified())
        .await
        .unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), c_task)
            .await
            .unwrap()
            .unwrap(),
        Err(AuthHttpError::TimedOut)
    );
    c_rel.notify_one();
    tokio::time::timeout(Duration::from_secs(2), c_srv)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn post_eof_deadline_recheck_fails_closed() {
    let (e_ent, e_rel) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let eof_flag = Arc::new(AtomicBool::new(false));
    let ok_resp = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}".to_vec();
    let (e_url, e_srv) = spawn_raw_http_once(ok_resp).await;
    let e_ep = validate_http_url(&e_url, false).unwrap();
    let (ent_h, rel_h, flag_h) = (
        Arc::clone(&e_ent),
        Arc::clone(&e_rel),
        Arc::clone(&eof_flag),
    );
    let e_task = tokio::spawn(async move {
        let mut p = default_test_policy();
        p.test_hooks.eof_reached = Some(flag_h);
        p.test_hooks.post_eof_gate = Some((ent_h, rel_h));
        let d = compute_deadline(Duration::from_millis(700)).unwrap();
        send_bounded_bytes(&e_ep, &p, d, |c, u| c.get(u)).await
    });
    tokio::time::timeout(Duration::from_secs(2), e_ent.notified())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(900)).await;
    e_rel.notify_one();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), e_task)
            .await
            .unwrap()
            .unwrap(),
        Err(AuthHttpError::TimedOut)
    );
    assert!(eof_flag.load(Ordering::Acquire));
    tokio::time::timeout(Duration::from_secs(2), e_srv)
        .await
        .unwrap()
        .unwrap();
}

async fn verify_https_loopback_bypasses_proxy(policy: &AuthHttpPolicy, deadline: Instant) {
    let https_hits = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits_ref = Arc::clone(&https_hits);
    let srv = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        hits_ref.fetch_add(1, Ordering::SeqCst);
        let _ = sock.shutdown().await;
    });
    let ep = validate_http_url(&format!("https://127.0.0.1:{port}/tls"), false).unwrap();
    assert_eq!(
        send_bounded_bytes(&ep, policy, deadline, |c, u| c.get(u)).await,
        Err(AuthHttpError::Transport)
    );
    let _ = srv.await;
    assert_eq!(https_hits.load(Ordering::SeqCst), 1);
}

async fn run_proxy_child_assertions() {
    let ctl = reqwest::Client::builder()
        .build()
        .unwrap()
        .get("http://127.0.0.1:9/control")
        .send()
        .await
        .unwrap();
    assert_eq!(ctl.status(), reqwest::StatusCode::OK);

    let ok_http = b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n{\"ok\":123}".to_vec();
    let policy = default_test_policy();
    let deadline = compute_deadline(policy.total_timeout).unwrap();
    let (loop_url, loop_srv) = spawn_raw_http_once(ok_http.clone()).await;
    let ep1 = validate_http_url(&loop_url, false).unwrap();
    let v: Value = send_bounded_json(&ep1, &policy, deadline, |c, u| c.get(u))
        .await
        .unwrap();
    assert_eq!(v["ok"], json!(123));
    let _ = loop_srv.await;

    let (lh_url, lh_srv) = spawn_raw_http_once(ok_http).await;
    let lh_port = validate_http_url(&lh_url, false)
        .unwrap()
        .port_or_known_default();
    let lh_calls = Arc::new(AtomicUsize::new(0));
    let mut lh_policy = policy.clone();
    lh_policy.test_hooks.dns_resolver = Some(Arc::new(StalledResolver {
        calls: Arc::clone(&lh_calls),
    }));
    let ep2 = validate_http_url(&format!("http://localhost:{lh_port}/ok"), false).unwrap();
    let v2: Value = send_bounded_json(&ep2, &lh_policy, deadline, |c, u| c.get(u))
        .await
        .unwrap();
    assert_eq!(v2["ok"], json!(123));
    assert_eq!(lh_calls.load(Ordering::SeqCst), 0);
    let _ = lh_srv.await;
    verify_https_loopback_bypasses_proxy(&policy, deadline).await;
}

async fn spawn_proxy_control_server(
    hits: Arc<AtomicUsize>,
) -> (String, tokio::task::JoinHandle<TcpListener>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_url = format!("http://{}", listener.local_addr().unwrap());
    let srv = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        hits.fetch_add(1, Ordering::SeqCst);
        drain_http_request(&mut sock).await;
        let _ = sock
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
            .await;
        let _ = sock.shutdown().await;
        listener
    });
    (proxy_url, srv)
}

#[tokio::test]
async fn loopback_http_and_https_bypass_proxies_and_pin_localhost_in_subprocess() {
    const MARKER: &str = "AUTH_HTTP_PROXY_CHILD_OK";
    if std::env::var_os("HERMES_CLI_AUTH_HTTP_PROXY_CHILD").is_some() {
        run_proxy_child_assertions().await;
        println!("{MARKER}");
        return;
    }
    let hits = Arc::new(AtomicUsize::new(0));
    let (proxy_url, proxy_srv) = spawn_proxy_control_server(Arc::clone(&hits)).await;
    let exe = std::env::current_exe().unwrap(); // nosemgrep: rust.lang.security.current-exe.current-exe
    let (_, module) = module_path!().split_once("::").unwrap();
    let test_name =
        format!("{module}::loopback_http_and_https_bypass_proxies_and_pin_localhost_in_subprocess");
    let out = tokio::process::Command::new(&exe)
        .args(["--exact", &test_name, "--nocapture", "--color=never"])
        .env_remove("REQUEST_METHOD")
        .env("HERMES_CLI_AUTH_HTTP_PROXY_CHILD", "1")
        .env("HTTP_PROXY", &proxy_url)
        .env("HTTPS_PROXY", &proxy_url)
        .env("ALL_PROXY", &proxy_url)
        .env("NO_PROXY", "")
        .env("no_proxy", "")
        .kill_on_drop(true)
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains(MARKER));
    let trap = tokio::time::timeout(Duration::from_secs(2), proxy_srv)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), trap.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn extra_status_preserves_transport_body_too_large_and_timeout_errors() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ep = validate_http_url(&format!("http://{addr}/oauth"), false).unwrap();
    let policy = AuthHttpPolicy::new(
        Duration::from_millis(200),
        Duration::from_millis(200),
        16,
        "reformed-test",
    );
    let srv = tokio::spawn(async move {
        let mut buf = [0u8; 512];
        // 1. Interrupted chunked HTTP 400 -> Transport
        let (mut s1, _) = listener.accept().await.unwrap();
        let _ = s1.read(&mut buf).await;
        let _ = s1
            .write_all(b"HTTP/1.1 400 Bad Request\r\nTransfer-Encoding: chunked\r\n\r\n10\r\nabc")
            .await;
        let _ = s1.shutdown().await;
        // 2. Oversized HTTP 400 -> BodyTooLarge
        let (mut s2, _) = listener.accept().await.unwrap();
        let _ = s2.read(&mut buf).await;
        let _ = s2
            .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 32\r\n\r\n0123456789abcdef0123456789abcdef")
            .await;
        let _ = s2.shutdown().await;
        // 3. Stalled HTTP 400 -> TimedOut
        let (mut s3, _) = listener.accept().await.unwrap();
        let _ = s3.read(&mut buf).await;
        let _ = s3
            .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 10\r\n\r\nhi")
            .await;
        tokio::time::sleep(Duration::from_millis(400)).await;
    });
    let d1 = compute_deadline(Duration::from_secs(2)).unwrap();
    assert_eq!(
        send_bounded_bytes_with_status(&ep, &policy, d1, Some(400), |c, u| c.get(u)).await,
        Err(AuthHttpError::Transport)
    );
    let d2 = compute_deadline(Duration::from_secs(2)).unwrap();
    assert_eq!(
        send_bounded_bytes_with_status(&ep, &policy, d2, Some(400), |c, u| c.get(u)).await,
        Err(AuthHttpError::BodyTooLarge(16))
    );
    let d3 = compute_deadline(Duration::from_millis(120)).unwrap();
    assert_eq!(
        send_bounded_bytes_with_status(&ep, &policy, d3, Some(400), |c, u| c.get(u)).await,
        Err(AuthHttpError::TimedOut)
    );
    srv.abort();
}

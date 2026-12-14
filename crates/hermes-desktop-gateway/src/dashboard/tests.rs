//! One test per control at least: each asserts the exact status and headers, so a mutant that
//! loosens a check fails here. Requests go over a real socket, so `Host`, `Origin` and lengths are
//! exactly what a browser or an attacker could send.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::auth::{self, Sessions};
use super::*;

/// Planted in `config.yaml` and `.env`; no page may ever show it.
const CANARY: &str = "canary-secret-6b1d0c9e";

fn running(_home: &Path) -> Option<u32> {
    Some(4242)
}

fn stopped(_home: &Path) -> Option<u32> {
    None
}

struct Served {
    home: tempfile::TempDir,
    dashboard: Arc<Dashboard>,
    addr: SocketAddr,
    stop: tokio::sync::oneshot::Sender<()>,
    task: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Served {
    async fn start(config: &str, gateway: GatewayProbe) -> Served {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.yaml"), config).unwrap();
        let listener = bind("127.0.0.1", 0).unwrap();
        let addr = listener.local_addr().unwrap();
        let dashboard = Arc::new(Dashboard::new(home.path().to_path_buf(), addr, gateway));
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(serve(listener, Arc::clone(&dashboard), async move {
            let _ = stopped.await;
        }));
        Served {
            home,
            dashboard,
            addr,
            stop,
            task,
        }
    }

    fn host(&self) -> String {
        self.addr.to_string()
    }

    fn origin(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn ticket(&self, checked: bool) -> String {
        let link = self.dashboard.launch_link(checked).unwrap();
        link.split_once("#ticket=").unwrap().1.to_string()
    }

    /// A request with this listener's `Host` and the given extra headers.
    async fn call(&self, method: &str, path: &str, extra: &[(&str, &str)]) -> Reply {
        let host = self.host();
        let mut headers = vec![("Host", host.as_str())];
        headers.extend_from_slice(extra);
        send(self.addr, method, path, &headers).await
    }

    /// A same-origin `POST`, as the launch page or the sign-out form sends it.
    async fn post(&self, path: &str, extra: &[(&str, &str)]) -> Reply {
        let origin = self.origin();
        let mut headers = vec![("Origin", origin.as_str())];
        headers.extend_from_slice(extra);
        self.call("POST", path, &headers).await
    }

    async fn redeem(&self, ticket: &str) -> Reply {
        self.post("/launch/redeem", &[("X-Dashboard-Ticket", ticket)])
            .await
    }

    /// Signs in with a fresh printed ticket; the `Cookie` header value.
    async fn sign_in(&self) -> String {
        let reply = self.redeem(&self.ticket(false)).await;
        assert_eq!(reply.status, 204, "{}", reply.head);
        let cookie = reply.header("set-cookie").unwrap();
        cookie.split(';').next().unwrap().to_string()
    }

    async fn stop(self) {
        self.stop.send(()).unwrap();
        self.task.await.unwrap().unwrap();
    }
}

struct Reply {
    status: u16,
    head: String,
    body: String,
}

impl Reply {
    fn header(&self, name: &str) -> Option<String> {
        self.head.lines().skip(1).find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name)
                .then(|| value.trim().to_string())
        })
    }

    /// The headers every response carries, refusals included.
    fn assert_hardened(&self) {
        assert_eq!(
            self.header("x-content-type-options").as_deref(),
            Some("nosniff")
        );
        assert_eq!(
            self.header("referrer-policy").as_deref(),
            Some("no-referrer")
        );
        assert_eq!(self.header("cache-control").as_deref(), Some("no-store"));
        assert!(
            !self.head.to_ascii_lowercase().contains("access-control-"),
            "no CORS header: {}",
            self.head
        );
    }

    /// [`Reply::assert_hardened`] with the strict policy (every page but the launch page).
    fn assert_strict(&self) {
        self.assert_hardened();
        assert_eq!(
            self.header("content-security-policy").as_deref(),
            Some(POLICY)
        );
    }
}

async fn send(addr: SocketAddr, method: &str, path: &str, headers: &[(&str, &str)]) -> Reply {
    let mut request = format!("{method} {path} HTTP/1.1\r\nConnection: close\r\n");
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    send_raw(addr, &request).await
}

async fn send_raw(addr: SocketAddr, request: &str) -> Reply {
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).await.unwrap();
    let text = String::from_utf8(bytes).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    Reply {
        status,
        head: head.to_string(),
        body: body.to_string(),
    }
}

const PLAIN_CONFIG: &str = "model: status-model\n";

#[test]
fn a_non_loopback_bind_is_refused_before_anything_binds() {
    for host in ["0.0.0.0", "::", "192.0.2.1", "example.com", "", "127.0.0.2"] {
        let refused = bind(host, 0).unwrap_err();
        assert!(refused.contains("loopback only"), "{host}: {refused}");
    }
    let local = bind(" localhost ", 0).unwrap();
    assert_eq!(
        local.local_addr().unwrap().ip(),
        IpAddr::from(Ipv4Addr::LOCALHOST)
    );
    // ::1 binds where this machine has IPv6 loopback.
    match bind("::1", 0) {
        Ok(v6) => assert_eq!(
            v6.local_addr().unwrap().ip(),
            IpAddr::from(Ipv6Addr::LOCALHOST)
        ),
        Err(e) => assert!(e.contains("cannot bind the dashboard to [::1]:0"), "{e}"),
    }
    let taken = local.local_addr().unwrap().port();
    let refused = bind("127.0.0.1", taken).unwrap_err();
    assert!(
        refused.starts_with("cannot bind the dashboard to 127.0.0.1:"),
        "{refused}"
    );
}

#[test]
fn every_template_is_named_html_so_it_is_escaped() {
    let dashboard = Dashboard::new(".".into(), "127.0.0.1:9119".parse().unwrap(), stopped);
    let names: Vec<&str> = dashboard
        .templates
        .templates()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(names.len(), TEMPLATES.len());
    for name in names {
        assert!(name.ends_with(".html"), "{name}");
    }
    let missing = dashboard.page(StatusCode::OK, "absent.html", context! {});
    assert_eq!(missing.status(), StatusCode::INTERNAL_SERVER_ERROR);
}

#[test]
fn a_launch_link_names_this_listener_and_a_43_character_ticket() {
    let dashboard = Dashboard::new(".".into(), "127.0.0.1:9119".parse().unwrap(), stopped);
    let link = dashboard.launch_link(false).unwrap();
    let ticket = link
        .strip_prefix("http://127.0.0.1:9119/launch#ticket=")
        .unwrap();
    assert_eq!(ticket.len(), 43);
    assert!(ticket
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
    // A printed ticket spends without the owner check; a launcher's needs it.
    assert_eq!(
        dashboard.tickets.take_handoff(ticket, || false),
        Some(GENERATION)
    );
    let launch = dashboard.launch_link(true).unwrap();
    let launch = launch.split_once("#ticket=").unwrap().1;
    assert_eq!(dashboard.tickets.take_handoff(launch, || false), None);
    assert_eq!(
        dashboard.tickets.take_handoff(launch, || true),
        Some(GENERATION)
    );
}

#[test]
fn a_body_over_the_limit_or_of_unstated_length_is_unbounded() {
    let with = |pairs: &[(header::HeaderName, &str)]| {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.append(name, value.parse().unwrap());
        }
        unbounded_body(&headers)
    };
    assert!(!with(&[]));
    assert!(!with(&[(header::CONTENT_LENGTH, "16384")]));
    assert!(with(&[(header::CONTENT_LENGTH, "16385")]));
    assert!(with(&[(header::TRANSFER_ENCODING, "chunked")]));
}

#[test]
fn sessions_end_when_idle_too_long_past_their_lifetime_or_signed_out() {
    let sessions = Sessions::default();
    let t0 = Instant::now();
    let idle = sessions.start(t0);
    assert!(sessions.check(&idle, t0 + auth::IDLE - Duration::from_secs(1)));
    // Using it restarts the idle clock.
    assert!(sessions.check(&idle, t0 + auth::IDLE + Duration::from_secs(1)));
    let late = t0 + auth::IDLE + Duration::from_secs(1) + auth::IDLE;
    assert!(!sessions.check(&idle, late), "idle for exactly IDLE");

    // Kept busy, a session still ends at its lifetime.
    let busy = sessions.start(t0);
    let mut now = t0;
    while now + auth::IDLE / 2 < t0 + auth::LIFETIME {
        now += auth::IDLE / 2;
        assert!(sessions.check(&busy, now));
    }
    assert!(!sessions.check(&busy, t0 + auth::LIFETIME));

    let ended = sessions.start(t0);
    sessions.end(&ended);
    assert!(!sessions.check(&ended, t0));
    assert!(!sessions.check("", t0));
}

#[test]
fn a_new_session_past_the_cap_ends_the_oldest() {
    let sessions = Sessions::default();
    let t0 = Instant::now();
    let ids: Vec<String> = (0..auth::MAX_SESSIONS)
        .map(|_| sessions.start(t0))
        .collect();
    for id in &ids {
        assert!(sessions.check(id, t0));
    }
    let newest = sessions.start(t0);
    assert!(!sessions.check(&ids[0], t0), "the oldest ended");
    assert!(sessions.check(&ids[1], t0));
    assert!(sessions.check(&newest, t0));
}

#[test]
fn failed_redemptions_are_limited_per_window() {
    let failures = auth::Failures::default();
    let t0 = Instant::now();
    for _ in 0..auth::MAX_FAILURES - 1 {
        assert_eq!(failures.attempt(t0, || false), Some(false));
    }
    assert_eq!(
        failures.attempt(t0, || true),
        Some(true),
        "a success is not counted"
    );
    assert_eq!(failures.attempt(t0, || false), Some(false));
    let unchecked = failures.attempt(t0, || panic!("not attempted past the limit"));
    assert_eq!(unchecked, None);
    let almost = t0 + auth::WINDOW - Duration::from_secs(1);
    assert_eq!(failures.attempt(almost, || true), None);
    assert_eq!(failures.attempt(t0 + auth::WINDOW, || true), Some(true));
}

#[test]
fn the_session_cookie_is_found_by_its_exact_name() {
    let with = |values: &[&str]| {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append(header::COOKIE, value.parse().unwrap());
        }
        auth::session_cookie(&headers).map(str::to_string)
    };
    assert_eq!(with(&[]), None);
    assert_eq!(with(&["ra_dashboard=abc"]).as_deref(), Some("abc"));
    assert_eq!(
        with(&["a=1; ra_dashboard=abc; b=2"]).as_deref(),
        Some("abc")
    );
    assert_eq!(with(&["a=1", "ra_dashboard=abc"]).as_deref(), Some("abc"));
    assert_eq!(with(&["xra_dashboard=abc; ra_dashboard2=def"]), None);
    assert_eq!(
        auth::cookie("abc"),
        "ra_dashboard=abc; HttpOnly; SameSite=Strict; Path=/"
    );
    assert!(auth::CLEARED.starts_with(&format!("{}=;", auth::COOKIE)));
}

#[tokio::test]
async fn a_wrong_host_or_port_is_refused_on_every_route() {
    let served = Served::start(PLAIN_CONFIG, stopped).await;
    let port = served.addr.port();
    for path in ["/", "/launch", "/static/dashboard.css", "/absent"] {
        for host in [
            format!("evil.example:{port}"),
            "127.0.0.1:1".to_string(),
            format!("127.0.0.2:{port}"),
            "127.0.0.1".to_string(),
        ] {
            let reply = send(served.addr, "GET", path, &[("Host", host.as_str())]).await;
            assert_eq!(reply.status, 403, "{path} {host}");
            reply.assert_strict();
        }
    }
    let ok = send(
        served.addr,
        "GET",
        "/launch",
        &[("Host", format!("localhost:{port}").as_str())],
    )
    .await;
    assert_eq!(ok.status, 200);
    served.stop().await;
}

#[tokio::test]
async fn an_unsafe_method_needs_this_exact_origin() {
    let served = Served::start(PLAIN_CONFIG, stopped).await;
    let port = served.addr.port();
    let foreign = [
        None,
        Some("null".to_string()),
        Some("http://evil.example".to_string()),
        Some(format!("http://127.0.0.1:{}", port.wrapping_add(1))),
        Some(format!("https://127.0.0.1:{port}")),
        Some(format!("http://localhost:{port}")),
    ];
    for (method, path) in [
        ("POST", "/logout"),
        ("POST", "/launch/redeem"),
        ("POST", "/absent"),
        ("PUT", "/"),
        ("DELETE", "/"),
        ("PATCH", "/logout"),
        ("OPTIONS", "/launch/redeem"),
    ] {
        for origin in &foreign {
            let mut headers = vec![("Access-Control-Request-Method", "POST")];
            if let Some(origin) = origin {
                headers.push(("Origin", origin.as_str()));
            }
            let reply = served.call(method, path, &headers).await;
            assert_eq!(reply.status, 403, "{method} {path} from {origin:?}");
            reply.assert_strict();
        }
    }
    // The right origin from a page the browser says is another site.
    for site in ["cross-site", "same-site", "none"] {
        let reply = served.post("/logout", &[("Sec-Fetch-Site", site)]).await;
        assert_eq!(reply.status, 403, "{site}");
    }
    for extra in [&[][..], &[("Sec-Fetch-Site", "same-origin")][..]] {
        let reply = served.post("/logout", extra).await;
        assert_eq!(reply.status, 303);
        assert_eq!(reply.header("location").as_deref(), Some("/"));
        assert_eq!(reply.header("set-cookie").as_deref(), Some(auth::CLEARED));
        reply.assert_strict();
    }
    // A redemption with the right origin and a live ticket passes the same guard.
    let reply = served.redeem(&served.ticket(false)).await;
    assert_eq!(reply.status, 204);
    served.stop().await;
}

#[tokio::test]
async fn a_launch_ticket_buys_one_strict_http_only_session() {
    let served = Served::start(PLAIN_CONFIG, stopped).await;
    let ticket = served.ticket(false);
    let first = served.redeem(&ticket).await;
    assert_eq!(first.status, 204);
    first.assert_strict();
    let cookie = first.header("set-cookie").unwrap();
    let id = cookie
        .strip_prefix("ra_dashboard=")
        .and_then(|rest| rest.strip_suffix("; HttpOnly; SameSite=Strict; Path=/"))
        .unwrap();
    assert_eq!(id.len(), 43, "{cookie}");
    assert!(!cookie.to_ascii_lowercase().contains("max-age"), "{cookie}");
    assert!(!cookie.to_ascii_lowercase().contains("expires"), "{cookie}");

    let replayed = served.redeem(&ticket).await;
    assert_eq!(replayed.status, 403, "a ticket works once");
    assert_eq!(replayed.header("set-cookie"), None);
    replayed.assert_strict();
    let missing = served.post("/launch/redeem", &[]).await;
    assert_eq!(missing.status, 403);
    served.stop().await;
}

#[tokio::test]
async fn an_expired_ticket_is_refused() {
    let served = Served::start(PLAIN_CONFIG, stopped).await;
    let almost = served.ticket(false);
    served
        .dashboard
        .tickets
        .backdate(handoff::LAUNCH_TTL - Duration::from_secs(1));
    assert_eq!(served.redeem(&almost).await.status, 204);
    let expired = served.ticket(false);
    served.dashboard.tickets.backdate(handoff::LAUNCH_TTL);
    let reply = served.redeem(&expired).await;
    assert_eq!(reply.status, 403);
    assert_eq!(reply.header("set-cookie"), None);
    served.stop().await;
}

/// A connection with no `/proc` row (none on this machine joins these 2 ports) is no user's.
#[test]
fn an_unknown_connection_is_not_this_users() {
    let client: SocketAddr = "127.0.0.1:1".parse().unwrap();
    let server: SocketAddr = "127.0.0.1:2".parse().unwrap();
    assert!(!same_user(client, server));
}

/// Linux reads the redeeming connection's owner from `/proc`: this test's own connection passes.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_launchers_ticket_is_spent_by_a_connection_of_this_user() {
    let served = Served::start(PLAIN_CONFIG, stopped).await;
    let reply = served.redeem(&served.ticket(true)).await;
    assert_eq!(reply.status, 204, "{}", reply.head);
    served.stop().await;
}

#[tokio::test]
async fn the_eleventh_failed_redemption_in_a_minute_is_refused_unchecked() {
    let served = Served::start(PLAIN_CONFIG, stopped).await;
    for attempt in 0..auth::MAX_FAILURES {
        let reply = served.redeem(&format!("wrong-{attempt}")).await;
        assert_eq!(reply.status, 403, "attempt {attempt}");
    }
    let ticket = served.ticket(false);
    let limited = served.redeem(&ticket).await;
    assert_eq!(limited.status, 429);
    limited.assert_strict();
    assert_eq!(
        served.dashboard.tickets.take_handoff(&ticket, || true),
        Some(GENERATION),
        "the limited request did not spend the ticket"
    );
    served.stop().await;
}

#[tokio::test]
async fn a_missing_wrong_or_signed_out_cookie_gets_the_sign_in_again_page() {
    let served = Served::start(PLAIN_CONFIG, stopped).await;
    let missing = served.call("GET", "/", &[]).await;
    assert_eq!(missing.status, 401);
    missing.assert_strict();
    assert!(missing.body.contains("Sign in again"), "{}", missing.body);
    assert!(missing.body.contains("reformed dashboard"));
    assert!(
        !missing.body.contains("Sign out"),
        "no sign-out form while signed out"
    );
    let wrong = format!("ra_dashboard={}", handoff::random_token());
    assert_eq!(
        served
            .call("GET", "/", &[("Cookie", wrong.as_str())])
            .await
            .status,
        401
    );

    let cookie = served.sign_in().await;
    let page = served
        .call("GET", "/", &[("Cookie", cookie.as_str())])
        .await;
    assert_eq!(page.status, 200);
    let out = served.post("/logout", &[("Cookie", cookie.as_str())]).await;
    assert_eq!(out.status, 303);
    let after = served
        .call("GET", "/", &[("Cookie", cookie.as_str())])
        .await;
    assert_eq!(after.status, 401, "the old cookie no longer works");
    served.stop().await;
}

#[tokio::test]
async fn an_oversized_or_chunked_body_is_refused_unread() {
    let served = Served::start(PLAIN_CONFIG, stopped).await;
    let host = served.host();
    let origin = served.origin();
    let too_long = (MAX_BODY + 1).to_string();
    for method in ["POST", "GET"] {
        let reply = served
            .call(
                method,
                "/logout",
                &[
                    ("Origin", origin.as_str()),
                    ("Content-Length", too_long.as_str()),
                ],
            )
            .await;
        assert_eq!(reply.status, 413, "{method}");
        reply.assert_strict();
    }
    let chunked = send_raw(
        served.addr,
        &format!(
            "POST /logout HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\n\
             Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n0\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(chunked.status, 413);
    served.stop().await;
}

#[tokio::test]
async fn the_launch_page_holds_no_credential_and_allows_only_its_script() {
    let served = Served::start(PLAIN_CONFIG, stopped).await;
    let ticket = served.ticket(false);
    let page = served.call("GET", "/launch", &[]).await;
    assert_eq!(page.status, 200);
    page.assert_hardened();
    assert_eq!(page.header("content-type").as_deref(), Some(HTML));
    let policy = page.header("content-security-policy").unwrap();
    assert!(
        policy.starts_with("default-src 'none'; script-src 'nonce-"),
        "{policy}"
    );
    assert!(policy.contains("form-action 'none'"), "{policy}");
    assert!(policy.contains("frame-ancestors 'none'"), "{policy}");
    assert!(page.body.contains("fetch('/launch/redeem'"));
    assert!(!page.body.contains(&ticket));
    served.stop().await;
}

#[tokio::test]
async fn the_status_page_shows_the_gateway_and_escapes_what_config_sets() {
    let config = "model: \"<script>alert(1)</script>\"\n\
                  platforms:\n  \"<b>chat</b>\":\n    enabled: true\n  webhook:\n    enabled: false\n";
    let served = Served::start(config, running).await;
    let cookie = served.sign_in().await;
    let page = served
        .call("GET", "/", &[("Cookie", cookie.as_str())])
        .await;
    assert_eq!(page.status, 200, "{}", page.body);
    page.assert_strict();
    assert_eq!(page.header("content-type").as_deref(), Some(HTML));
    assert!(page.body.contains("running (PID 4242)"), "{}", page.body);
    assert!(page.body.contains(env!("CARGO_PKG_VERSION")));
    assert!(
        page.body.contains("&lt;script&gt;alert(1)"),
        "{}",
        page.body
    );
    assert!(page.body.contains("&lt;b&gt;chat"), "{}", page.body);
    assert!(!page.body.contains("<script>alert"));
    assert!(!page.body.contains("<b>chat"));
    assert!(
        !page.body.contains("webhook"),
        "a disabled platform is not listed"
    );
    assert!(page.body.contains("action=\"/logout\""));
    served.stop().await;

    // Enabled platforms are listed in name order, whatever order the map holds them in.
    let sorted = "model: status-model\nplatforms:\n  echo: {enabled: true}\n  \
                  charlie: {enabled: true}\n  alpha: {enabled: true}\n  \
                  delta: {enabled: true}\n  bravo: {enabled: true}\n";
    let served = Served::start(sorted, stopped).await;
    let cookie = served.sign_in().await;
    let page = served
        .call("GET", "/", &[("Cookie", cookie.as_str())])
        .await;
    assert!(page.body.contains("not running"), "{}", page.body);
    assert!(page.body.contains("status-model"));
    assert!(
        page.body.contains("alpha, bravo, charlie, delta, echo"),
        "{}",
        page.body
    );
    assert!(!page.body.contains("could not be read"));
    served.stop().await;

    let served = Served::start("model: [unclosed\n", stopped).await;
    let cookie = served.sign_in().await;
    let page = served
        .call("GET", "/", &[("Cookie", cookie.as_str())])
        .await;
    assert_eq!(page.status, 200);
    assert!(page.body.contains("could not be read"), "{}", page.body);
    assert!(page.body.contains("not set"));
    served.stop().await;
}

#[tokio::test]
async fn no_page_shows_a_secret_from_config_or_env() {
    let config = format!(
        "model: canary-free-model\n\
         llm_providers:\n  planted:\n    base_url: http://127.0.0.1:1\n    api_key: {CANARY}\n\
         platforms:\n  api_server:\n    enabled: true\n    token: {CANARY}\n"
    );
    let served = Served::start(&config, stopped).await;
    std::fs::write(
        served.home.path().join(".env"),
        format!("OPENAI_API_KEY={CANARY}\nAPI_SERVER_KEY={CANARY}\n"),
    )
    .unwrap();
    let ticket = served.ticket(false);
    let cookie = served.sign_in().await;
    let id = cookie.strip_prefix("ra_dashboard=").unwrap().to_string();
    let signed_in = served
        .call("GET", "/", &[("Cookie", cookie.as_str())])
        .await;
    assert!(
        signed_in.body.contains("canary-free-model"),
        "config was read"
    );
    assert!(signed_in.body.contains("api_server"));
    let mut bodies = vec![signed_in.body];
    for path in [
        "/",
        "/launch",
        "/static/dashboard.css",
        "/static/../config.yaml",
        "/static/%2e%2e/config.yaml",
        "/static/..%2f.env",
        "/C:/Windows/win.ini",
        "/..%5cconfig.yaml",
        "/.env",
        "/config.yaml",
    ] {
        let reply = served
            .call("GET", path, &[("Cookie", cookie.as_str())])
            .await;
        if !["/", "/launch", "/static/dashboard.css"].contains(&path) {
            assert_eq!(reply.status, 404, "{path}");
            reply.assert_strict();
        }
        bodies.push(reply.body);
    }
    for body in &bodies {
        for secret in [CANARY, ticket.as_str(), id.as_str()] {
            assert!(!body.contains(secret), "a page showed {secret}: {body}");
        }
    }
    served.stop().await;
}

#[tokio::test]
async fn the_stylesheet_is_compiled_in() {
    let served = Served::start(PLAIN_CONFIG, stopped).await;
    let reply = served.call("GET", "/static/dashboard.css", &[]).await;
    assert_eq!(reply.status, 200);
    reply.assert_strict();
    assert_eq!(
        reply.header("content-type").as_deref(),
        Some("text/css; charset=utf-8")
    );
    assert_eq!(reply.body, STYLESHEET);
    served.stop().await;
}

use super::*;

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

/// Signs in to a dashboard serving `config` and returns its status page; the listener is stopped.
async fn status_page(config: &str, gateway: GatewayProbe) -> Reply {
    let served = Served::start(config, gateway).await;
    let cookie = served.sign_in().await;
    let page = served
        .call("GET", "/", &[("Cookie", cookie.as_str())])
        .await;
    served.stop().await;
    page
}

async fn assert_status_page_escapes_config() {
    let config = "model: \"<script>alert(1)</script>\"\n\
                  platforms:\n  \"<b>chat</b>\":\n    enabled: true\n  webhook:\n    enabled: false\n";
    let page = status_page(config, running).await;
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
}

async fn assert_status_page_sorts_platforms() {
    // Enabled platforms are listed in name order, whatever order the map holds them in.
    let sorted = "model: status-model\nplatforms:\n  echo: {enabled: true}\n  \
                  charlie: {enabled: true}\n  alpha: {enabled: true}\n  \
                  delta: {enabled: true}\n  bravo: {enabled: true}\n";
    let page = status_page(sorted, stopped).await;
    assert!(page.body.contains("not running"), "{}", page.body);
    assert!(page.body.contains("status-model"));
    assert!(
        page.body.contains("alpha, bravo, charlie, delta, echo"),
        "{}",
        page.body
    );
    assert!(!page.body.contains("could not be read"));
}

#[tokio::test]
async fn the_status_page_shows_the_gateway_and_escapes_what_config_sets() {
    assert_status_page_escapes_config().await;
    assert_status_page_sorts_platforms().await;

    let page = status_page("model: [unclosed\n", stopped).await;
    assert_eq!(page.status, 200);
    assert!(page.body.contains("could not be read"), "{}", page.body);
    assert!(page.body.contains("not set"));
}

#[tokio::test]
async fn oversized_config_yaml_is_skipped_on_status_page() {
    let mut giant = String::from("model: oversized-sentinel\n# ");
    giant.extend(std::iter::repeat_n('x', MAX_CONFIG_BYTES as usize + 1));
    let page = status_page(&giant, stopped).await;
    assert_eq!(page.status, 200);
    assert!(page.body.contains("could not be read"), "{}", page.body);
    assert!(!page.body.contains("oversized-sentinel"), "{}", page.body);
}

/// Every path the secrets test fetches with a valid session.
const SECRET_PATHS: [&str; 10] = [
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
];

/// The bodies of [`SECRET_PATHS`], each refused with 404 unless it is a real page.
async fn fetch_secret_paths(served: &Served, cookie: &str) -> Vec<String> {
    let mut bodies = Vec::new();
    for path in SECRET_PATHS {
        let reply = served.call("GET", path, &[("Cookie", cookie)]).await;
        if !["/", "/launch", "/static/dashboard.css"].contains(&path) {
            assert_eq!(reply.status, 404, "{path}");
            reply.assert_strict();
        }
        bodies.push(reply.body);
    }
    bodies
}

#[tokio::test]
async fn no_page_shows_a_secret_from_config_or_env() {
    let config = format!(
        "model: canary-free-model\n\
         llm_providers:\n  planted:\n    base_url: http://127.0.0.1:1\n    api_key: {CANARY}\n\
         platforms:\n  api_server:\n    enabled: true\n    token: {CANARY}\n"
    );
    let served = Served::start(&config, stopped).await;
    tokio::fs::write(
        served.home.path().join(".env"),
        format!("OPENAI_API_KEY={CANARY}\nAPI_SERVER_KEY={CANARY}\n"),
    )
    .await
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
    bodies.extend(fetch_secret_paths(&served, &cookie).await);
    for body in &bodies {
        assert!(
            !body.contains(CANARY),
            "a page showed the config and env canary"
        );
        assert!(
            !body.contains(ticket.as_str()),
            "a page showed the sign-in ticket"
        );
        assert!(!body.contains(id.as_str()), "a page showed the session id");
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

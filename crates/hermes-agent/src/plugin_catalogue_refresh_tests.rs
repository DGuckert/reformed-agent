//! Fetching the catalogue: origins, redirects, size and the cache.

use super::*;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn local(server: &MockServer) -> (String, String) {
    let host = server.address().ip().to_string();
    (server.uri(), host)
}

async fn mount(server: &MockServer, at: &str, response: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(response)
        .mount(server)
        .await;
}

fn redirect(to: &str) -> ResponseTemplate {
    ResponseTemplate::new(301).insert_header("Location", to)
}

fn body() -> String {
    json!({
        "generated_at": "2026-12-14T00:00:00Z",
        "entries": [entry_json("notes"), {"name": "Bad"}],
    })
    .to_string()
}

#[test]
fn the_official_origin_is_https_on_the_published_hosts_only() {
    assert_eq!(
        OFFICIAL.url,
        "https://hermes-agent.nousresearch.com/docs/api/plugin-catalog.json"
    );
    assert_eq!(
        OFFICIAL.hosts,
        ["hermes-agent.nousresearch.com", "nousresearch.github.io"]
    );
    const { assert!(!OFFICIAL.loopback_http) };
    assert_eq!(MAX_BYTES, 16 * 1024 * 1024);
    assert_eq!(MAX_REDIRECTS, 5);
}

#[tokio::test]
async fn refresh_follows_allowed_redirects_and_caches_what_parses() {
    let server = MockServer::start().await;
    let (uri, host) = local(&server);
    mount(&server, "/start", redirect("/catalog.json")).await;
    mount(
        &server,
        "/catalog.json",
        ResponseTemplate::new(200).set_body_string(body()),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache").join("plugin-catalog.json");
    let hosts = [host.as_str()];
    let origin = Origin {
        url: &format!("{uri}/start"),
        hosts: &hosts,
        loopback_http: true,
    };
    let refreshed = refresh_from(&cache, &origin).await.unwrap();
    assert_eq!(refreshed.host, host);
    assert_eq!(refreshed.catalogue.generated_at, "2026-12-14T00:00:00Z");
    assert_eq!(refreshed.catalogue.entries.len(), 1);
    assert_eq!(refreshed.catalogue.skipped, 1);
    assert_eq!(std::fs::read_to_string(&cache).unwrap(), body());
    assert_eq!(load_cached(&cache).unwrap(), Some(refreshed.catalogue));
}

#[tokio::test]
async fn refresh_refuses_plain_http_unless_the_origin_allows_loopback() {
    let server = MockServer::start().await;
    let (uri, host) = local(&server);
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body()))
        .expect(0)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("plugin-catalog.json");
    let hosts = [host.as_str()];
    let url = format!("{uri}/catalog.json");
    let origin = Origin {
        url: &url,
        hosts: &hosts,
        loopback_http: false,
    };
    let error = refresh_from(&cache, &origin).await.unwrap_err();
    assert!(
        matches!(&error, AgentError::Config(m) if m == &format!("refused {url}: the plugin catalogue is fetched over HTTPS only")),
        "{error:?}"
    );
    // A name for the loopback address is not an address, so not allowed.
    let named = url.replace(&host, "localhost");
    let hosts = ["localhost"];
    let origin = Origin {
        url: &named,
        hosts: &hosts,
        loopback_http: true,
    };
    let error = refresh_from(&cache, &origin).await.unwrap_err();
    assert!(
        matches!(&error, AgentError::Config(m) if m.ends_with("fetched over HTTPS only")),
        "{error:?}"
    );
    assert!(!cache.exists());
}

#[tokio::test]
async fn refresh_refuses_redirects_off_https_or_off_the_hosts() {
    let server = MockServer::start().await;
    let (uri, host) = local(&server);
    let port = server.address().port();
    mount(
        &server,
        "/to-http",
        redirect("http://plugins.example.invalid/c.json"),
    )
    .await;
    mount(&server, "/to-host", redirect("https://example.com/c.json")).await;
    mount(
        &server,
        "/to-loopback",
        redirect(&format!("http://127.0.0.2:{port}/c.json")),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("plugin-catalog.json");
    let hosts = [host.as_str()];
    for (start, expected) in [
        (
            "/to-http",
            "refused http://plugins.example.invalid/c.json: the plugin catalogue is fetched over HTTPS only".to_string(),
        ),
        (
            "/to-host",
            "refused https://example.com/c.json: example.com is not a plugin catalogue host".to_string(),
        ),
        (
            "/to-loopback",
            format!("refused http://127.0.0.2:{port}/c.json: 127.0.0.2 is not a plugin catalogue host"),
        ),
    ] {
        let url = format!("{uri}{start}");
        let origin = Origin {
            url: &url,
            hosts: &hosts,
            loopback_http: true,
        };
        let error = refresh_from(&cache, &origin).await.unwrap_err();
        assert!(
            matches!(&error, AgentError::Config(m) if m == &expected),
            "{start}: {error:?}"
        );
    }
    assert!(!cache.exists());
}

#[tokio::test]
async fn refresh_follows_at_most_5_redirects() {
    let server = MockServer::start().await;
    let (uri, host) = local(&server);
    for hop in 0..6 {
        mount(
            &server,
            &format!("/hop{hop}"),
            redirect(&format!("/hop{}", hop + 1)),
        )
        .await;
    }
    mount(
        &server,
        "/hop6",
        ResponseTemplate::new(200).set_body_string(body()),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("plugin-catalog.json");
    let hosts = [host.as_str()];
    let five = format!("{uri}/hop1");
    let origin = Origin {
        url: &five,
        hosts: &hosts,
        loopback_http: true,
    };
    assert_eq!(
        refresh_from(&cache, &origin)
            .await
            .unwrap()
            .catalogue
            .entries
            .len(),
        1
    );
    let six = format!("{uri}/hop0");
    let origin = Origin {
        url: &six,
        hosts: &hosts,
        loopback_http: true,
    };
    let error = refresh_from(&cache, &origin).await.unwrap_err();
    assert!(
        matches!(&error, AgentError::Config(m) if m == &format!("refused {uri}/hop5: more than 5 redirects")),
        "{error:?}"
    );
}

#[tokio::test]
async fn refresh_takes_16_mib_and_refuses_a_byte_more() {
    let server = MockServer::start().await;
    let (uri, host) = local(&server);
    let frame = json!({"entries": [entry_json("notes")], "pad": ""}).to_string();
    let pad = |size: usize| {
        let mut text = frame.clone();
        text.insert_str(text.len() - 2, &" ".repeat(size - frame.len()));
        text
    };
    mount(
        &server,
        "/exact",
        ResponseTemplate::new(200).set_body_string(pad(MAX_BYTES)),
    )
    .await;
    mount(
        &server,
        "/over",
        ResponseTemplate::new(200).set_body_string(pad(MAX_BYTES + 1)),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("plugin-catalog.json");
    let hosts = [host.as_str()];
    let exact = format!("{uri}/exact");
    let origin = Origin {
        url: &exact,
        hosts: &hosts,
        loopback_http: true,
    };
    refresh_from(&cache, &origin).await.unwrap();
    assert_eq!(std::fs::metadata(&cache).unwrap().len(), MAX_BYTES as u64);
    std::fs::write(&cache, body()).unwrap();
    let over = format!("{uri}/over");
    let origin = Origin {
        url: &over,
        hosts: &hosts,
        loopback_http: true,
    };
    let error = refresh_from(&cache, &origin).await.unwrap_err();
    assert!(
        matches!(&error, AgentError::Config(m) if m == &format!("refused {over}: the body is over 16777216 bytes")),
        "{error:?}"
    );
    assert_eq!(std::fs::read_to_string(&cache).unwrap(), body());
}

#[tokio::test]
async fn refresh_keeps_the_old_cache_when_the_fetch_or_body_fails() {
    let server = MockServer::start().await;
    let (uri, host) = local(&server);
    mount(
        &server,
        "/malformed",
        ResponseTemplate::new(200).set_body_string("{\"entries\": {"),
    )
    .await;
    mount(
        &server,
        "/binary",
        ResponseTemplate::new(200).set_body_bytes(vec![0xff, 0xfe]),
    )
    .await;
    mount(&server, "/missing", ResponseTemplate::new(404)).await;
    mount(&server, "/nowhere", ResponseTemplate::new(302)).await;
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("plugin-catalog.json");
    std::fs::write(&cache, body()).unwrap();
    let hosts = [host.as_str()];
    type Check = fn(&AgentError, &str) -> bool;
    let cases: [(&str, Check); 4] = [
        (
            "/malformed",
            |e, _| matches!(e, AgentError::Config(m) if m.starts_with("not a plugin catalogue: ")),
        ),
        (
            "/binary",
            |e, _| matches!(e, AgentError::Config(m) if m == "the plugin catalogue is not UTF-8 text"),
        ),
        (
            "/missing",
            |e, url| matches!(e, AgentError::Io(m) if m == &format!("{url} answered 404 Not Found")),
        ),
        (
            "/nowhere",
            |e, url| matches!(e, AgentError::Io(m) if m == &format!("{url} answered 302 Found with no usable Location")),
        ),
    ];
    for (at, check) in cases {
        let url = format!("{uri}{at}");
        let origin = Origin {
            url: &url,
            hosts: &hosts,
            loopback_http: true,
        };
        let error = refresh_from(&cache, &origin).await.unwrap_err();
        assert!(check(&error, &url), "{at}: {error:?}");
        assert_eq!(std::fs::read_to_string(&cache).unwrap(), body(), "{at}");
    }
}

#[tokio::test]
async fn refresh_reports_a_bad_start_url_and_an_unreachable_host() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("plugin-catalog.json");
    let origin = Origin {
        url: "not a url",
        hosts: &[],
        loopback_http: false,
    };
    let error = refresh_from(&cache, &origin).await.unwrap_err();
    assert!(
        matches!(&error, AgentError::Config(m) if m.starts_with("bad catalogue URL not a url: ")),
        "{error:?}"
    );
    // Nothing listens on port 9 of the loopback address.
    let origin = Origin {
        url: "http://127.0.0.1:9/catalog.json",
        hosts: &["127.0.0.1"],
        loopback_http: true,
    };
    let error = refresh_from(&cache, &origin).await.unwrap_err();
    assert!(
        matches!(&error, AgentError::Io(m) if m.starts_with("cannot fetch http://127.0.0.1:9/catalog.json: ")),
        "{error:?}"
    );
    assert!(!cache.exists());
}

#[tokio::test]
async fn refresh_keeps_the_cache_when_no_entry_is_usable() {
    let server = MockServer::start().await;
    let (uri, host) = local(&server);
    let empty = json!({"entries": [{"name": "Bad"}, 3]}).to_string();
    mount(
        &server,
        "/empty",
        ResponseTemplate::new(200).set_body_string(empty),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("plugin-catalog.json");
    std::fs::write(&cache, body()).unwrap();
    let hosts = [host.as_str()];
    let url = format!("{uri}/empty");
    let origin = Origin {
        url: &url,
        hosts: &hosts,
        loopback_http: true,
    };
    let error = refresh_from(&cache, &origin).await.unwrap_err();
    assert!(
        matches!(&error, AgentError::Config(m) if m == "the plugin catalogue has no usable entries (2 skipped); the cached copy is unchanged"),
        "{error:?}"
    );
    assert_eq!(std::fs::read_to_string(&cache).unwrap(), body());
}

#[tokio::test]
async fn refresh_reports_a_cache_it_cannot_write_and_a_bad_redirect() {
    let server = MockServer::start().await;
    let (uri, host) = local(&server);
    mount(
        &server,
        "/catalog.json",
        ResponseTemplate::new(200).set_body_string(body()),
    )
    .await;
    mount(&server, "/bad-redirect", redirect("http://[")).await;
    let dir = tempfile::tempdir().unwrap();
    // The cache's folder is a file, so the cache cannot be written.
    let blocker = dir.path().join("cache");
    std::fs::write(&blocker, "a file\n").unwrap();
    let cache = blocker.join("plugin-catalog.json");
    let hosts = [host.as_str()];
    let url = format!("{uri}/catalog.json");
    let origin = Origin {
        url: &url,
        hosts: &hosts,
        loopback_http: true,
    };
    let error = refresh_from(&cache, &origin).await.unwrap_err();
    let expected = format!("cannot write {}: ", cache.display());
    assert!(
        matches!(&error, AgentError::Io(m) if m.starts_with(&expected)),
        "{error:?}"
    );
    let url = format!("{uri}/bad-redirect");
    let origin = Origin {
        url: &url,
        hosts: &hosts,
        loopback_http: true,
    };
    let error = refresh_from(&cache, &origin).await.unwrap_err();
    let expected = format!("{url} redirected to a bad URL: ");
    assert!(
        matches!(&error, AgentError::Io(m) if m.starts_with(&expected)),
        "{error:?}"
    );
}

#[test]
fn loopback_http_covers_ipv6_and_ipv4_addresses_only() {
    let origin = |hosts: &'static [&'static str]| Origin {
        url: "",
        hosts,
        loopback_http: true,
    };
    let url = |text: &str| reqwest::Url::parse(text).unwrap();
    assert_eq!(
        allowed(&url("http://[::1]:9/c.json"), &origin(&["[::1]"])).unwrap(),
        "[::1]"
    );
    assert_eq!(
        allowed(&url("http://127.0.0.1:9/c.json"), &origin(&["127.0.0.1"])).unwrap(),
        "127.0.0.1"
    );
    for refused in ["http://[2001:db8::1]/c.json", "http://192.0.2.1/c.json"] {
        let error = allowed(&url(refused), &origin(&["[2001:db8::1]", "192.0.2.1"])).unwrap_err();
        assert!(
            matches!(&error, AgentError::Config(m) if m.ends_with("fetched over HTTPS only")),
            "{refused}: {error:?}"
        );
    }
    let off = Origin {
        loopback_http: false,
        ..origin(&["[::1]"])
    };
    assert!(allowed(&url("http://[::1]:9/c.json"), &off).is_err());
    assert_eq!(
        allowed(
            &url("https://Example.COM/c.json"),
            &origin(&["example.com"])
        )
        .unwrap(),
        "example.com"
    );
}

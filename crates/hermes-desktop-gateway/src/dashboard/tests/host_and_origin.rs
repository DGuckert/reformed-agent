use super::super::auth;
use super::*;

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

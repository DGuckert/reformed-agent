use std::time::Duration;

use super::super::auth::{self, Sessions};
use super::*;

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

#[cfg(not(unix))]
#[test]
fn same_user_is_false_off_unix() {
    assert!(!same_user(
        "127.0.0.1:1".parse().unwrap(),
        "127.0.0.1:2".parse().unwrap(),
    ));
}

#[test]
fn sessions_end_when_idle_too_long_past_their_lifetime_or_signed_out() {
    assert_eq!(auth::IDLE, Duration::from_secs(1800));
    assert_eq!(auth::LIFETIME, Duration::from_secs(28_800));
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

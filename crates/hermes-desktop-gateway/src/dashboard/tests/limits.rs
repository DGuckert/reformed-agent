use std::time::Duration;

use super::super::auth;
use super::*;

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

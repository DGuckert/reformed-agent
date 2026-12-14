//! `fetch_to_file` and the host rule against local servers over plain HTTP.

use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const BODY: &[u8] = b"pinned model bytes";

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn pin() -> (u64, String) {
    (BODY.len() as u64, sha(BODY))
}

/// Fetches `url` into `dir/model.bin` against `pin`; returns the result and every
/// progress report.
async fn fetch_into(dir: &Path, url: &str, pin: (u64, &str)) -> (Result<(), AgentError>, Vec<u64>) {
    let client = streaming_client(&["127.0.0.1".to_string()], false).unwrap();
    let mut seen = Vec::new();
    let result = fetch_to_file(&client, url, &dir.join("model.bin"), pin, &mut |n| {
        seen.push(n)
    })
    .await;
    (result, seen)
}

/// The refusal, after checking that neither the file nor its part file was left.
fn refusal(dir: &Path, result: Result<(), AgentError>) -> String {
    assert!(!dir.join("model.bin").exists());
    assert!(!dir.join(".model.bin.part").exists());
    match result {
        Err(AgentError::Io(message)) => message,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// A part file an earlier, interrupted download left behind.
fn leftover(dir: &Path) {
    std::fs::write(dir.join(".model.bin.part"), b"from an earlier try").unwrap();
}

async fn serve(response: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/model.bin"))
        .respond_with(response)
        .mount(&server)
        .await;
    server
}

/// Answers one request with `raw`, then closes the connection.
async fn raw_server(raw: &'static [u8]) -> String {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = vec![0; 4096];
        let _ = socket.read(&mut request).await;
        socket.write_all(raw).await.unwrap();
        socket.shutdown().await.unwrap();
    });
    format!("http://{address}/model.bin")
}

#[tokio::test]
async fn a_matching_file_replaces_the_leftover_part_and_reports_progress() {
    let dir = tempfile::tempdir().unwrap();
    leftover(dir.path());
    let server = serve(ResponseTemplate::new(200).set_body_bytes(BODY)).await;
    let (size, sha256) = pin();
    let url = format!("{}/model.bin", server.uri());
    let (result, seen) = fetch_into(dir.path(), &url, (size, &sha256)).await;
    result.unwrap();
    assert_eq!(std::fs::read(dir.path().join("model.bin")).unwrap(), BODY);
    assert!(!dir.path().join(".model.bin.part").exists());
    assert_eq!(seen.last(), Some(&size));
}

#[tokio::test]
async fn a_body_with_another_sha256_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let server = serve(ResponseTemplate::new(200).set_body_bytes(BODY)).await;
    let other = sha(b"other bytes");
    let url = format!("{}/model.bin", server.uri());
    let (result, _) = fetch_into(dir.path(), &url, (BODY.len() as u64, &other)).await;
    assert_eq!(
        refusal(dir.path(), result),
        format!(
            "Refusing model.bin: its SHA-256 is {}, not the pinned {other}",
            sha(BODY)
        )
    );
}

#[tokio::test]
async fn a_content_length_other_than_the_pin_is_refused_and_the_leftover_removed() {
    let dir = tempfile::tempdir().unwrap();
    leftover(dir.path());
    let server = serve(ResponseTemplate::new(200).set_body_bytes(BODY)).await;
    let (size, sha256) = pin();
    let url = format!("{}/model.bin", server.uri());
    let (result, _) = fetch_into(dir.path(), &url, (size + 1, &sha256)).await;
    assert_eq!(
        refusal(dir.path(), result),
        "Refusing model.bin: the server offers 18 bytes, not the pinned 19"
    );
}

#[tokio::test]
async fn a_missing_file_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    leftover(dir.path());
    let server = serve(ResponseTemplate::new(404)).await;
    let (size, sha256) = pin();
    let url = format!("{}/model.bin", server.uri());
    let (result, _) = fetch_into(dir.path(), &url, (size, &sha256)).await;
    assert_eq!(
        refusal(dir.path(), result),
        format!("Refusing model.bin: {url} answered 404 Not Found")
    );
}

#[tokio::test]
async fn a_redirect_off_the_allowed_hosts_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let server = serve(
        ResponseTemplate::new(302).insert_header("location", "http://example.invalid/model.bin"),
    )
    .await;
    let (size, sha256) = pin();
    let url = format!("{}/model.bin", server.uri());
    let (result, _) = fetch_into(dir.path(), &url, (size, &sha256)).await;
    assert_eq!(
        refusal(dir.path(), result),
        "Refusing model.bin: a redirect left the allowed hosts or went past 10 hops"
    );
}

#[tokio::test]
async fn a_chunked_body_longer_than_the_pin_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let url = raw_server(
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n13\r\npinned model bytes!\r\n0\r\n\r\n",
    )
    .await;
    let (size, sha256) = pin();
    let (result, _) = fetch_into(dir.path(), &url, (size, &sha256)).await;
    assert_eq!(
        refusal(dir.path(), result),
        "Refusing model.bin: more than the pinned 18 bytes arrived"
    );
}

#[tokio::test]
async fn a_chunked_body_shorter_than_the_pin_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let url = raw_server(
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n6\r\npinned\r\n0\r\n\r\n",
    )
    .await;
    let (size, sha256) = pin();
    let (result, seen) = fetch_into(dir.path(), &url, (size, &sha256)).await;
    assert_eq!(
        refusal(dir.path(), result),
        "Refusing model.bin: only 6 of the pinned 18 bytes arrived"
    );
    assert_eq!(seen, [6]);
}

#[tokio::test]
async fn a_connection_dropped_part_way_leaves_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let url = raw_server(b"HTTP/1.1 200 OK\r\nContent-Length: 18\r\n\r\npinned").await;
    let (size, sha256) = pin();
    let (result, _) = fetch_into(dir.path(), &url, (size, &sha256)).await;
    let message = refusal(dir.path(), result);
    assert!(
        message.starts_with("could not download model.bin: "),
        "{message}"
    );
}

#[test]
fn a_host_starting_with_a_dot_admits_its_subdomains_only() {
    let hosts = ["github.com".to_string(), ".hf.co".to_string()];
    let ok = |url: &str, https_only: bool| {
        allowed(&hosts, https_only, &reqwest::Url::parse(url).unwrap())
    };
    assert!(ok("https://github.com/x", true));
    assert!(ok("https://us.aws.cdn.hf.co/x", true));
    assert!(!ok("https://hf.co/x", true));
    assert!(!ok("https://evilhf.co/x", true));
    assert!(!ok("https://api.github.com/x", true));
    assert!(!ok("http://github.com/x", true));
    assert!(ok("http://github.com/x", false));
    assert!(!ok("ftp://github.com/x", false));
}

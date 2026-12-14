use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The base URL of a server that answers its first request with the raw
/// HTTP `response`, then holds the connection open.
async fn raw_server(response: Vec<u8>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = vec![0; 64 * 1024];
        let _ = socket.read(&mut request).await;
        socket.write_all(&response).await.unwrap();
        tokio::time::sleep(Duration::from_secs(10)).await;
    });
    format!("http://{address}")
}

fn capped(base: &str, dir: &Path, cap: usize) -> ElevenLabsSoundEffectHandler {
    let mut tool = handler_with(
        Some(KEY),
        &base_yaml(base, ""),
        dir,
        Duration::from_millis(300),
    );
    tool.max_audio_bytes = cap;
    tool
}

#[tokio::test]
async fn audio_exactly_at_the_cap_is_saved() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    Mock::given(method("POST"))
        .respond_with(sound_mock(200).set_body_raw(MP3, "audio/mpeg"))
        .mount(&server)
        .await;
    let output_dir = dir.path().join("cache").join("audio");
    let output = capped(&server.uri(), &output_dir, MP3.len())
        .with_media_root(dir.path().to_path_buf())
        .execute(json!({"prompt": "thud"}))
        .await
        .unwrap();
    let result: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(result["bytes"], MP3.len());
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_output_dir_is_refused_without_writing_outside() {
    let server = MockServer::start().await;
    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let cache = home.path().join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    let output_dir = cache.join("audio");
    std::os::unix::fs::symlink(outside.path(), &output_dir).unwrap();
    Mock::given(method("POST"))
        .respond_with(sound_mock(200).set_body_raw(MP3, "audio/mpeg"))
        .mount(&server)
        .await;
    let tool = handler_with(
        Some(KEY),
        &base_yaml(&server.uri(), ""),
        &output_dir,
        Duration::from_millis(300),
    )
    .with_media_root(home.path().to_path_buf());
    let message = failure(&tool, json!({"prompt": "thud"})).await;
    assert!(!message.is_empty());
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);

    // Output paths outside or traversing out of `media_root` are also refused.
    let outside_tool = handler_with(
        Some(KEY),
        &base_yaml(&server.uri(), ""),
        outside.path(),
        Duration::from_millis(300),
    )
    .with_media_root(home.path().to_path_buf());
    let outside_msg = failure(&outside_tool, json!({"prompt": "thud"})).await;
    assert!(outside_msg.contains("media root"), "{outside_msg}");
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);

    let traversal_tool = handler_with(
        Some(KEY),
        &base_yaml(&server.uri(), ""),
        &home.path().join("cache").join("..").join("outside"),
        Duration::from_millis(300),
    )
    .with_media_root(home.path().to_path_buf());
    let traversal_msg = failure(&traversal_tool, json!({"prompt": "thud"})).await;
    assert!(traversal_msg.contains("media root"), "{traversal_msg}");
}

#[tokio::test]
async fn a_declared_length_over_the_cap_is_refused_before_the_body_is_read() {
    let dir = tempfile::tempdir().unwrap();
    // The body never arrives: reading it would time out instead.
    let base = raw_server(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n".to_vec()).await;
    let message = failure(&capped(&base, dir.path(), 10), json!({"prompt": "thud"})).await;
    assert!(message.contains("over the 10 byte cap"), "{message}");
}

#[tokio::test]
async fn a_streamed_body_is_refused_before_the_chunk_over_the_cap() {
    let dir = tempfile::tempdir().unwrap();
    let mut response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n",
        MP3.len()
    )
    .into_bytes();
    response.extend_from_slice(MP3);
    response.extend_from_slice(b"\r\n0\r\n\r\n");
    let base = raw_server(response).await;
    let cap = MP3.len() - 1;
    let message = failure(&capped(&base, dir.path(), cap), json!({"prompt": "thud"})).await;
    assert!(
        message.contains(&format!("over the {cap} byte cap")),
        "{message}"
    );
}

#[tokio::test]
async fn saved_files_never_replace_an_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let (file, path) = create_new_under_root(dir.path(), dir.path(), "sfx.mp3").unwrap();
    let mut file = tokio::fs::File::from_std(file);
    file.write_all(MP3).await.unwrap();
    file.flush().await.unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), MP3);
    let error = create_new_under_root(dir.path(), dir.path(), "sfx.mp3").unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&path).unwrap(), MP3);
}

#[tokio::test]
async fn unusable_responses_are_reported() {
    let dir = tempfile::tempdir().unwrap();
    for (response, expected) in [
        (
            sound_mock(401).set_body_json(json!({"detail": {"status": "invalid_api_key", "message": "bad"}})),
            "ElevenLabs returned HTTP 401: bad",
        ),
        (sound_mock(200), "ElevenLabs returned an empty audio response"),
        (
            sound_mock(200).set_body_raw("<html>", "text/html; charset=utf-8"),
            "ElevenLabs returned HTTP 200 with text/html, but the response is not recognisable mp3 audio",
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST")).respond_with(response).mount(&server).await;
        let message = failure(&handler(&server, dir.path()), json!({"prompt": "thud"})).await;
        assert!(message.starts_with(expected), "{message}");
    }

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(sound_mock(200).set_body_raw(MP3, "audio/mpeg"))
        .mount(&server)
        .await;
    let mut small = handler(&server, dir.path());
    small.max_audio_bytes = MP3.len() - 1;
    let message = failure(&small, json!({"prompt": "thud"})).await;
    assert!(
        message.contains(&format!("over the {} byte cap. {NO_RETRY}", MP3.len() - 1)),
        "{message}"
    );

    let blocked = dir.path().join("a-file");
    std::fs::write(&blocked, "").unwrap();
    let unwritable = handler(&server, &blocked.join("audio"));
    let message = failure(&unwritable, json!({"prompt": "thud"})).await;
    assert!(
        message.starts_with("Could not save the sound: "),
        "{message}"
    );
}

#[tokio::test]
async fn transport_failures_name_the_endpoint_and_ask_for_no_retry() {
    let dir = tempfile::tempdir().unwrap();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            sound_mock(200)
                .set_body_raw(MP3, "audio/mpeg")
                .set_delay(Duration::from_secs(3)),
        )
        .mount(&server)
        .await;
    let message = failure(&handler(&server, dir.path()), json!({"prompt": "thud"})).await;
    assert_eq!(
        message,
        format!(
            "ElevenLabs ({}) did not send a complete response in time (0.3 s per read, 0.5 s in \
             all). {NO_RETRY}",
            server.uri()
        )
    );

    // A port just freed, with a timeout long enough that the refusal arrives first.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let closed = handler_with(
        Some(KEY),
        &base_yaml(&format!("http://user:{}@127.0.0.1:{port}", "secret"), ""),
        dir.path(),
        Duration::from_secs(20),
    );
    let message = failure(&closed, json!({"prompt": "thud"})).await;
    assert_eq!(
        message,
        format!("ElevenLabs (http://127.0.0.1:{port}) could not be reached. {NO_RETRY}")
    );
}

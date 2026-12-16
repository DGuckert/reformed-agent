#[path = "mutant_tests.rs"]
mod mutant_tests;

use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncRead, ReadBuf};

use super::client::{LspClient, LspClientConfig};
use super::framing::{write_frame, write_frame_with_limit, Frame, FrameLimits, FrameReader};
use super::protocol::{
    classify, make_notification, make_request, make_response_err, make_response_ok,
    parse_diagnostics, parse_hover, parse_locations, Diagnostic, LspAction, LspError, Position,
    Range, RpcMessage, METHOD_NOT_FOUND,
};
use super::transport::{
    push_stderr_line, require_pipe, LspCommandSpec, RpcTransport, SpawnedChild,
};
use super::uri::{encode_file_uri, language_id_for_path, WorkspaceUriPolicy};

async fn encode_wire(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    write_frame(&mut out, body).await.expect("write frame");
    out
}

struct HeaderThenIoError {
    prefix: &'static [u8],
    sent: bool,
}

impl AsyncRead for HeaderThenIoError {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if !self.sent {
            self.sent = true;
            buf.put_slice(self.prefix);
            return Poll::Ready(Ok(()));
        }
        Poll::Ready(Err(io::Error::other("synthetic read failure")))
    }
}

#[tokio::test]
async fn framing_round_trip_resync_and_truncation_cases() {
    let mut wire = encode_wire(br#"{"a":1}"#).await;
    wire.extend(
        b"Content-Type: application/json\r\nContent-Length: 7\r\nContent-Length: 7\r\n\r\n{\"b\":2}",
    );
    wire.extend(b"NoColonHeader\r\n\r\n");
    wire.extend(b"Content-Type: text/plain\r\n\r\n");
    wire.extend(encode_wire(br#"{"ok":true}"#).await);
    wire.extend(b"Content-Length: 10\r\n\r\n{\"cut\"");

    let mut reader = FrameReader::new(Cursor::new(wire));
    assert_eq!(
        reader.read_frame().await.unwrap(),
        Frame::Body(br#"{"a":1}"#.to_vec())
    );
    assert_eq!(
        reader.read_frame().await.unwrap(),
        Frame::Body(br#"{"b":2}"#.to_vec())
    );
    assert!(
        matches!(reader.read_frame().await.unwrap(), Frame::Malformed(m) if m.contains("malformed header"))
    );
    assert!(
        matches!(reader.read_frame().await.unwrap(), Frame::Malformed(m) if m.contains("missing"))
    );
    assert_eq!(
        reader.read_frame().await.unwrap(),
        Frame::Body(br#"{"ok":true}"#.to_vec())
    );
    assert_eq!(reader.read_frame().await.unwrap(), Frame::Eof);
    assert_eq!(reader.read_frame().await.unwrap(), Frame::Eof);

    let mut invalid_len = FrameReader::new(Cursor::new(b"Content-Length: nope\r\n\r\n".to_vec()));
    assert!(
        matches!(invalid_len.read_frame().await.unwrap(), Frame::Unrecoverable(m) if m.contains("invalid Content-Length"))
    );
    let mut conflict_len = FrameReader::new(Cursor::new(
        b"Content-Length: 1\r\nContent-Length: 2\r\n\r\n".to_vec(),
    ));
    assert!(
        matches!(conflict_len.read_frame().await.unwrap(), Frame::Unrecoverable(m) if m.contains("conflicting"))
    );
}

#[tokio::test]
async fn framing_enforces_header_and_frame_size_limits() {
    let limits = FrameLimits {
        max_frame_bytes: 16,
        max_discard_bytes: 32,
        max_header_lines: 3,
        max_header_line_bytes: 24,
    };
    let mut long_reader = FrameReader::with_limits(
        Cursor::new(b"X-Very-Long-Header-Name: 12345678901234567890".to_vec()),
        limits,
    );
    assert!(
        matches!(long_reader.read_frame().await.unwrap(), Frame::Unrecoverable(m) if m.contains("too long"))
    );

    let mut many_reader = FrameReader::with_limits(
        Cursor::new(b"A: 1\r\nB: 2\r\nC: 3\r\nD: 4\r\n".to_vec()),
        limits,
    );
    assert!(
        matches!(many_reader.read_frame().await.unwrap(), Frame::Unrecoverable(m) if m.contains("too many"))
    );

    let mut wire = Vec::new();
    wire.extend(b"Content-Length: 20\r\n\r\n");
    wire.extend([b'x'; 20]);
    wire.extend(encode_wire(br#"{"after":1}"#).await);
    wire.extend(b"Content-Length: 64\r\n\r\n");
    let mut reader = FrameReader::with_limits(Cursor::new(wire), limits);
    assert!(
        matches!(reader.read_frame().await.unwrap(), Frame::Malformed(m) if m.contains("max 16"))
    );
    assert_eq!(
        reader.read_frame().await.unwrap(),
        Frame::Body(br#"{"after":1}"#.to_vec())
    );
    assert!(
        matches!(reader.read_frame().await.unwrap(), Frame::Unrecoverable(m) if m.contains("unrecoverable"))
    );

    let mut trunc = FrameReader::with_limits(
        Cursor::new(b"Content-Length: 20\r\n\r\nabc".to_vec()),
        limits,
    );
    assert_eq!(trunc.read_frame().await.unwrap(), Frame::Eof);

    let mut err_reader = FrameReader::new(HeaderThenIoError {
        prefix: b"Content-Length: 4\r\n\r\n",
        sent: false,
    });
    assert!(err_reader.read_frame().await.is_err());

    let mut sink = Vec::new();
    let err = write_frame_with_limit(&mut sink, &[0u8; 20], 16)
        .await
        .expect_err("oversized write must fail");
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn protocol_classify_and_action_parsing() {
    assert!(matches!(
        classify(&make_request(1, "initialize", json!({}))),
        RpcMessage::Request { id, method, .. } if id == json!(1) && method == "initialize"
    ));
    assert!(matches!(
        classify(&make_notification("exit", Value::Null)),
        RpcMessage::Notification { method, .. } if method == "exit"
    ));
    assert!(matches!(
        classify(&make_response_ok(json!(2), json!({"ok": true}))),
        RpcMessage::Response { response, .. } if response.result == Some(json!({"ok": true})) && response.error.is_none()
    ));
    assert!(matches!(
        classify(&make_response_err(json!(3), METHOD_NOT_FOUND, "nope")),
        RpcMessage::Response { response, .. } if response.error.as_ref().is_some_and(|e| e.code == METHOD_NOT_FOUND)
    ));
    assert_eq!(classify(&json!(42)), RpcMessage::Invalid);
    assert_eq!(classify(&json!({"jsonrpc": "2.0"})), RpcMessage::Invalid);

    for (raw, expected) in [
        ("diagnostics", Some(LspAction::Diagnostics)),
        ("DEFINITION", Some(LspAction::Definition)),
        ("references", Some(LspAction::References)),
        ("hover", Some(LspAction::Hover)),
        ("rename", None),
    ] {
        assert_eq!(LspAction::parse(raw), expected);
    }
}

#[test]
fn protocol_parsers_handle_locations_hover_and_diagnostics() {
    let range = Range {
        start: Position {
            line: 1,
            character: 2,
        },
        end: Position {
            line: 1,
            character: 6,
        },
    };
    let single = json!({"uri": "file:///a.rs", "range": range});
    assert_eq!(parse_locations(&single).len(), 1);
    let link =
        json!([{"targetUri": "file:///b.rs", "targetRange": range, "targetSelectionRange": range}]);
    assert_eq!(parse_locations(&link)[0].uri, "file:///b.rs");
    assert!(parse_locations(&Value::Null).is_empty());

    assert_eq!(
        parse_hover(&json!({"contents": {"kind": "markdown", "value": "fn foo()"}}))
            .unwrap()
            .contents,
        "fn foo()"
    );
    assert_eq!(
        parse_hover(
            &json!({"contents": ["plain", {"language": "rust", "value": "let x: i32;"}, " "]})
        )
        .unwrap()
        .contents,
        "plain\n\n```rust\nlet x: i32;\n```"
    );
    assert!(parse_hover(&json!({"contents": "   "})).is_none());
    assert!(parse_hover(&json!({"contents": {"kind": "plaintext", "value": "  "}})).is_none());
    assert!(parse_hover(&Value::Null).is_none());

    let diags = parse_diagnostics(&json!({
        "items": [
            {"range": range, "severity": 1, "code": "E0308", "source": "rustc", "message": "mismatch"},
            {"range": range, "severity": 2, "code": 42, "message": "warn"},
            {"range": range, "severity": 3, "message": "info"},
            {"range": range, "severity": 4, "message": "hint"},
            {"range": range, "code": true, "message": "other"},
        ]
    }));
    let labels: Vec<&str> = diags.iter().map(Diagnostic::severity_label).collect();
    assert_eq!(labels, ["error", "warning", "info", "hint", "diagnostic"]);
    assert_eq!(diags[0].code.as_deref(), Some("E0308"));
    assert_eq!(diags[1].code.as_deref(), Some("42"));
    assert!(diags[4].code.is_none());
}

#[test]
fn workspace_uri_policy_confines_paths_and_rejects_escapes() {
    let outer = tempfile::tempdir().expect("outer");
    let ws = outer.path().join("ws");
    let sub = ws.join("src");
    std::fs::create_dir_all(&sub).expect("create ws");
    let file = sub.join("lib.rs");
    std::fs::write(&file, "pub fn hi() {}\n").expect("write lib.rs");
    let outside = outer.path().join("secret.txt");
    std::fs::write(&outside, "secret").expect("write outside");

    assert!(WorkspaceUriPolicy::new(outer.path().join("missing")).is_err());
    assert!(WorkspaceUriPolicy::new(&file).is_err());
    assert!(encode_file_uri(Path::new("relative/file.rs"), false).is_err());

    let policy = WorkspaceUriPolicy::new(&ws).expect("policy");
    assert!(policy.root_uri().expect("root uri").starts_with("file:///"));
    let uri = policy
        .path_to_uri(Path::new("./src/lib.rs"))
        .expect("rel uri");
    let (resolved, round_uri) = policy.resolve_target(&uri).expect("uri round-trip");
    assert_eq!(resolved, std::fs::canonicalize(&file).unwrap());
    assert_eq!(round_uri, uri);
    assert!(policy
        .confine_path(Path::new("src/new_module.rs"))
        .expect("future file")
        .starts_with(policy.root()));

    for bad in [
        "",
        "   ",
        "src/lib\0.rs",
        "../secret.txt",
        "src/../../secret.txt",
        "https://example.com/a.rs",
        "untitled:scratch",
        "file://evil.example/share/a.rs",
        "file:///a.rs?query=1",
        "file:///a.rs#frag",
    ] {
        assert!(policy.resolve_target(bad).is_err(), "must reject {bad:?}");
    }
    assert!(policy.confine_path(&outside).is_err());
    assert!(policy.confine_path(&ws).is_err());
    let root_uri = policy.root_uri().unwrap();
    assert!(policy
        .uri_to_path(&format!("{root_uri}src/%2e%2e/%2e%2e/secret.txt"))
        .is_err());
    assert!(policy.uri_to_path("not a uri").is_err());
}

#[test]
fn workspace_uri_policy_blocks_links_and_maps_languages() {
    let outer = tempfile::tempdir().expect("outer");
    let ws = outer.path().join("ws");
    std::fs::create_dir_all(&ws).expect("ws");
    let outside = outer.path().join("secret.txt");
    std::fs::write(&outside, "secret").expect("write outside");
    let policy = WorkspaceUriPolicy::new(&ws).expect("policy");

    #[cfg(unix)]
    {
        let link = ws.join("escape.rs");
        std::os::unix::fs::symlink(&outside, &link).expect("symlink");
        assert!(policy.confine_path(Path::new("escape.rs")).is_err());
        assert!(policy.confine_path(&link).is_err());
        let dangling = ws.join("dangling.rs");
        std::os::unix::fs::symlink(outer.path().join("nope"), &dangling).expect("dangling");
        assert!(policy.confine_path(&dangling).is_err());
    }
    #[cfg(windows)]
    {
        let junction = ws.join("dangling-junction");
        let missing_target = outer.path().join("absent-dir");
        let status = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junction.to_string_lossy(),
                &missing_target.to_string_lossy(),
            ])
            .status()
            .expect("mklink /J");
        assert!(status.success(), "mklink /J must succeed");
        assert!(policy.confine_path(&junction.join("child.rs")).is_err());
        assert!(policy
            .confine_path(Path::new("dangling-junction/child.rs"))
            .is_err());
    }

    for (name, lang) in [
        ("a.rs", "rust"),
        ("a.py", "python"),
        ("a.ts", "typescript"),
        ("a.tsx", "typescriptreact"),
        ("a.js", "javascript"),
        ("a.jsx", "javascriptreact"),
        ("a.go", "go"),
        ("a.c", "c"),
        ("a.cpp", "cpp"),
        ("a.java", "java"),
        ("a.json", "json"),
        ("a.toml", "toml"),
        ("a.yaml", "yaml"),
        ("a.md", "markdown"),
        ("a.unknown", "plaintext"),
    ] {
        assert_eq!(language_id_for_path(Path::new(name)), lang);
    }
}

#[test]
fn command_spec_validates_argv_and_rejects_shell_wrappers() {
    let mut env = BTreeMap::new();
    env.insert("RUST_LOG".to_string(), "warn".to_string());
    let ok = LspCommandSpec::new(vec!["rust-analyzer".to_string(), "--stdio".to_string()])
        .expect("valid spec")
        .with_env(env)
        .with_cwd(PathBuf::from("."));
    assert_eq!(ok.argv.len(), 2);
    assert_eq!(ok.env.get("RUST_LOG").map(String::as_str), Some("warn"));
    assert_eq!(ok.cwd, Some(PathBuf::from(".")));

    for bad in [
        vec![],
        vec!["".to_string()],
        vec!["rust-analyzer; rm -rf /".to_string()],
        vec!["rust-analyzer".to_string(), "bad\0arg".to_string()],
        vec!["/bin/sh".into(), "-c".into(), "echo hi".into()],
        vec!["/bin/bash".into(), "-lc".into(), "echo hi".into()],
        vec!["cmd.exe".into(), "/C".into(), "echo hi".into()],
        vec!["cmd".into(), "-c".into(), "echo hi".into()],
        vec!["cmd".into(), "-k".into(), "echo hi".into()],
        vec!["cmd.exe".into(), "/cecho".into()],
        vec!["cmd.exe".into(), "/kcalc".into()],
        vec!["pwsh".into(), "-Command".into(), "echo hi".into()],
        vec!["pwsh".into(), "/c".into(), "echo hi".into()],
        vec!["pwsh".into(), "/enc".into(), "AAAA".into()],
        vec!["powershell.exe".into(), "-co".into(), "echo hi".into()],
        vec!["powershell".into(), "-e".into(), "AAAA".into()],
        vec!["pwsh".into(), "-Command:echo".into()],
        vec!["powershell".into(), "Get-Date".into()],
        vec!["pwsh".into(), "-".into()],
    ] {
        assert!(LspCommandSpec::new(bad.clone()).is_err(), "reject {bad:?}");
    }
    assert!(require_pipe::<()>(None, "stdin").is_err());
}

#[tokio::test]
async fn spawned_child_lifecycle_stderr_and_kill_cleanup() {
    let dir = tempfile::tempdir().expect("ws");
    let exe = std::env::current_exe()
        .expect("current exe")
        .to_string_lossy()
        .into_owned();
    let fail_spec =
        LspCommandSpec::new(vec![exe, "--hermes-unknown-lsp-flag".to_string()]).unwrap();
    let mut cfg = LspClientConfig::new(dir.path());
    cfg.init_timeout = Duration::from_secs(2);
    let err = LspClient::spawn(&fail_spec, cfg)
        .await
        .err()
        .expect("non-lsp child fails initialize");
    assert!(matches!(err, LspError::Transport(_)), "{err}");

    #[cfg(unix)]
    let sleeper = LspCommandSpec::new(vec!["sleep".to_string(), "5".to_string()]).unwrap();
    #[cfg(windows)]
    let sleeper = LspCommandSpec::new(vec![
        "ping".to_string(),
        "-n".to_string(),
        "6".to_string(),
        "127.0.0.1".to_string(),
    ])
    .unwrap();
    let (child_kill, _out1, _in1) = SpawnedChild::spawn(&sleeper, dir.path()).expect("spawn 1");
    child_kill.wait_or_kill(Duration::from_millis(50)).await;
    assert!(child_kill.stderr_lines().is_empty());

    let (child_drop, _out2, _in2) = SpawnedChild::spawn(&sleeper, dir.path()).expect("spawn 2");
    drop(child_drop);

    let mut ring = VecDeque::new();
    for i in 0..70 {
        push_stderr_line(&mut ring, &format!("line-{i}-{}", "x".repeat(600)));
    }
    assert_eq!(ring.len(), 64);
    assert!(ring.front().unwrap().starts_with("line-6-"));
    assert_eq!(ring.back().unwrap().chars().count(), 512);
}

#[tokio::test]
async fn server_request_reply_queue_never_blocks_reader_and_handles_closed_writer() {
    let (s2c_r, mut s2c_w) = tokio::io::duplex(4096);
    let (c2s_r, c2s_w) = tokio::io::duplex(16);
    // Drop the server's read end so reply_writer_loop hits write failure cleanly.
    drop(c2s_r);
    let transport = RpcTransport::start(s2c_r, c2s_w);
    let server_req = serde_json::to_vec(&make_request(77, "workspace/configuration", json!({})))
        .expect("encode req");
    write_frame(&mut s2c_w, &server_req)
        .await
        .expect("send server req");
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(transport.is_dead());

    // Non-blocking deadlock immunity: tiny writer pipe filled while server sends request + response.
    let (s2c_r2, mut s2c_w2) = tokio::io::duplex(4096);
    let (mut c2s_r2, c2s_w2) = tokio::io::duplex(16);
    let transport2 = RpcTransport::start(s2c_r2, c2s_w2);
    let peer = tokio::spawn(async move {
        let mut inbound = FrameReader::new(&mut c2s_r2);
        let _ = inbound.read_frame().await;
        // Stop draining c2s_r2 and burst multiple server requests before the response.
        for req_id in 200..204 {
            let bytes =
                serde_json::to_vec(&make_request(req_id, "workspace/configuration", json!({})))
                    .unwrap();
            let _ = write_frame(&mut s2c_w2, &bytes).await;
        }
        let resp = serde_json::to_vec(&make_response_ok(json!(1), json!({"ok": true}))).unwrap();
        let _ = write_frame(&mut s2c_w2, &resp).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    });
    let reply = transport2
        .request("ping", json!({}), Duration::from_millis(500))
        .await
        .expect("response must not deadlock on full writer pipe");
    assert_eq!(reply, json!({"ok": true}));
    peer.await.expect("peer");
}

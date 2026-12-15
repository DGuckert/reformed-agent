use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::framing::{write_frame, write_frame_with_limit, Frame, FrameLimits, FrameReader};
use super::protocol::{
    classify, make_notification, make_request, make_response_err, make_response_ok,
    parse_diagnostics, parse_hover, parse_locations, Diagnostic, LspAction, Position, Range,
    RpcMessage, METHOD_NOT_FOUND,
};
use super::transport::{require_pipe, LspCommandSpec};
use super::uri::{encode_file_uri, language_id_for_path, WorkspaceUriPolicy};

async fn encode_wire(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    write_frame(&mut out, body).await.expect("write frame");
    out
}

#[tokio::test]
async fn framing_round_trip_resync_and_truncation_cases() {
    let mut wire = encode_wire(br#"{"a":1}"#).await;
    wire.extend(b"Content-Type: application/json\r\nContent-Length: 7\r\nContent-Length: 7\r\n\r\n{\"b\":2}");
    wire.extend(b"NoColonHeader\r\n\r\n");
    wire.extend(b"Content-Length: nope\r\n\r\n");
    wire.extend(b"Content-Length: 1\r\nContent-Length: 2\r\n\r\n");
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
        matches!(reader.read_frame().await.unwrap(), Frame::Malformed(m) if m.contains("invalid Content-Length"))
    );
    assert!(
        matches!(reader.read_frame().await.unwrap(), Frame::Malformed(m) if m.contains("conflicting"))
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
}

#[tokio::test]
async fn framing_enforces_header_and_frame_size_limits() {
    let limits = FrameLimits {
        max_frame_bytes: 16,
        max_discard_bytes: 32,
        max_header_lines: 3,
        max_header_line_bytes: 24,
    };
    let mut wire = Vec::new();
    // 1) Header line too long -> Malformed.
    wire.extend(b"X-Very-Long-Header-Name: 12345678901234567890\r\n\r\n");
    // 2) Too many header lines -> Malformed.
    wire.extend(b"A: 1\r\nB: 2\r\nC: 3\r\nContent-Length: 2\r\n\r\n");
    // 3) Oversized drainable frame (20 bytes) followed by valid frame.
    wire.extend(b"Content-Length: 20\r\n\r\n");
    wire.extend([b'x'; 20]);
    wire.extend(encode_wire(br#"{"after":1}"#).await);
    // 4) Unrecoverable oversized frame (> max_discard_bytes).
    wire.extend(b"Content-Length: 64\r\n\r\n");
    // 5) Truncated oversized drain -> Eof.
    let mut reader = FrameReader::with_limits(Cursor::new(wire), limits);
    assert!(
        matches!(reader.read_frame().await.unwrap(), Frame::Malformed(m) if m.contains("too long"))
    );
    assert!(
        matches!(reader.read_frame().await.unwrap(), Frame::Malformed(m) if m.contains("too many"))
    );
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

    let mut trunc_reader = FrameReader::with_limits(
        Cursor::new(b"Content-Length: 20\r\n\r\nabc".to_vec()),
        limits,
    );
    assert_eq!(trunc_reader.read_frame().await.unwrap(), Frame::Eof);

    let mut sink = Vec::new();
    let err = write_frame_with_limit(&mut sink, &[0u8; 20], 16)
        .await
        .expect_err("oversized write must fail");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
}

#[test]
fn protocol_classify_and_parsers_handle_lsp_shapes() {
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
    assert!(parse_hover(&Value::Null).is_none());

    let diags = parse_diagnostics(&json!({
        "items": [
            {"range": range, "severity": 1, "code": "E0308", "source": "rustc", "message": "mismatch"},
            {"range": range, "severity": 2, "code": 42, "message": "warn"},
            {"range": range, "severity": 3, "message": "info"},
            {"range": range, "severity": 4, "message": "hint"},
            {"range": range, "message": "other"},
        ]
    }));
    let labels: Vec<&str> = diags.iter().map(Diagnostic::severity_label).collect();
    assert_eq!(labels, ["error", "warning", "info", "hint", "diagnostic"]);
    assert_eq!(diags[0].code.as_deref(), Some("E0308"));
    assert_eq!(diags[1].code.as_deref(), Some("42"));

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
fn workspace_uri_policy_confines_paths_uris_and_rejects_escapes() {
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

    let future = policy
        .confine_path(Path::new("src/new_module.rs"))
        .expect("future file inside ws");
    assert!(future.starts_with(policy.root()));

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
        vec![
            "/bin/sh".to_string(),
            "-c".to_string(),
            "echo hi".to_string(),
        ],
        vec![
            "/bin/bash".to_string(),
            "-lc".to_string(),
            "echo hi".to_string(),
        ],
        vec![
            "cmd.exe".to_string(),
            "/C".to_string(),
            "echo hi".to_string(),
        ],
        vec![
            "pwsh".to_string(),
            "-Command".to_string(),
            "echo hi".to_string(),
        ],
    ] {
        assert!(LspCommandSpec::new(bad.clone()).is_err(), "reject {bad:?}");
    }
    assert!(require_pipe::<()>(None, "stdin").is_err());
}

#[tokio::test]
async fn spawned_child_lifecycle_stderr_and_kill_cleanup() {
    use std::collections::VecDeque;
    use std::time::Duration;

    use super::client::{LspClient, LspClientConfig};
    use super::protocol::LspError;
    use super::transport::{push_stderr_line, SpawnedChild};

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

//! `reformed stt` run as a program against an empty home: nothing is downloaded.

use std::io::Write;
use std::process::{Command, Output, Stdio};

fn stt(home: &std::path::Path, args: &[&str], answer: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_reformed"))
        .arg("stt")
        .args(args)
        .env("HERMES_HOME", home)
        .env_remove("HERMES_STT_PROVIDER")
        .env("HTTPS_PROXY", "http://127.0.0.1:1")
        .env("HTTP_PROXY", "http://127.0.0.1:1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run reformed stt");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(answer.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn stt_commands_run_against_an_empty_home_without_downloading() {
    let home = tempfile::tempdir().unwrap();

    let status = stt(home.path(), &["status", "--verify"], "");
    assert!(status.status.success(), "{}", text(&status.stderr));
    let out = text(&status.stdout);
    assert!(
        out.starts_with("Local speech-to-text: whisper.cpp b5907 in "),
        "{out}"
    );
    assert!(out.contains("stt.provider: not set"), "{out}");

    let declined = stt(home.path(), &["install"], "n\n");
    assert!(declined.status.success(), "{}", text(&declined.stderr));
    let out = text(&declined.stdout);
    assert!(
        out.contains("ggml-base.bin  148.0 MB  from huggingface.co"),
        "{out}"
    );
    assert!(
        out.ends_with("Download and install these? [y/N] Nothing was downloaded.\n"),
        "{out}"
    );
    assert!(!home.path().join("cache").exists());

    let unknown = stt(home.path(), &["install", "--model", "huge", "--yes"], "");
    assert!(!unknown.status.success());
    assert!(
        text(&unknown.stderr).contains("there is no model \"huge\""),
        "{}",
        text(&unknown.stderr)
    );

    let removed = stt(home.path(), &["remove", "--all"], "");
    assert!(removed.status.success(), "{}", text(&removed.stderr));
    assert_eq!(
        text(&removed.stdout),
        "Nothing to remove: local speech-to-text is not installed.\n"
    );
}

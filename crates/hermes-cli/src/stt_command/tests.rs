//! `reformed stt` against fixture pins served over plain HTTP.

use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

use hermes_tools::tools::transcription_local::pins::{Archive, Member, Model};
use serde_json::json;
use sha2::{Digest, Sha256};
use wiremock::{Mock, MockServer, ResponseTemplate};

mod extract;

const EXE: &[u8] = b"fake whisper-cli";
const LIB: &[u8] = b"fake whisper library";
const MODEL: &[u8] = b"fake base model";
const VAD: &[u8] = b"fake voice activity model";

pub(super) fn sha(bytes: &[u8]) -> &'static str {
    hex::encode(Sha256::digest(bytes)).leak()
}

fn download(base: &str, file: &str, bytes: &[u8]) -> Download {
    Download {
        file: file.to_string().leak(),
        url: format!("{base}/{file}").leak(),
        size: bytes.len() as u64,
        sha256: sha(bytes),
    }
}

/// The pinned members: `bin/whisper-cli` and `bin/libwhisper.so`.
pub(super) fn members() -> &'static [Member] {
    let member = |path, name, bytes: &[u8]| Member {
        path,
        name,
        size: bytes.len() as u64,
        sha256: sha(bytes),
    };
    Box::leak(Box::new([
        member("bin/whisper-cli", "whisper-cli", EXE),
        member("bin/libwhisper.so", "libwhisper.so", LIB),
    ]))
}

/// The good archive: both members, an unpinned file and a folder.
pub(super) fn good_entries() -> Vec<extract::Entry> {
    use extract::Entry::{Dir, File};
    vec![
        Dir("bin/"),
        File("bin/whisper-cli", EXE),
        File("bin/README.txt", b"not pinned"),
        File("bin/libwhisper.so", LIB),
    ]
}

pub(super) fn runtime(kind: Archive, archive: Download) -> Runtime {
    Runtime {
        os: "testos",
        arch: "testarch",
        archive,
        kind,
        executable: "whisper-cli",
        members: members(),
    }
}

/// A server for the runtime archive, the base model and the VAD model, and their pins.
async fn site(kind: Archive) -> (MockServer, Pins) {
    let server = MockServer::start().await;
    let archive = extract::archive(kind, &good_entries());
    let name = match kind {
        Archive::Zip => "whisper-test.zip",
        Archive::TarGz => "whisper-test.tar.gz",
    };
    let mut files = vec![
        ("ggml-base.bin", MODEL.to_vec()),
        ("ggml-vad.bin", VAD.to_vec()),
    ];
    files.push((name, archive));
    for (file, bytes) in &files {
        Mock::given(wiremock::matchers::path(format!("/{file}")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes.clone()))
            .mount(&server)
            .await;
    }
    let base = server.uri();
    let pins = Pins {
        runtimes: Box::leak(Box::new([runtime(
            kind,
            download(&base, name, &files[2].1),
        )])),
        models: Box::leak(Box::new([Model {
            name: "base",
            download: download(&base, "ggml-base.bin", MODEL),
        }])),
        vad: download(&base, "ggml-vad.bin", VAD),
    };
    (server, pins)
}

fn sources(pins: Pins) -> Sources {
    Sources {
        pins,
        os: "testos",
        arch: "testarch",
        hosts: vec!["127.0.0.1".to_string()],
        https_only: false,
        free_space: |_| None,
    }
}

async fn requests(server: &MockServer) -> usize {
    server.received_requests().await.unwrap().len()
}

/// Runs `install` for `model` with `answer` typed at the question; returns the result
/// and what was printed.
async fn install_with(
    layout: &Layout,
    sources: &Sources,
    model: &str,
    yes: bool,
    answer: &str,
) -> (Result<String, AgentError>, String) {
    let mut out = Vec::new();
    let request = Request {
        model,
        vad: true,
        yes,
    };
    let result = install(layout, sources, request, &mut answer.as_bytes(), &mut out).await;
    (result, String::from_utf8(out).unwrap())
}

fn error(result: Result<String, AgentError>) -> String {
    match result {
        Err(AgentError::Io(message)) => message,
        other => panic!("expected an error, got {other:?}"),
    }
}

#[test]
fn progress_is_shown_every_ten_points() {
    assert_eq!(progress_step(0, 9, 100), None);
    assert_eq!(progress_step(0, 10, 100), Some(10));
    assert_eq!(progress_step(10, 19, 100), None);
    assert_eq!(progress_step(10, 25, 100), Some(25));
    assert_eq!(progress_step(0, 1, 3), Some(33));
    assert_eq!(progress_step(90, 100, 100), Some(100));
}

#[tokio::test]
async fn install_lists_asks_and_downloads_nothing_on_no() {
    let (server, pins) = site(Archive::Zip).await;
    let home = tempfile::tempdir().unwrap();
    let layout = Layout::new(home.path());
    let (result, out) = install_with(&layout, &sources(pins), "base", false, "n\n").await;
    assert_eq!(result.unwrap(), "Nothing was downloaded.");
    let root = layout.root.display();
    assert_eq!(
        out,
        format!(
            "reformed stt install will download:\n  whisper-test.zip  0.0 MB  from 127.0.0.1\n  \
             ggml-base.bin  0.0 MB  from 127.0.0.1\n  ggml-vad.bin  0.0 MB  from 127.0.0.1\n  \
             total 0.0 MB into {root}\nDownload and install these? [y/N] "
        )
    );
    assert!(!layout.root.exists());
    assert_eq!(requests(&server).await, 0);
}

#[tokio::test]
async fn install_verifies_and_places_every_file_then_finds_them_installed() {
    for kind in [Archive::Zip, Archive::TarGz] {
        let (server, pins) = site(kind).await;
        let home = tempfile::tempdir().unwrap();
        let layout = Layout::new(home.path());
        let sources = sources(pins);
        let (result, out) = install_with(&layout, &sources, "base", false, "Yes\n").await;
        let message = result.unwrap();
        assert!(message.starts_with("Installed into "), "{message}");
        assert!(
            out.contains("  ggml-base.bin 100%\n  ggml-base.bin verified\n"),
            "{out}"
        );
        let rt = sources.runtime().unwrap();
        let dir = layout.runtime_dir(rt);
        local::verify_runtime(&dir, rt).unwrap();
        assert!(!dir.join("README.txt").exists());
        assert!(!layout.root.join(rt.archive.file).exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("whisper-cli"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        local::verify_model(&layout, &pins.vad, false).unwrap();
        assert!(layout.stamp_path(&pins.models[0].download).exists());
        assert_eq!(requests(&server).await, 3);

        let (result, out) = install_with(&layout, &sources, "base", true, "").await;
        assert_eq!(
            result.unwrap(),
            "Local speech-to-text is already installed and matches its pins."
        );
        assert_eq!(out, "");
        assert_eq!(requests(&server).await, 3);
    }
}

#[tokio::test]
async fn install_fetches_only_what_is_missing_or_damaged() {
    let (server, pins) = site(Archive::Zip).await;
    let home = tempfile::tempdir().unwrap();
    let layout = Layout::new(home.path());
    let sources = sources(pins);
    install_with(&layout, &sources, "base", true, "")
        .await
        .0
        .unwrap();
    std::fs::write(layout.file(&pins.models[0].download), b"damaged").unwrap();
    let (result, out) = install_with(&layout, &sources, "base", true, "").await;
    result.unwrap();
    assert!(out.starts_with("reformed stt install will download:\n  ggml-base.bin  0.0 MB"));
    assert!(!out.contains("whisper-test.zip"), "{out}");
    assert_eq!(requests(&server).await, 4);
}

#[tokio::test]
async fn install_on_a_host_with_no_official_build_fetches_only_models() {
    let (server, pins) = site(Archive::Zip).await;
    let home = tempfile::tempdir().unwrap();
    let layout = Layout::new(home.path());
    let sources = Sources {
        os: "linux",
        arch: "riscv64",
        ..sources(pins)
    };
    let (result, out) = install_with(&layout, &sources, "base", true, "").await;
    result.unwrap();
    assert!(out.starts_with("Note: there is no official whisper-cli for linux-riscv64"));
    assert_eq!(requests(&server).await, 2);
}

static FREE: AtomicU64 = AtomicU64::new(0);

#[tokio::test]
async fn install_refuses_when_too_little_space_is_free() {
    let (server, pins) = site(Archive::Zip).await;
    let home = tempfile::tempdir().unwrap();
    let layout = Layout::new(home.path());
    let total = pins.runtimes[0].archive.size + pins.models[0].download.size + pins.vad.size;
    let sources = Sources {
        free_space: |_| Some(FREE.load(Ordering::SeqCst)),
        ..sources(pins)
    };
    FREE.store(total, Ordering::SeqCst);
    let (result, _) = install_with(&layout, &sources, "base", false, "no\n").await;
    assert_eq!(result.unwrap(), "Nothing was downloaded.");
    FREE.store(total - 1, Ordering::SeqCst);
    let (result, _) = install_with(&layout, &sources, "base", true, "").await;
    let message = error(result);
    assert!(message.starts_with("only 0.0 MB is free at "), "{message}");
    assert!(message.ends_with("; 0.0 MB is needed. Nothing was downloaded."));
    assert_eq!(requests(&server).await, 0);
}

#[tokio::test]
async fn install_refuses_an_unknown_model_and_a_busy_install() {
    let (server, pins) = site(Archive::Zip).await;
    let home = tempfile::tempdir().unwrap();
    let layout = Layout::new(home.path());
    let sources = sources(pins);
    let (result, _) = install_with(&layout, &sources, "huge", true, "").await;
    assert_eq!(
        error(result),
        "there is no model \"huge\"; choose one of base"
    );

    std::fs::create_dir_all(&layout.root).unwrap();
    let transcription = local::lock(&layout, false).unwrap();
    let (result, _) = install_with(&layout, &sources, "base", true, "").await;
    assert!(error(result).starts_with("a transcription or another `reformed stt` command"));
    drop(transcription);
    assert_eq!(requests(&server).await, 0);
}

#[tokio::test]
async fn a_bad_archive_leaves_no_staging_folder_or_archive() {
    let (_server, mut pins) = site(Archive::Zip).await;
    let mut rt = pins.runtimes[0];
    rt.members = Box::leak(Box::new([Member {
        sha256: sha(b"other bytes of len"),
        ..members()[0]
    }]));
    pins.runtimes = Box::leak(Box::new([rt]));
    let home = tempfile::tempdir().unwrap();
    let layout = Layout::new(home.path());
    let (result, _) = install_with(&layout, &sources(pins), "base", true, "").await;
    assert!(error(result).contains("bin/whisper-cli has SHA-256 "));
    let left: Vec<_> = std::fs::read_dir(&layout.root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(left.len(), 2, "{left:?}");
    assert!(left.contains(&".lock".to_string()) && left.contains(&"models".to_string()));
}

#[tokio::test]
async fn status_before_install_says_the_engine_is_missing() {
    let (_server, pins) = site(Archive::TarGz).await;
    let home = tempfile::tempdir().unwrap();
    let layout = Layout::new(home.path());
    let unset = status(&layout, &sources(pins), &Value::Null, true).unwrap();
    assert_eq!(
        unset,
        format!(
            "Local speech-to-text: whisper.cpp b5907 in {}\n\
             stt.provider: not set (local is picked once it is installed); \
             stt.local.model: base\nEngine: whisper-test.tar.gz is not installed",
            layout.root.display()
        )
    );
}

#[tokio::test]
async fn status_lists_and_verifies_what_is_installed() {
    let (_server, pins) = site(Archive::TarGz).await;
    let home = tempfile::tempdir().unwrap();
    let layout = Layout::new(home.path());
    let sources = sources(pins);
    let header = format!(
        "Local speech-to-text: whisper.cpp b5907 in {}\n",
        layout.root.display()
    );
    install_with(&layout, &sources, "base", true, "")
        .await
        .0
        .unwrap();
    let stt = json!({"provider": "local"});
    let engine = format!(
        "Engine: whisper-test.tar.gz ({})",
        layout.runtime_dir(sources.runtime().unwrap()).display()
    );
    let lines = |state: &str| {
        format!(
            "{header}stt.provider: local; stt.local.model: base\n{engine}: {state}\n\
             Model: ggml-base.bin (0.0 MB): {state}\nModel: ggml-vad.bin (0.0 MB): {state}"
        )
    };
    let busy = local::lock(&layout, true).unwrap();
    assert_eq!(
        status(&layout, &sources, &stt, false).unwrap(),
        lines("installed")
    );
    assert!(error(status(&layout, &sources, &stt, true)).starts_with("`reformed stt install`"));
    drop(busy);
    assert_eq!(
        status(&layout, &sources, &stt, true).unwrap(),
        lines("verified")
    );

    std::fs::write(layout.file(&pins.vad), b"tampered").unwrap();
    let failed = error(status(&layout, &sources, &stt, true));
    assert!(
        failed.contains("\nModel: ggml-vad.bin (0.0 MB): FAILED ("),
        "{failed}"
    );
    assert!(failed.contains("Model: ggml-base.bin (0.0 MB): verified"));
}

#[test]
fn status_names_a_user_binary_or_the_missing_official_build() {
    let home = tempfile::tempdir().unwrap();
    let layout = Layout::new(home.path());
    let binary = home.path().join("whisper-cli");
    std::fs::write(&binary, EXE).unwrap();
    let stt = |sha256: &str| json!({"local": {"binary": binary, "binary_sha256": sha256}});
    let sources = Sources {
        os: "linux",
        arch: "riscv64",
        ..sources(Pins::OFFICIAL)
    };
    let line = format!("Engine: stt.local.binary {}", binary.display());
    let good = status(&layout, &sources, &stt(sha(EXE)), true).unwrap();
    assert!(good.ends_with(&format!("{line}: verified")), "{good}");
    let bad = error(status(&layout, &sources, &stt(sha(LIB)), true));
    assert!(bad.contains(&format!("{line}: FAILED (")), "{bad}");
    let none = status(&layout, &sources, &Value::Null, false).unwrap();
    assert!(none.ends_with("Engine: there is no official whisper-cli for linux-riscv64 \
         (whisper.cpp publishes no riscv64 Linux build). Build whisper.cpp's whisper-cli yourself or \
         install a packaged one, then set stt.local.binary to its path and stt.local.binary_sha256 to \
         its SHA-256."), "{none}");
}

#[tokio::test]
async fn remove_deletes_one_model_or_everything_but_the_lock() {
    let (_server, pins) = site(Archive::Zip).await;
    let home = tempfile::tempdir().unwrap();
    let layout = Layout::new(home.path());
    let sources = sources(pins);
    assert_eq!(
        remove(&layout, &sources, Some("base"), false).unwrap(),
        "Nothing to remove: local speech-to-text is not installed."
    );
    install_with(&layout, &sources, "base", true, "")
        .await
        .0
        .unwrap();
    let model = layout.file(&pins.models[0].download);
    assert_eq!(
        error(remove(&layout, &sources, None, false)),
        "give --model <name> or --all"
    );
    assert_eq!(
        error(remove(&layout, &sources, Some("huge"), false)),
        "there is no model \"huge\"; choose one of base"
    );
    let transcription = local::lock(&layout, false).unwrap();
    assert!(error(remove(&layout, &sources, Some("base"), false)).starts_with("a transcription"));
    drop(transcription);
    assert_eq!(
        remove(&layout, &sources, Some("base"), false).unwrap(),
        format!("Removed model base ({}).", model.display())
    );
    assert!(!model.exists() && !layout.stamp_path(&pins.models[0].download).exists());
    assert!(layout.file(&pins.vad).exists());
    assert_eq!(
        remove(&layout, &sources, Some("base"), false).unwrap(),
        "Model base is not installed."
    );
    assert!(remove(&layout, &sources, None, true)
        .unwrap()
        .starts_with("Removed the local"));
    let left: Vec<_> = std::fs::read_dir(&layout.root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(left, [layout.lock_path()]);
}

#[test]
fn the_stt_subcommands_parse() {
    use crate::cli::{Cli, CliCommand, SttArgs};
    use clap::Parser;
    let action = |args: &[&str]| match Cli::try_parse_from(args.iter().copied()).unwrap().command {
        Some(CliCommand::Stt(SttArgs { action })) => action,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        action(&["reformed", "stt", "install"]),
        SttAction::Install {
            model: "base".into(),
            no_vad: false,
            yes: false
        }
    );
    assert_eq!(
        action(&["reformed", "stt", "install", "--model", "small", "--no-vad", "--yes"]),
        SttAction::Install {
            model: "small".into(),
            no_vad: true,
            yes: true
        }
    );
    assert_eq!(
        action(&["reformed", "stt", "status", "--verify"]),
        SttAction::Status { verify: true }
    );
    assert_eq!(
        action(&["reformed", "stt", "remove", "--all"]),
        SttAction::Remove {
            model: None,
            all: true
        }
    );
    assert!(Cli::try_parse_from(["reformed", "stt", "remove"]).is_err());
    assert!(
        Cli::try_parse_from(["reformed", "stt", "remove", "--model", "base", "--all"]).is_err()
    );
}
